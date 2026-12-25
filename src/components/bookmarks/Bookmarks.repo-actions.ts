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
  onRepoInitialized?: (response: InitRepoResponse) => void;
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

/** 创建仓库聚焦/打开、初始化新仓与 Clone 触发动作 */
export function createBookmarksRepoActions(
  kernel: BookmarksControllerKernel,
  deps: BookmarksRepoActionDeps,
): BookmarksRepoActions {
  /** 聚焦已有同仓窗口或新开仓库窗口，并对同路径并发点击去重防抖 */
  async function openRepo(
    path: string,
    preferredWindowLabel: string | null = deps.defaultPreferredWindowLabel,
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

    const dedupKey = normalizeBookmarkPathKey(path);
    if (kernel.hasInFlightOpenKey(dedupKey)) {
      return {
        ok: true,
        response: null,
        focusedExistingWindow: false,
        openedNewWindow: false,
        reservedConcurrent: true,
        error: null,
      };
    }

    kernel.addInFlightOpenKey(dedupKey);
    kernel.setOpeningPath(path);
    kernel.setLastError(null);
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

      const result: BookmarksOpenRepoResult = {
        ok: true,
        response,
        focusedExistingWindow,
        openedNewWindow,
        reservedConcurrent,
        error: null,
      };
      kernel.setLastFocusedResult(result);
      if (focusedExistingWindow) {
        kernel.setLastNotice(
          `已聚焦已有仓库窗口（${response.windowLabel}）：${response.canonicalWorktreePath}`,
        );
      } else if (openedNewWindow) {
        kernel.setLastNotice(
          `已在新窗口（${response.windowLabel}）打开仓库：${response.canonicalWorktreePath}`,
        );
      } else {
        kernel.setLastNotice(
          `仓库正在窗口（${response.windowLabel}）打开中，已合并本次请求。`,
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
      kernel.setLastError(normalized);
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
      kernel.deleteInFlightOpenKey(dedupKey);
      if (kernel.getOpeningPath() === path) {
        kernel.setOpeningPath(null);
      }
      kernel.emit();
    }
  }

  /** 初始化新本地仓库，并在成功后按需自动加入书签与打开仓库窗口（失败绝不写入假书签） */
  async function initRepo(
    input: BookmarksInitRepoInput,
  ): Promise<BookmarksInitRepoResult> {
    if (kernel.isDisposed()) {
      return {
        ok: false,
        initResponse: null,
        bookmarkAdded: false,
        openResult: null,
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
        openResult: null,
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
          openResult: null,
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
        openResult: null,
        snapshot: null,
        error: normalized,
      };
    }

    if (kernel.isDisposed()) {
      return {
        ok: false,
        initResponse: null,
        bookmarkAdded: false,
        openResult: null,
        snapshot: null,
        error: null,
      };
    }

    kernel.setInitializing(false);
    deps.onRepoInitialized?.(initResponse);

    let bookmarkAdded = false;
    let secondaryError: CommandError | null = null;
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
        secondaryError = addRes.error;
      }
    }

    let openResult: BookmarksOpenRepoResult | null = null;
    if (input.openAfterInit === true) {
      openResult = await openRepo(initResponse.worktreePath);
      if (!openResult.ok && secondaryError === null) {
        secondaryError = openResult.error;
      }
    }

    if (secondaryError === null) {
      kernel.setLastNotice(
        `已初始化新仓库（默认分支 ${initResponse.defaultBranch}）：${initResponse.worktreePath}`,
      );
    }
    kernel.emit();

    return {
      ok: true,
      initResponse,
      bookmarkAdded,
      openResult,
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
