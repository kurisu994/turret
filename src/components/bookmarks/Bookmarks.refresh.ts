// 书签只读加载与摘要刷新动作模块：负责全量加载、按需 repoListRefs 刷新与迟到响应版本淘汰
import { normalizeCommandError, type CommandError } from '$lib/ipc';
import type {
  BookmarkRepoSummary,
  BookmarkStoreSnapshot,
  ListRefsRequest,
  RefTreeSnapshot,
} from '$lib/ipc_m11';
import {
  buildBookmarkSummaryFromRefTree,
  cloneBookmarkStoreSnapshot,
  sanitizeBookmarkError,
} from './Bookmarks.helpers';
import type {
  BookmarksActionResult,
  BookmarksControllerKernel,
  BookmarksRefreshSummaryOptions,
} from './Bookmarks.types';

/** 书签读取与摘要刷新子模块依赖 */
export interface BookmarksRefreshDeps {
  listBookmarks: () => Promise<BookmarkStoreSnapshot>;
  listRefs: (request: ListRefsRequest) => Promise<RefTreeSnapshot>;
}

/** 书签读取与摘要刷新动作集合 */
export interface BookmarksRefreshActions {
  refreshBookmarks(): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
  refreshSummaries(
    options?: BookmarksRefreshSummaryOptions,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
}

/** 创建书签全量加载与按需摘要刷新动作，严格拦截过期或乱序返回并即时释放忙碌态（R1-P2-01） */
export function createBookmarksRefreshActions(
  kernel: BookmarksControllerKernel,
  deps: BookmarksRefreshDeps,
): BookmarksRefreshActions {
  /** 全量刷新书签存储快照 */
  async function refreshBookmarks(): Promise<
    BookmarksActionResult<BookmarkStoreSnapshot>
  > {
    if (kernel.isDisposed()) {
      return { ok: false, data: null, error: null, stale: true };
    }
    const myLoadToken = kernel.nextLoadBookmarksToken();
    const myReadSeq = kernel.nextReadOrderSeq();
    const startMutationVer = kernel.getMutationVersion();
    kernel.setActiveLoadBookmarksToken(myLoadToken);
    kernel.setLoading(true);
    kernel.setLastError(null);
    kernel.emit();

    const releaseLoadOwnership = (): boolean => {
      if (kernel.isActiveLoadBookmarksToken(myLoadToken)) {
        kernel.setActiveLoadBookmarksToken(null);
        kernel.setLoading(false);
        return true;
      }
      return false;
    };

    const isLoadStale = (): boolean =>
      !kernel.isActiveLoadBookmarksToken(myLoadToken) ||
      kernel.getMutationVersion() !== startMutationVer ||
      myReadSeq < kernel.getLastCommittedReadSeq();

    try {
      const fresh = await deps.listBookmarks();
      if (kernel.isDisposed()) {
        releaseLoadOwnership();
        return { ok: false, data: null, error: null, stale: true };
      }
      if (isLoadStale()) {
        if (releaseLoadOwnership()) {
          kernel.emit();
        }
        return { ok: false, data: null, error: null, stale: true };
      }
      kernel.setLastCommittedReadSeq(myReadSeq);
      releaseLoadOwnership();
      kernel.commitSnapshot(fresh);
      kernel.emit();
      return {
        ok: true,
        data: cloneBookmarkStoreSnapshot(kernel.getSnapshot()),
        error: null,
      };
    } catch (err) {
      if (kernel.isDisposed()) {
        releaseLoadOwnership();
        return { ok: false, data: null, error: null, stale: true };
      }
      if (isLoadStale()) {
        if (releaseLoadOwnership()) {
          kernel.emit();
        }
        return { ok: false, data: null, error: null, stale: true };
      }
      const normalized = sanitizeBookmarkError(normalizeCommandError(err));
      releaseLoadOwnership();
      kernel.setLastError(normalized);
      kernel.emit();
      return { ok: false, data: null, error: normalized };
    }
  }

  /** 按指定书签优先走 repoListRefs 刷新差值与脏态，或全量经 bookmarksList 刷新摘要 */
  async function refreshSummaries(
    refreshOptions?: BookmarksRefreshSummaryOptions,
  ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
    if (kernel.isDisposed()) {
      return { ok: false, data: null, error: null, stale: true };
    }
    const mySummaryToken = kernel.nextSummaryRefreshToken();
    const myReadSeq = kernel.nextReadOrderSeq();
    const startMutationVer = kernel.getMutationVersion();
    const targetIds =
      refreshOptions?.bookmarkIds && refreshOptions.bookmarkIds.length > 0
        ? Array.from(new Set(refreshOptions.bookmarkIds))
        : null;
    const preferListRefs = refreshOptions?.preferListRefs ?? true;

    kernel.setActiveSummaryRefreshToken(mySummaryToken);
    kernel.setRefreshingSummaries(true);
    kernel.setLastError(null);
    kernel.emit();

    const releaseSummaryOwnership = (): boolean => {
      if (kernel.isActiveSummaryRefreshToken(mySummaryToken)) {
        kernel.setActiveSummaryRefreshToken(null);
        kernel.setRefreshingSummaries(false);
        return true;
      }
      return false;
    };

    const isSummaryStale = (): boolean =>
      !kernel.isActiveSummaryRefreshToken(mySummaryToken) ||
      kernel.getMutationVersion() !== startMutationVer ||
      myReadSeq < kernel.getLastCommittedReadSeq();

    try {
      // 针对特定书签按需刷新：优先使用 repoListRefs（存在 repoId 时），缺省或未打开时回退 bookmarksList
      if (targetIds !== null && preferListRefs) {
        const snapshotAtStart = kernel.getSnapshot();
        const targetSet = new Set(targetIds);
        const targetedEntries = snapshotAtStart.bookmarks.filter((entry) =>
          targetSet.has(entry.id),
        );
        if (targetedEntries.length === 0) {
          releaseSummaryOwnership();
          kernel.emit();
          return {
            ok: true,
            data: cloneBookmarkStoreSnapshot(kernel.getSnapshot()),
            error: null,
          };
        }

        const updatedSummaryByBookmarkId = new Map<
          string,
          BookmarkRepoSummary | null
        >();
        const needsFallbackIds = new Set<string>();
        let firstRefError: CommandError | null = null;

        const refQueries: Array<
          Promise<{
            bookmarkId: string;
            summary: BookmarkRepoSummary | null;
            error: CommandError | null;
          }>
        > = [];

        for (const entry of targetedEntries) {
          const repoId = entry.summary?.repoId ?? null;
          if (repoId !== null && repoId.trim().length > 0) {
            refQueries.push(
              deps
                .listRefs({ repoId })
                .then((refTree) => ({
                  bookmarkId: entry.id,
                  summary: buildBookmarkSummaryFromRefTree(refTree),
                  error: null,
                }))
                .catch((err) => ({
                  bookmarkId: entry.id,
                  summary: null,
                  error: sanitizeBookmarkError(normalizeCommandError(err)),
                })),
            );
          } else {
            needsFallbackIds.add(entry.id);
          }
        }

        if (refQueries.length > 0) {
          const refResults = await Promise.all(refQueries);
          for (const item of refResults) {
            if (item.error === null && item.summary !== null) {
              updatedSummaryByBookmarkId.set(item.bookmarkId, item.summary);
            } else {
              if (firstRefError === null && item.error !== null) {
                firstRefError = item.error;
              }
              needsFallbackIds.add(item.bookmarkId);
            }
          }
        }

        let fallbackError: CommandError | null = null;
        if (needsFallbackIds.size > 0) {
          try {
            const fresh = await deps.listBookmarks();
            for (const freshBm of fresh.bookmarks) {
              if (needsFallbackIds.has(freshBm.id)) {
                updatedSummaryByBookmarkId.set(
                  freshBm.id,
                  freshBm.summary ? { ...freshBm.summary } : null,
                );
              }
            }
          } catch (err) {
            fallbackError = sanitizeBookmarkError(normalizeCommandError(err));
          }
        }

        if (kernel.isDisposed()) {
          releaseSummaryOwnership();
          return { ok: false, data: null, error: null, stale: true };
        }

        if (isSummaryStale()) {
          if (releaseSummaryOwnership()) {
            kernel.emit();
          }
          return { ok: false, data: null, error: null, stale: true };
        }

        if (updatedSummaryByBookmarkId.size === 0) {
          const finalErr = fallbackError ?? firstRefError;
          releaseSummaryOwnership();
          kernel.setLastError(finalErr);
          kernel.emit();
          return { ok: false, data: null, error: finalErr };
        }

        // 仅更新既有书签的 summary，绝不凭空写入假书签
        const current = kernel.getSnapshot();
        const nextSnapshot: BookmarkStoreSnapshot = {
          ...cloneBookmarkStoreSnapshot(current),
          bookmarks: current.bookmarks.map((entry) => {
            if (!updatedSummaryByBookmarkId.has(entry.id)) {
              return {
                ...entry,
                summary: entry.summary ? { ...entry.summary } : null,
              };
            }
            const nextSummary = updatedSummaryByBookmarkId.get(entry.id) ?? null;
            return {
              ...entry,
              summary: nextSummary ? { ...nextSummary } : null,
            };
          }),
        };

        kernel.setLastCommittedReadSeq(myReadSeq);
        releaseSummaryOwnership();
        kernel.commitSnapshot(nextSnapshot);
        kernel.setLastError(fallbackError);
        kernel.setLastNotice('书签工作区摘要与差值已刷新。');
        kernel.emit();
        return {
          ok: fallbackError === null,
          data: cloneBookmarkStoreSnapshot(kernel.getSnapshot()),
          error: fallbackError,
        };
      }

      // 全量刷新：经 bookmarksList 统一重算全部书签的分支、差值、脏状态与上次 Fetch 时间
      const fresh = await deps.listBookmarks();
      if (kernel.isDisposed()) {
        releaseSummaryOwnership();
        return { ok: false, data: null, error: null, stale: true };
      }
      if (isSummaryStale()) {
        if (releaseSummaryOwnership()) {
          kernel.emit();
        }
        return { ok: false, data: null, error: null, stale: true };
      }
      kernel.setLastCommittedReadSeq(myReadSeq);
      releaseSummaryOwnership();
      kernel.commitSnapshot(fresh);
      kernel.setLastNotice('全部书签差值与状态摘要已刷新。');
      kernel.emit();
      return {
        ok: true,
        data: cloneBookmarkStoreSnapshot(kernel.getSnapshot()),
        error: null,
      };
    } catch (err) {
      if (kernel.isDisposed()) {
        releaseSummaryOwnership();
        return { ok: false, data: null, error: null, stale: true };
      }
      if (isSummaryStale()) {
        if (releaseSummaryOwnership()) {
          kernel.emit();
        }
        return { ok: false, data: null, error: null, stale: true };
      }
      const normalized = sanitizeBookmarkError(normalizeCommandError(err));
      releaseSummaryOwnership();
      kernel.setLastError(normalized);
      kernel.emit();
      return { ok: false, data: null, error: normalized };
    }
  }

  return {
    refreshBookmarks,
    refreshSummaries,
  };
}
