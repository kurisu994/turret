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
  normalizeBookmarkPathKey,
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
  defaultPreferredWindowLabel: string | null;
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

/** 收集用于前端并发开窗去重的规范路径键列表（不误替换 POSIX/macOS 反斜杠） */
function collectNormalizedPathKeys(paths: readonly string[]): string[] {
  const keys: string[] = [];
  const seen = new Set<string>();
  for (const raw of paths) {
    if (raw.trim().length === 0) {
      continue;
    }
    const key = normalizeBookmarkPathKey(raw);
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
    preferredWindowLabel: string | null = deps.defaultPreferredWindowLabel,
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

    const candidateKeys = collectNormalizedPathKeys([
      path,
      ...(openContext?.aliasPaths ?? []),
    ]);
    const requestedInitContext = openContext?.initContext ?? null;
    const preserveError = openContext?.preserveError ?? null;

    const existingOpenToken = kernel.findInFlightOpenByKeys(candidateKeys);
    if (existingOpenToken !== null) {
      // 命中等价路径在途开窗请求时，将带 repoId 绑定的初始化上下文附着给该在途请求；真正返回时仍会校验 response.repoId（P2-06）
      if (requestedInitContext !== null) {
        kernel.attachInFlightOpenInitContext(
          existingOpenToken,
          candidateKeys,
          requestedInitContext,
        );
      }
      return {
        ok: true,
        response: null,
        focusedExistingWindow: false,
        openedNewWindow: false,
        reservedConcurrent: true,
        ...(requestedInitContext !== null
          ? {
              initializedDefaultBranch: requestedInitContext.defaultBranch,
              ...(requestedInitContext.bookmarkError !== null
                ? { initBookmarkError: requestedInitContext.bookmarkError }
                : {}),
            }
          : {}),
        error: null,
      };
    }

    const openToken = kernel.beginInFlightOpen(candidateKeys, requestedInitContext);
    kernel.setOpeningPath(path);
    // 若本次打开承载前一步书签保存失败错误（或当前正处于带书签错误的初始化流程），严禁清空前一步错误（P2-12）
    if (preserveError !== null) {
      kernel.setLastError(preserveError);
    } else if (!kernel.hasActiveInitBookmarkError()) {
      kernel.setLastError(null);
    }
    kernel.emit();

    try {
      const response = await deps.focusOrOpenRepo({
        path,
        preferredWindowLabel,
        requestId: kernel.nextRequestId('bookmarks-open'),
      });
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

      const focusedExistingWindow = response.outcome === 'FocusedExisting';
      const openedNewWindow = response.outcome === 'OpenedNew';
      const reservedConcurrent = response.outcome === 'ReservedConcurrent';

      // 仅确认已打开或聚焦既有窗口时记录本地打开映射，严格排除 ReservedConcurrent（R1-P2-03）
      if (focusedExistingWindow || openedNewWindow) {
        kernel.recordConfirmedOpenWindow({
          repoId: response.repoId,
          windowLabel: response.windowLabel,
          canonicalWorktreePath: response.canonicalWorktreePath,
          canonicalGitDirPath: response.canonicalGitDirPath,
        });
      }

      // 仅当实际响应的 response.repoId 与附着的初始化上下文 repoId 严格一致时，才合并默认分支与书签保存失败状态（P2-06 / P2-12）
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
      return result;
    } catch (err) {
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
      const normalized = sanitizeBookmarkError(normalizeCommandError(err));
      if (preserveError !== null && requestedInitContext !== null) {
        kernel.setLastError(
          buildInitBookmarkPartialError({
            defaultBranch: requestedInitContext.defaultBranch,
            worktreePath: path,
            bookmarkError: preserveError,
            openError: normalized,
          }),
        );
      } else {
        kernel.setLastError(normalized);
      }
      kernel.emit();
      return {
        ok: false,
        response: null,
        focusedExistingWindow: false,
        openedNewWindow: false,
        reservedConcurrent: false,
        error: normalized,
      };
    } finally {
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
    preferredWindowLabel: string | null = deps.defaultPreferredWindowLabel,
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

    // 若计划在初始化后自动开窗，在进入添加书签之前即登记按 repoId 绑定的活跃初始化上下文，
    // 确保 addBookmark 暂停期间并发进入的等价路径普通开窗请求不会丢失默认分支与书签失败状态（P2-06 / P2-12）
    const activeInitToken =
      input.openAfterInit === true
        ? kernel.beginActiveInitContext({
            repoId: initResponse.repoId,
            defaultBranch: initResponse.defaultBranch,
            bookmarkError: null,
          })
        : null;

    let bookmarkAdded = false;
    let bookmarkError: CommandError | null = null;
    let openResult: BookmarksOpenRepoResult | null = null;
    let openError: CommandError | null = null;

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
        openResult = await openRepoInternal(
          initResponse.worktreePath,
          deps.defaultPreferredWindowLabel,
          {
            aliasPaths: [
              input.targetPath,
              initResponse.worktreePath,
              initResponse.gitDirPath,
            ],
            initContext: {
              repoId: initResponse.repoId,
              defaultBranch: initResponse.defaultBranch,
              bookmarkError,
            },
            preserveError: bookmarkError,
          },
        );
        if (!openResult.ok) {
          openError = openResult.error;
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

    if (bookmarkError !== null) {
      // 分别保留初始化、书签失败与开窗结果：若开窗成功（含并发保留位），明确告知仓库已初始化并打开，但添加书签失败（P2-12）
      const openOutcome =
        openResult !== null && openResult.ok && openResult.response !== null
          ? {
              windowLabel: openResult.response.windowLabel,
              focusedExistingWindow: openResult.focusedExistingWindow,
              openedNewWindow: openResult.openedNewWindow,
            }
          : null;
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
    } else if (openError === null) {
      if (openResult !== null && openResult.ok && openResult.response !== null) {
        const winLabel = openResult.response.windowLabel;
        const mergedNotice = openResult.focusedExistingWindow
          ? `已初始化新仓库（默认分支 ${initResponse.defaultBranch}）并聚焦窗口（${winLabel}）：${initResponse.worktreePath}`
          : openResult.openedNewWindow
            ? `已初始化新仓库（默认分支 ${initResponse.defaultBranch}）并在新窗口（${winLabel}）打开：${initResponse.worktreePath}`
            : `已初始化新仓库（默认分支 ${initResponse.defaultBranch}），仓库正在窗口（${winLabel}）打开中：${initResponse.worktreePath}`;
        kernel.setLastNotice(mergedNotice, 'repo_init');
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
