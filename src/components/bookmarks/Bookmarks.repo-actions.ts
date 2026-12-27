// 书签仓库窗口聚焦、Init 新仓库与 Clone 触发动作模块
import { normalizeCommandError, type CommandError } from '$lib/ipc';
import {
  validateInitRepoRequest,
  type BookmarkStoreSnapshot,
  type InitRepoRequest,
  type InitRepoResponse,
  type WindowFocusRequest,
  type WindowFocusResponse,
} from '$lib/ipc_m11';
import {
  cloneBookmarkStoreSnapshot,
  containsControlChar,
  deriveDefaultBookmarkName,
  sanitizeBookmarkError,
} from './Bookmarks.helpers';
import type {
  BookmarksActionResult,
  BookmarksCloneRequest,
  BookmarksControllerKernel,
  BookmarksInFlightInitContext,
  BookmarksInitRepoCallbackMeta,
  BookmarksInitRepoInput,
  BookmarksInitRepoResult,
  BookmarksOpenRepoResult,
} from './Bookmarks.types';

/** 书签仓库动作子模块依赖 */
export interface BookmarksRepoActionDeps {
  focusOrOpenRepo: (request: WindowFocusRequest) => Promise<WindowFocusResponse>;
  initRepo: (request: InitRepoRequest) => Promise<InitRepoResponse>;
  getDefaultPreferredWindowLabel: () => string | null;
  addBookmark: (input: {
    name?: string;
    worktreePath: string;
    folderId?: string | null;
  }) => Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  onRepoOpened?: (result: BookmarksOpenRepoResult) => void;
  onRepoInitialized?: (
    response: InitRepoResponse,
    meta?: BookmarksInitRepoCallbackMeta,
  ) => void;
  onRequestClone?: (request: BookmarksCloneRequest) => void;
}

/** 书签仓库打开、初始化与 Clone 动作集合 */
export interface BookmarksRepoActions {
  openRepo(
    path: string,
    preferredWindowLabel?: string | null,
  ): Promise<BookmarksOpenRepoResult>;
  initRepo(input: BookmarksInitRepoInput): Promise<BookmarksInitRepoResult>;
  requestClone(request?: Partial<BookmarksCloneRequest>): void;
}

/** 构造「仓库已初始化（且可选已打开）但添加书签失败」的部分失败错误，保留原始错误码与原因（P2-12） */
function buildInitBookmarkPartialError(params: {
  defaultBranch: string;
  worktreePath: string;
  bookmarkError: CommandError;
  openOutcome?: {
    windowLabel: string;
    focusedExistingWindow: boolean;
    openedNewWindow: boolean;
  } | null;
  openError?: CommandError | null;
}): CommandError {
  const safeBookmarkError = sanitizeBookmarkError(params.bookmarkError);
  let prefix: string;
  if (params.openOutcome) {
    const openDesc = params.openOutcome.focusedExistingWindow
      ? `并聚焦窗口（${params.openOutcome.windowLabel}）`
      : params.openOutcome.openedNewWindow
        ? `并在新窗口（${params.openOutcome.windowLabel}）打开`
        : `并正在窗口（${params.openOutcome.windowLabel}）打开中`;
    prefix = `已初始化新仓库（默认分支 ${params.defaultBranch}）${openDesc}：${params.worktreePath}，但添加到书签失败：${safeBookmarkError.message}`;
  } else if (params.openError) {
    const safeOpenError = sanitizeBookmarkError(params.openError);
    prefix = `已初始化新仓库（默认分支 ${params.defaultBranch}）：${params.worktreePath}，但添加到书签失败（${safeBookmarkError.message}）且打开仓库失败（${safeOpenError.message}）`;
  } else {
    prefix = `已初始化新仓库（默认分支 ${params.defaultBranch}）：${params.worktreePath}，但添加到书签失败：${safeBookmarkError.message}`;
  }
  return {
    ...safeBookmarkError,
    message: prefix,
  };
}

/** 构造「仓库初始化后自动开窗返回的 repoId 与初始化仓库不一致」错误（参考 Clone 交付身份校验，P2-R4-01） */
function buildInitOpenRepoIdMismatchError(params: {
  expectedRepoId: string;
  actualRepoId: string;
  windowLabel: string;
}): CommandError {
  return {
    code: 'RepoConflict',
    message: `已初始化新仓库（预期仓库 ${params.expectedRepoId}），但自动打开目标路径时返回了不同仓库（${params.actualRepoId}），已拒绝将对方窗口的打开结果视为本次初始化仓库成功打开。`,
    retryable: false,
    details: {
      reason: 'init_open_repo_id_mismatch',
      expectedRepoId: params.expectedRepoId,
      actualRepoId: params.actualRepoId,
      windowLabel: params.windowLabel,
    },
  };
}

/** 收集用于前端并发开窗去重的规范路径键列表（复用宿主路径语义与词法规范化，绝不误替换 POSIX/macOS 反斜杠，P2-R4-02 / P2-R4-03） */
function collectNormalizedPathKeys(
  paths: readonly string[],
  kernel: BookmarksControllerKernel,
): string[] {
  const keys: string[] = [];
  const seen = new Set<string>();
  for (const raw of paths) {
    if (raw.trim().length === 0) {
      continue;
    }
    const key = kernel.normalizePathKey(raw);
    if (key.length > 0 && !seen.has(key)) {
      seen.add(key);
      keys.push(key);
    }
  }
  return keys;
}

/** 创建仓库聚焦/打开、初始化新仓与 Clone 触发动作 */
export function createBookmarksRepoActions(
  kernel: BookmarksControllerKernel,
  deps: BookmarksRepoActionDeps,
): BookmarksRepoActions {
  /** 聚焦已有同仓窗口或新开仓库窗口，并对等价路径并发点击去重防抖（合并初始化上下文前严格校验响应 repoId，P2-06 / P2-12） */
  async function openRepoInternal(
    path: string,
    preferredWindowLabel: string | null = deps.getDefaultPreferredWindowLabel(),
    openContext?: {
      aliasPaths?: readonly string[];
      initContext?: BookmarksInFlightInitContext | null;
      preserveError?: CommandError | null;
    },
  ): Promise<BookmarksOpenRepoResult> {
    if (kernel.isDisposed()) {
      return {
        ok: false,
        response: null,
        focusedExistingWindow: false,
        openedNewWindow: false,
        reservedConcurrent: false,
        error: null,
      };
    }
    if (path.trim().length === 0 || containsControlChar(path)) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: '仓库路径无效：路径不能为空且不得包含控制字符。',
        retryable: false,
        details: { field: 'path' },
      };
      kernel.setLastError(err);
      kernel.emit();
      return {
        ok: false,
        response: null,
        focusedExistingWindow: false,
        openedNewWindow: false,
        reservedConcurrent: false,
        error: err,
      };
    }

    const directKeys = collectNormalizedPathKeys(
      [path, ...(openContext?.aliasPaths ?? [])],
      kernel,
    );
    const candidateKeys = kernel.expandKnownAliasKeys(directKeys);
    const requestedInitContext = openContext?.initContext ?? null;
    const preserveError = openContext?.preserveError ?? null;

    const existingInFlight = kernel.findInFlightOpenByKeys(candidateKeys);
    if (existingInFlight !== null) {
      // 命中已知别名或等价路径在途开窗请求时，真正 await 同一个在途共享 Promise，
      // 绝不提前返回 { ok: true, response: null, reservedConcurrent: true }（P2-01）
      if (requestedInitContext !== null) {
        kernel.attachInFlightOpenInitContext(
          existingInFlight.token,
          candidateKeys,
          requestedInitContext,
        );
      }
      const sharedResult = await existingInFlight.promise;
      if (kernel.isDisposed()) {
        return {
          ok: false,
          response: null,
          focusedExistingWindow: false,
          openedNewWindow: false,
          reservedConcurrent: false,
          error: null,
        };
      }
      return { ...sharedResult };
    }

    // 若普通开窗已在 addBookmark 暂停期间抢先完成并写回活跃初始化上下文，直接复核该结果，绝不再发第 2 次 IPC、不重复派发回调（P2-01）
    if (
      requestedInitContext !== null &&
      requestedInitContext.initToken !== undefined
    ) {
      const settled = kernel.getActiveInitSettledOpenResult(
        requestedInitContext.initToken,
      );
      if (settled !== null) {
        const prior = settled.result;
        if (!prior.ok) {
          return { ...prior };
        }
        if (
          prior.response !== null &&
          prior.response.repoId !== requestedInitContext.repoId
        ) {
          const mismatchError = buildInitOpenRepoIdMismatchError({
            expectedRepoId: requestedInitContext.repoId,
            actualRepoId: prior.response.repoId,
            windowLabel: prior.response.windowLabel,
          });
          return {
            ok: false,
            response: null,
            focusedExistingWindow: false,
            openedNewWindow: false,
            reservedConcurrent: false,
            error: mismatchError,
          };
        }
        const effectiveBookmarkError =
          requestedInitContext.bookmarkError ?? preserveError;
        return {
          ...prior,
          initializedDefaultBranch: requestedInitContext.defaultBranch,
          ...(effectiveBookmarkError !== null
            ? { initBookmarkError: effectiveBookmarkError }
            : {}),
        };
      }
    }

    let resolveShared!: (res: BookmarksOpenRepoResult) => void;
    const sharedPromise = new Promise<BookmarksOpenRepoResult>((resolve) => {
      resolveShared = resolve;
    });
    const requestLaunchSeq = kernel.nextOpenLaunchSeq();
    const requestWindowEpoch = kernel.getWindowStateEpoch();
    const openToken = kernel.beginInFlightOpen(
      candidateKeys,
      sharedPromise,
      requestedInitContext,
    );
    kernel.setOpeningPath(path);
    // 若本次打开承载前一步书签保存失败错误（或当前正处于带书签错误的初始化流程），严禁清空前一步错误（P2-12）
    if (preserveError !== null) {
      kernel.setLastError(preserveError);
    } else if (!kernel.hasActiveInitBookmarkError()) {
      kernel.setLastError(null);
    }
    kernel.emit();

    let finalSharedResult: BookmarksOpenRepoResult | null = null;
    const finalizeShared = (res: BookmarksOpenRepoResult): BookmarksOpenRepoResult => {
      if (finalSharedResult === null) {
        finalSharedResult = res;
        resolveShared(res);
      }
      return res;
    };

    try {
      const response = await deps.focusOrOpenRepo({
        path,
        preferredWindowLabel,
        requestId: kernel.nextRequestId('bookmarks-open'),
      });
      if (kernel.isDisposed()) {
        return finalizeShared({
          ok: false,
          response: null,
          focusedExistingWindow: false,
          openedNewWindow: false,
          reservedConcurrent: false,
          error: null,
        });
      }

      // P2-R4-01 / P2-01：对强绑定到初始化流程（含由普通请求首发、别名命中或自动开窗合流）的开窗结果统一核验 response.repoId === initResponse.repoId；
      // 身份不匹配时判定开窗阶段失败，保留书签失败告警且绝不触发错仓的普通开窗通知或回调
      const boundInitContexts = kernel.getBoundInitContexts(openToken);
      const mismatchedInit =
        requestedInitContext !== null &&
        response.repoId !== requestedInitContext.repoId
          ? requestedInitContext
          : (boundInitContexts.find((ctx) => ctx.repoId !== response.repoId) ??
            null);
      if (mismatchedInit !== null) {
        const mismatchError = buildInitOpenRepoIdMismatchError({
          expectedRepoId: mismatchedInit.repoId,
          actualRepoId: response.repoId,
          windowLabel: response.windowLabel,
        });
        const effectiveBookmarkError =
          mismatchedInit.bookmarkError ?? preserveError;
        if (effectiveBookmarkError !== null) {
          kernel.setLastError(
            buildInitBookmarkPartialError({
              defaultBranch: mismatchedInit.defaultBranch,
              worktreePath: mismatchedInit.worktreePath ?? path,
              bookmarkError: effectiveBookmarkError,
              openOutcome: null,
              openError: mismatchError,
            }),
          );
        } else {
          kernel.setLastError(mismatchError);
        }
        kernel.setLastNotice(null);
        kernel.emit();
        const mismatchResult: BookmarksOpenRepoResult = {
          ok: false,
          response: null,
          focusedExistingWindow: false,
          openedNewWindow: false,
          reservedConcurrent: false,
          error: mismatchError,
        };
        kernel.recordSettledInitOpenResult(openToken, mismatchResult, false);
        return finalizeShared(mismatchResult);
      }

      const focusedExistingWindow = response.outcome === 'FocusedExisting';
      const openedNewWindow = response.outcome === 'OpenedNew';
      const reservedConcurrent = response.outcome === 'ReservedConcurrent';

      // 仅当实际响应的 response.repoId 与附着的初始化上下文 repoId 严格一致时，才合并默认分支与书签保存失败状态（P2-06 / P2-12 / P2-01）
      const matchedInitContext = kernel.resolveInFlightOpenInitContext(
        openToken,
        response.repoId,
      );
      const initializedDefaultBranch =
        matchedInitContext !== null &&
        matchedInitContext.defaultBranch.trim().length > 0
          ? matchedInitContext.defaultBranch.trim()
          : undefined;
      const initBookmarkError =
        matchedInitContext?.bookmarkError ??
        (initializedDefaultBranch !== undefined ? preserveError : null);

      // 仅确认已打开或聚焦既有窗口时记录本地打开映射，严格排除 ReservedConcurrent（R1-P2-03）
      if (focusedExistingWindow || openedNewWindow) {
        kernel.recordConfirmedOpenWindow({
          repoId: response.repoId,
          outcome: focusedExistingWindow ? 'FocusedExisting' : 'OpenedNew',
          windowLabel: response.windowLabel,
          canonicalWorktreePath: response.canonicalWorktreePath,
          canonicalGitDirPath: response.canonicalGitDirPath,
          includesInitNotice: initializedDefaultBranch !== undefined,
        });
      }

      const result: BookmarksOpenRepoResult = {
        ok: true,
        response,
        focusedExistingWindow,
        openedNewWindow,
        reservedConcurrent,
        ...(initializedDefaultBranch !== undefined
          ? { initializedDefaultBranch }
          : {}),
        ...(initBookmarkError !== null ? { initBookmarkError } : {}),
        error: null,
      };

      // P2-R4-02 / P2-02：仅在同一窗口、同一批并发请求且外部权威窗口未迁移时，阻止迟到的 ReservedConcurrent 倒退覆盖通知状态；
      // 权威窗口变化（如 win-A -> win-B）或后续独立请求必须按真实响应正常刷新并派发回调
      if (reservedConcurrent) {
        const confirmed = kernel.getMatchingConfirmedOpenOutcome({
          repoId: response.repoId,
          windowLabel: response.windowLabel,
          requestLaunchSeq,
          requestWindowEpoch,
        });
        if (confirmed !== null) {
          const confirmedFocused = confirmed.outcome === 'FocusedExisting';
          const confirmedOpened = confirmed.outcome === 'OpenedNew';
          const confirmedResult: BookmarksOpenRepoResult = {
            ...result,
            response: {
              ...response,
              outcome: confirmed.outcome,
              windowLabel: confirmed.windowLabel,
              canonicalWorktreePath: confirmed.canonicalWorktreePath,
              canonicalGitDirPath: confirmed.canonicalGitDirPath,
            },
            focusedExistingWindow: confirmedFocused,
            openedNewWindow: confirmedOpened,
            reservedConcurrent: false,
          };
          let callbackDispatched = false;
          if (initializedDefaultBranch !== undefined && initBookmarkError !== null) {
            kernel.setLastError(
              buildInitBookmarkPartialError({
                defaultBranch: initializedDefaultBranch,
                worktreePath: confirmed.canonicalWorktreePath,
                bookmarkError: initBookmarkError,
                openOutcome: {
                  windowLabel: confirmed.windowLabel,
                  focusedExistingWindow: confirmedFocused,
                  openedNewWindow: confirmedOpened,
                },
              }),
            );
            kernel.setLastNotice(null);
            kernel.emit();
            if (requestedInitContext !== null || boundInitContexts.length > 0) {
              deps.onRepoOpened?.(confirmedResult);
              callbackDispatched = true;
            }
          } else if (
            initializedDefaultBranch !== undefined &&
            (!confirmed.includesInitNotice ||
              requestedInitContext !== null ||
              boundInitContexts.length > 0)
          ) {
            const upgradedNotice = confirmedFocused
              ? `已初始化新仓库（默认分支 ${initializedDefaultBranch}）并聚焦窗口（${confirmed.windowLabel}）：${confirmed.canonicalWorktreePath}`
              : `已初始化新仓库（默认分支 ${initializedDefaultBranch}）并在新窗口（${confirmed.windowLabel}）打开：${confirmed.canonicalWorktreePath}`;
            kernel.markConfirmedOpenIncludesInitNotice(
              response.repoId,
              confirmed.windowLabel,
            );
            kernel.setLastNotice(upgradedNotice, 'repo_init');
            kernel.emit();
            deps.onRepoOpened?.(confirmedResult);
            callbackDispatched = true;
          }
          kernel.recordSettledInitOpenResult(
            openToken,
            confirmedResult,
            callbackDispatched,
          );
          return finalizeShared(result);
        }
      }

      kernel.setLastFocusedResult(result);

      if (initializedDefaultBranch !== undefined && initBookmarkError !== null) {
        // 初始化成功 + 添加书签失败 + 开窗成功：保留并升级错误反馈，严禁被开窗成功提示清空（P2-12）
        kernel.setLastError(
          buildInitBookmarkPartialError({
            defaultBranch: initializedDefaultBranch,
            worktreePath: response.canonicalWorktreePath,
            bookmarkError: initBookmarkError,
            openOutcome: {
              windowLabel: response.windowLabel,
              focusedExistingWindow,
              openedNewWindow,
            },
          }),
        );
        kernel.setLastNotice(null);
      } else if (initializedDefaultBranch !== undefined) {
        const mergedNotice = focusedExistingWindow
          ? `已初始化新仓库（默认分支 ${initializedDefaultBranch}）并聚焦窗口（${response.windowLabel}）：${response.canonicalWorktreePath}`
          : openedNewWindow
            ? `已初始化新仓库（默认分支 ${initializedDefaultBranch}）并在新窗口（${response.windowLabel}）打开：${response.canonicalWorktreePath}`
            : `已初始化新仓库（默认分支 ${initializedDefaultBranch}），仓库正在窗口（${response.windowLabel}）打开中：${response.canonicalWorktreePath}`;
        kernel.setLastNotice(mergedNotice, 'repo_init');
      } else if (focusedExistingWindow) {
        kernel.setLastNotice(
          `已聚焦已有仓库窗口（${response.windowLabel}）：${response.canonicalWorktreePath}`,
          'repo_open',
        );
      } else if (openedNewWindow) {
        kernel.setLastNotice(
          `已在新窗口（${response.windowLabel}）打开仓库：${response.canonicalWorktreePath}`,
          'repo_open',
        );
      } else {
        kernel.setLastNotice(
          `仓库正在窗口（${response.windowLabel}）打开中，已合并本次请求。`,
          'repo_open',
        );
      }
      kernel.emit();
      deps.onRepoOpened?.(result);
      kernel.recordSettledInitOpenResult(openToken, result, true);
      return finalizeShared(result);
    } catch (err) {
      if (kernel.isDisposed()) {
        return finalizeShared({
          ok: false,
          response: null,
          focusedExistingWindow: false,
          openedNewWindow: false,
          reservedConcurrent: false,
          error: null,
        });
      }
      const normalized = sanitizeBookmarkError(normalizeCommandError(err));
      const boundInitContexts = kernel.getBoundInitContexts(openToken);
      const initForError =
        boundInitContexts.find((ctx) => ctx.bookmarkError !== null) ??
        (preserveError !== null && requestedInitContext !== null
          ? { ...requestedInitContext, bookmarkError: preserveError }
          : null);
      if (initForError !== null && initForError.bookmarkError !== null) {
        kernel.setLastError(
          buildInitBookmarkPartialError({
            defaultBranch: initForError.defaultBranch,
            worktreePath: initForError.worktreePath ?? path,
            bookmarkError: initForError.bookmarkError,
            openError: normalized,
          }),
        );
        kernel.setLastNotice(null);
      } else {
        kernel.setLastError(normalized);
      }
      kernel.emit();
      const failedResult: BookmarksOpenRepoResult = {
        ok: false,
        response: null,
        focusedExistingWindow: false,
        openedNewWindow: false,
        reservedConcurrent: false,
        error: normalized,
      };
      kernel.recordSettledInitOpenResult(openToken, failedResult, false);
      return finalizeShared(failedResult);
    } finally {
      if (finalSharedResult === null) {
        finalizeShared({
          ok: false,
          response: null,
          focusedExistingWindow: false,
          openedNewWindow: false,
          reservedConcurrent: false,
          error: null,
        });
      }
      kernel.finishInFlightOpen(openToken);
      if (kernel.getOpeningPath() === path) {
        kernel.setOpeningPath(null);
      }
      kernel.emit();
    }
  }

  /** 对外公开的打开/聚焦仓库动作（普通打开不携带初始化默认分支上下文） */
  function openRepo(
    path: string,
    preferredWindowLabel: string | null = deps.getDefaultPreferredWindowLabel(),
  ): Promise<BookmarksOpenRepoResult> {
    return openRepoInternal(path, preferredWindowLabel);
  }

  /** 初始化新本地仓库，并在成功后按需自动加入书签与打开仓库窗口（失败绝不写入假书签，部分成功保留错误与告警） */
  async function initRepo(
    input: BookmarksInitRepoInput,
  ): Promise<BookmarksInitRepoResult> {
    if (kernel.isDisposed()) {
      return {
        ok: false,
        initResponse: null,
        bookmarkAdded: false,
        bookmarkError: null,
        openResult: null,
        openError: null,
        partialSuccess: false,
        snapshot: null,
        error: null,
      };
    }

    const normalizedBranch =
      input.defaultBranch !== undefined &&
      input.defaultBranch !== null &&
      input.defaultBranch.trim().length > 0
        ? input.defaultBranch.trim()
        : null;

    const initRequest: InitRepoRequest = {
      targetPath: input.targetPath,
      defaultBranch: normalizedBranch,
      operationId: kernel.nextRequestId('bookmarks-init'),
    };

    const validation = validateInitRepoRequest(initRequest);
    if (!validation.ok) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: validation.errors.join('；'),
        retryable: false,
        details: { errors: validation.errors },
      };
      kernel.setLastError(err);
      kernel.emit();
      return {
        ok: false,
        initResponse: null,
        bookmarkAdded: false,
        bookmarkError: null,
        openResult: null,
        openError: null,
        partialSuccess: false,
        snapshot: null,
        error: err,
      };
    }

    kernel.setInitializing(true);
    kernel.setLastError(null);
    kernel.emit();

    let initResponse: InitRepoResponse;
    try {
      initResponse = await deps.initRepo(initRequest);
    } catch (err) {
      // Init 失败时严禁登记假书签或尝试打开仓库
      if (kernel.isDisposed()) {
        return {
          ok: false,
          initResponse: null,
          bookmarkAdded: false,
          bookmarkError: null,
          openResult: null,
          openError: null,
          partialSuccess: false,
          snapshot: null,
          error: null,
        };
      }
      const normalized = sanitizeBookmarkError(normalizeCommandError(err));
      kernel.setInitializing(false);
      kernel.setLastError(normalized);
      kernel.emit();
      return {
        ok: false,
        initResponse: null,
        bookmarkAdded: false,
        bookmarkError: null,
        openResult: null,
        openError: null,
        partialSuccess: false,
        snapshot: null,
        error: normalized,
      };
    }

    if (kernel.isDisposed()) {
      return {
        ok: false,
        initResponse: null,
        bookmarkAdded: false,
        bookmarkError: null,
        openResult: null,
        openError: null,
        partialSuccess: false,
        snapshot: null,
        error: null,
      };
    }

    kernel.setInitializing(false);

    // 初始化响应返回时立即登记原始路径、规范工作区路径与 gitdir 的词法规范化别名关联，
    // 确保 addBookmark 暂停期间并发进入的已知别名开窗请求共享唯一在途请求并保留 repoId 绑定上下文（P2-06 / P2-12 / P2-R4-02）
    const initAliasPaths = [
      input.targetPath,
      initResponse.worktreePath,
      initResponse.gitDirPath,
    ];
    const initAliasKeys = collectNormalizedPathKeys(initAliasPaths, kernel);
    const activeInitToken =
      input.openAfterInit === true
        ? kernel.beginActiveInitContext({
            repoId: initResponse.repoId,
            defaultBranch: initResponse.defaultBranch,
            worktreePath: initResponse.worktreePath,
            bookmarkError: null,
            aliasKeys: initAliasKeys,
          })
        : null;

    let bookmarkAdded = false;
    let bookmarkError: CommandError | null = null;
    let openResult: BookmarksOpenRepoResult | null = null;
    let openError: CommandError | null = null;
    let initOpenLaunchSeq = 0;
    let initOpenWindowEpoch = 0;

    try {
      const shouldAddBookmark = input.addToBookmarks ?? true;
      if (shouldAddBookmark) {
        const addRes = await deps.addBookmark({
          name:
            input.bookmarkName && input.bookmarkName.trim().length > 0
              ? input.bookmarkName.trim()
              : deriveDefaultBookmarkName(initResponse.worktreePath),
          worktreePath: initResponse.worktreePath,
          folderId: input.folderId ?? null,
        });
        bookmarkAdded = addRes.ok;
        if (!addRes.ok) {
          bookmarkError = addRes.error;
          if (activeInitToken !== null) {
            kernel.updateActiveInitContextBookmarkError(
              activeInitToken,
              bookmarkError,
            );
          }
        }
      }

      if (kernel.isDisposed()) {
        return {
          ok: false,
          initResponse: null,
          bookmarkAdded: false,
          bookmarkError: null,
          openResult: null,
          openError: null,
          partialSuccess: false,
          snapshot: null,
          error: null,
        };
      }

      // 成功路径保持单参调用以兼容既有回调契约；仅当添加书签失败时附带部分失败元信息（P2-12）
      if (bookmarkError !== null) {
        deps.onRepoInitialized?.(initResponse, {
          bookmarkAdded,
          bookmarkError,
        });
      } else {
        deps.onRepoInitialized?.(initResponse);
      }

      if (input.openAfterInit === true) {
        initOpenLaunchSeq = kernel.nextOpenLaunchSeq();
        initOpenWindowEpoch = kernel.getWindowStateEpoch();
        openResult = await openRepoInternal(
          initResponse.worktreePath,
          deps.getDefaultPreferredWindowLabel(),
          {
            aliasPaths: initAliasPaths,
            initContext: {
              initToken: activeInitToken ?? undefined,
              repoId: initResponse.repoId,
              defaultBranch: initResponse.defaultBranch,
              worktreePath: initResponse.worktreePath,
              bookmarkError,
              aliasKeys: initAliasKeys,
            },
            preserveError: bookmarkError,
          },
        );
        if (!openResult.ok) {
          openError = openResult.error;
        } else if (
          openResult.response === null ||
          openResult.response.repoId !== initResponse.repoId
        ) {
          // 兜底复核：任何路径返回的自动开窗响应若缺失或 repoId 与初始化仓库不匹配，强制标记开窗阶段失败（P2-R4-01 / P2-01）
          openError = buildInitOpenRepoIdMismatchError({
            expectedRepoId: initResponse.repoId,
            actualRepoId: openResult.response?.repoId ?? '未知仓库',
            windowLabel: openResult.response?.windowLabel ?? '',
          });
          openResult = {
            ok: false,
            response: null,
            focusedExistingWindow: false,
            openedNewWindow: false,
            reservedConcurrent: false,
            error: openError,
          };
        }
      }
    } finally {
      if (activeInitToken !== null) {
        kernel.finishActiveInitContext(activeInitToken);
      }
    }

    if (kernel.isDisposed()) {
      return {
        ok: false,
        initResponse: null,
        bookmarkAdded: false,
        bookmarkError: null,
        openResult: null,
        openError: null,
        partialSuccess: false,
        snapshot: null,
        error: null,
      };
    }

    const secondaryError = bookmarkError ?? openError;
    const partialSuccess = secondaryError !== null;
    const hasVerifiedOpenResponse =
      openResult !== null &&
      openResult.ok &&
      openResult.response !== null &&
      openResult.response.repoId === initResponse.repoId;
    const confirmedOpen =
      hasVerifiedOpenResponse &&
      openResult?.response !== null &&
      openResult?.response !== undefined
        ? kernel.getMatchingConfirmedOpenOutcome({
            repoId: initResponse.repoId,
            windowLabel: openResult.response.windowLabel,
            requestLaunchSeq: initOpenLaunchSeq,
            requestWindowEpoch: initOpenWindowEpoch,
          })
        : null;

    if (bookmarkError !== null) {
      // 分别保留初始化、书签失败与已验明同仓的开窗结果：若开窗身份不匹配或失败，严禁声称已在对方窗口打开（P2-12 / P2-R4-01 / P2-01）
      let openOutcome: {
        windowLabel: string;
        focusedExistingWindow: boolean;
        openedNewWindow: boolean;
      } | null = null;
      if (openError === null && hasVerifiedOpenResponse && openResult?.response) {
        if (openResult.reservedConcurrent && confirmedOpen !== null) {
          openOutcome = {
            windowLabel: confirmedOpen.windowLabel,
            focusedExistingWindow: confirmedOpen.outcome === 'FocusedExisting',
            openedNewWindow: confirmedOpen.outcome === 'OpenedNew',
          };
        } else {
          openOutcome = {
            windowLabel: openResult.response.windowLabel,
            focusedExistingWindow: openResult.focusedExistingWindow,
            openedNewWindow: openResult.openedNewWindow,
          };
        }
      }
      kernel.setLastError(
        buildInitBookmarkPartialError({
          defaultBranch: initResponse.defaultBranch,
          worktreePath: initResponse.worktreePath,
          bookmarkError,
          openOutcome,
          openError,
        }),
      );
      kernel.setLastNotice(null);
    } else if (openError !== null) {
      // 仅开窗阶段失败（含 repoId 身份不匹配）：保留初始化成功事实，设置开窗错误且绝不拼接成功开窗通知（P2-R4-01 / P2-01）
      kernel.setLastError(openError);
      kernel.setLastNotice(null);
    } else {
      if (hasVerifiedOpenResponse && openResult?.response) {
        if (openResult.reservedConcurrent && confirmedOpen !== null) {
          // 同窗口同批并发已确认打开后遇到迟到 ReservedConcurrent：沿用已确认打开状态，绝不倒退为「正在打开中」（P2-R4-02 / P2-02）
          const winLabel = confirmedOpen.windowLabel;
          const mergedNotice =
            confirmedOpen.outcome === 'FocusedExisting'
              ? `已初始化新仓库（默认分支 ${initResponse.defaultBranch}）并聚焦窗口（${winLabel}）：${initResponse.worktreePath}`
              : `已初始化新仓库（默认分支 ${initResponse.defaultBranch}）并在新窗口（${winLabel}）打开：${initResponse.worktreePath}`;
          kernel.markConfirmedOpenIncludesInitNotice(
            initResponse.repoId,
            winLabel,
          );
          kernel.setLastNotice(mergedNotice, 'repo_init');
        } else {
          const winLabel = openResult.response.windowLabel;
          const mergedNotice = openResult.focusedExistingWindow
            ? `已初始化新仓库（默认分支 ${initResponse.defaultBranch}）并聚焦窗口（${winLabel}）：${initResponse.worktreePath}`
            : openResult.openedNewWindow
              ? `已初始化新仓库（默认分支 ${initResponse.defaultBranch}）并在新窗口（${winLabel}）打开：${initResponse.worktreePath}`
              : `已初始化新仓库（默认分支 ${initResponse.defaultBranch}），仓库正在窗口（${winLabel}）打开中：${initResponse.worktreePath}`;
          kernel.setLastNotice(mergedNotice, 'repo_init');
        }
      } else {
        kernel.setLastNotice(
          `已初始化新仓库（默认分支 ${initResponse.defaultBranch}）：${initResponse.worktreePath}`,
          'repo_init',
        );
      }
    }
    kernel.emit();

    return {
      ok: true,
      initResponse,
      bookmarkAdded,
      bookmarkError,
      openResult,
      openError,
      partialSuccess,
      snapshot: cloneBookmarkStoreSnapshot(kernel.getSnapshot()),
      error: secondaryError,
    };
  }

  /** 向上层派发 Clone 对话框唤起请求，绝不提前写入假书签 */
  function requestClone(request?: Partial<BookmarksCloneRequest>): void {
    if (kernel.isDisposed()) {
      return;
    }
    deps.onRequestClone?.({
      folderId: request?.folderId ?? null,
      suggestedTargetPath: request?.suggestedTargetPath ?? null,
    });
  }

  return {
    openRepo,
    initRepo,
    requestClone,
  };
}
