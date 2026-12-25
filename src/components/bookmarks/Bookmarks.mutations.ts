// 书签与文件夹持久化变更动作模块：覆盖文件夹 CRUD、书签增删改、置顶与重排
import { normalizeCommandError, type CommandError } from '$lib/ipc';
import {
  validateBookmarkMutationRequest,
  type BookmarkMutationRequest,
  type BookmarkStoreSnapshot,
} from '$lib/ipc_m11';
import {
  buildPinnedBookmarkOrder,
  cloneBookmarkStoreSnapshot,
  containsControlChar,
  deriveDefaultBookmarkName,
  sanitizeBookmarkError,
} from './Bookmarks.helpers';
import type {
  BookmarksActionResult,
  BookmarksControllerKernel,
} from './Bookmarks.types';

/** 书签变更子模块依赖 */
export interface BookmarksMutationDeps {
  mutateBookmarks: (
    request: BookmarkMutationRequest,
  ) => Promise<BookmarkStoreSnapshot>;
}

/** 书签与文件夹持久化变更动作集合 */
export interface BookmarksMutationActions {
  createFolder(
    name: string,
    parentId?: string | null,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  renameFolder(
    folderId: string,
    name: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  removeFolder(
    folderId: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  addBookmark(input: {
    name?: string;
    worktreePath: string;
    folderId?: string | null;
  }): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  updateBookmark(input: {
    bookmarkId: string;
    name: string;
    folderId: string | null;
  }): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  removeBookmark(
    bookmarkId: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  pinBookmark(
    bookmarkId: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  reorderBookmarks(
    folderIds: string[],
    bookmarkIds: string[],
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
}

/** 创建书签与文件夹变更动作：所有写操作均先校验契约，仅在后端持久化成功后提交快照，失败绝不写假书签 */
export function createBookmarksMutationActions(
  kernel: BookmarksControllerKernel,
  deps: BookmarksMutationDeps,
): BookmarksMutationActions {
  /** 执行单个受控书签存储变更，并同步推进变更版本号与释放过期刷新忙碌态 */
  async function runMutation(
    request: BookmarkMutationRequest,
    successNotice?: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    if (kernel.isDisposed()) {
      return { ok: false, data: null, error: null, stale: true };
    }
    const validation = validateBookmarkMutationRequest(request);
    if (!validation.ok) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: validation.errors.join('；'),
        retryable: false,
        details: { errors: validation.errors, kind: request.kind },
      };
      kernel.setLastError(err);
      kernel.emit();
      return { ok: false, data: null, error: err };
    }

    // 写前绝不做乐观插入假书签，严格等待后端持久化成功返回权威快照；
    // 立即作废并释放此前在途的列表加载与摘要刷新忙碌态（R1-P2-01）
    kernel.bumpMutationVersion();
    kernel.invalidateInFlightRefreshes();
    kernel.beginMutationCount();
    kernel.setLastError(null);
    kernel.emit();

    let mutationSettled = false;
    const settleMutation = (): void => {
      if (mutationSettled) {
        return;
      }
      mutationSettled = true;
      kernel.endMutationCount();
    };

    try {
      const next = await deps.mutateBookmarks(request);
      if (kernel.isDisposed()) {
        settleMutation();
        return { ok: false, data: null, error: null, stale: true };
      }
      kernel.bumpMutationVersion();
      const committedSeq = kernel.nextReadOrderSeq();
      kernel.setLastCommittedReadSeq(committedSeq);
      kernel.invalidateInFlightRefreshes();
      settleMutation();
      kernel.commitSnapshot(next);
      if (successNotice) {
        kernel.setLastNotice(successNotice);
      }
      kernel.emit();
      return {
        ok: true,
        data: cloneBookmarkStoreSnapshot(kernel.getSnapshot()),
        error: null,
      };
    } catch (err) {
      if (kernel.isDisposed()) {
        settleMutation();
        return { ok: false, data: null, error: null, stale: true };
      }
      const normalized = sanitizeBookmarkError(normalizeCommandError(err));
      settleMutation();
      kernel.setLastError(normalized);
      kernel.emit();
      return { ok: false, data: null, error: normalized };
    } finally {
      settleMutation();
    }
  }

  async function createFolder(
    name: string,
    parentId: string | null = null,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    return await runMutation(
      {
        kind: 'createFolder',
        name: name.trim(),
        parentId: parentId && parentId.trim().length > 0 ? parentId.trim() : null,
      },
      `已创建书签文件夹「${name.trim()}」。`,
    );
  }

  async function renameFolder(
    folderId: string,
    name: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    return await runMutation(
      {
        kind: 'renameFolder',
        folderId: folderId.trim(),
        name: name.trim(),
      },
      `已重命名文件夹为「${name.trim()}」。`,
    );
  }

  async function removeFolder(
    folderId: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    return await runMutation(
      {
        kind: 'removeFolder',
        folderId: folderId.trim(),
      },
      '已删除书签文件夹（原有子书签已自动移至上级）。',
    );
  }

  async function addBookmark(input: {
    name?: string;
    worktreePath: string;
    folderId?: string | null;
  }): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    const rawPath = input.worktreePath;
    if (rawPath.trim().length === 0 || containsControlChar(rawPath)) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: '请输入有效的本地 Git 仓库路径（非空且不含控制字符）。',
        retryable: false,
        details: { field: 'worktreePath' },
      };
      kernel.setLastError(err);
      kernel.emit();
      return { ok: false, data: null, error: err };
    }

    const resolvedName =
      input.name !== undefined && input.name.trim().length > 0
        ? input.name.trim()
        : deriveDefaultBookmarkName(rawPath);

    return await runMutation(
      {
        kind: 'addBookmark',
        name: resolvedName,
        worktreePath: rawPath,
        folderId:
          input.folderId && input.folderId.trim().length > 0
            ? input.folderId.trim()
            : null,
      },
      `已添加书签「${resolvedName}」。`,
    );
  }

  async function updateBookmark(input: {
    bookmarkId: string;
    name: string;
    folderId: string | null;
  }): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    return await runMutation(
      {
        kind: 'updateBookmark',
        bookmarkId: input.bookmarkId.trim(),
        name: input.name.trim(),
        folderId:
          input.folderId && input.folderId.trim().length > 0
            ? input.folderId.trim()
            : null,
      },
      `已更新书签「${input.name.trim()}」。`,
    );
  }

  async function removeBookmark(
    bookmarkId: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    return await runMutation(
      {
        kind: 'removeBookmark',
        bookmarkId: bookmarkId.trim(),
      },
      '已移除书签。',
    );
  }

  async function pinBookmark(
    bookmarkId: string,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    const nextOrder = buildPinnedBookmarkOrder(
      kernel.getSnapshot().bookmarks,
      bookmarkId,
    );
    if (nextOrder === null) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: `未找到需要置顶的书签：${bookmarkId}`,
        retryable: false,
        details: { bookmarkId },
      };
      kernel.setLastError(err);
      kernel.emit();
      return { ok: false, data: null, error: err };
    }
    return await runMutation(
      {
        kind: 'reorder',
        folderIds: [],
        bookmarkIds: nextOrder,
      },
      '已将书签置顶。',
    );
  }

  async function reorderBookmarks(
    folderIds: string[],
    bookmarkIds: string[],
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    return await runMutation({
      kind: 'reorder',
      folderIds,
      bookmarkIds,
    });
  }

  return {
    createFolder,
    renameFolder,
    removeFolder,
    addBookmark,
    updateBookmark,
    removeBookmark,
    pinBookmark,
    reorderBookmarks,
  };
}
