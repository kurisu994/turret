// 书签与多仓管理无头控制器入口：维护状态内核、订阅派发、折叠与打开窗口态，并组合刷新/变更/仓库动作子模块
import type { CommandError } from '$lib/ipc';
import {
  bookmarksList,
  bookmarksMutate,
  repoInit,
  repoListRefs,
  windowFocusOrOpenRepo,
  type BookmarkStoreSnapshot,
} from '$lib/ipc_m11';
import {
  cloneBookmarkStoreSnapshot,
  normalizeBookmarkPathKey,
} from './Bookmarks.helpers';
import { createBookmarksMutationActions } from './Bookmarks.mutations';
import { createBookmarksRefreshActions } from './Bookmarks.refresh';
import { createBookmarksRepoActions } from './Bookmarks.repo-actions';
import {
  EMPTY_BOOKMARK_STORE_SNAPSHOT,
  type BookmarksController,
  type BookmarksControllerKernel,
  type BookmarksControllerOptions,
  type BookmarksControllerState,
  type BookmarksInFlightInitContext,
  type BookmarksNoticeCategory,
  type BookmarksOpenRepoResult,
  type OpenWindowMatchState,
} from './Bookmarks.types';

/**
 * 创建书签与多仓管理无头控制器：
 * - 全部书签/文件夹 CRUD 仅在后端 `bookmarksMutate` 成功后落定状态，失败绝不写入假书签；
 * - 维护单调刷新与变更版本号，自动丢弃迟到旧刷新响应，防止覆盖更新后的书签列表；
 * - 点击打开仓库经 `windowFocusOrOpenRepo` 聚焦已有原窗或新开窗口，并发点击同路径自动合并防重；
 * - 支持全量 `refreshBookmarks()` 与按需 `refreshSummaries()`（可针对已打开仓库经 `repoListRefs` 刷新差值与脏状态）。
 */
export function createBookmarksController(
  options: BookmarksControllerOptions = {},
): BookmarksController {
  const listBookmarksFn = options.listBookmarks ?? bookmarksList;
  const mutateBookmarksFn = options.mutateBookmarks ?? bookmarksMutate;
  const focusOrOpenRepoFn = options.focusOrOpenRepo ?? windowFocusOrOpenRepo;
  const initRepoFn = options.initRepo ?? repoInit;
  const listRefsFn = options.listRefs ?? repoListRefs;
  const nowFn = options.now ?? (() => Date.now());
  const defaultPreferredWindowLabel = options.preferredWindowLabel ?? null;

  let snapshot: BookmarkStoreSnapshot = options.initialSnapshot
    ? cloneBookmarkStoreSnapshot(options.initialSnapshot)
    : cloneBookmarkStoreSnapshot(EMPTY_BOOKMARK_STORE_SNAPSHOT);
  let loaded =
    options.initialSnapshot !== undefined && options.initialSnapshot !== null;
  let loading = false;
  let refreshingSummaries = false;
  let mutating = false;
  let openingPath: string | null = null;
  let initializing = false;
  let lastError: CommandError | null = null;
  let lastNotice: string | null = null;
  let lastNoticeCategory: BookmarksNoticeCategory | null = null;
  let lastFocusedResult: BookmarksOpenRepoResult | null = null;
  let disposed = false;

  const collapsedFolderIds = new Set<string>(
    options.initialCollapsedFolderIds ?? [],
  );
  const knownOpenRepoIds = new Set<string>(options.openRepoIds ?? []);
  const knownOpenPaths = new Set<string>();
  for (const p of options.openRepoPaths ?? []) {
    if (p.trim().length > 0) {
      knownOpenPaths.add(normalizeBookmarkPathKey(p));
    }
  }
  const knownWindowsByRepoId = new Map<string, string>(
    Object.entries(options.openWindowsByRepoId ?? {}),
  );

  interface InFlightOpenEntry {
    keys: Set<string>;
    /** 按目标 repoId 索引的候选初始化上下文，合并前必须与实际响应 repoId 严格相等（P2-06） */
    initContextsByRepoId: Map<string, BookmarksInFlightInitContext>;
  }

  let inFlightOpenSeq = 0;
  let activeInitSeq = 0;
  const inFlightOpens = new Map<number, InFlightOpenEntry>();
  /** 当前仍在执行 addBookmark / openAfterInit 阶段的初始化上下文（按令牌隔离，结束立即清理） */
  const activeInitContexts = new Map<number, BookmarksInFlightInitContext>();
  const listeners = new Set<(state: BookmarksControllerState) => void>();

  let mutationVersion = 0;
  let readOrderSeq = 0;
  let lastCommittedReadSeq = 0;
  let loadBookmarksSeq = 0;
  let activeLoadBookmarksToken: number | null = null;
  let summaryRefreshSeq = 0;
  let activeSummaryRefreshToken: number | null = null;
  let inFlightMutations = 0;
  let requestCounter = 0;

  /** 作废此前在途的列表加载与摘要刷新并立即释放忙碌态，防止刷新后立刻置顶/编辑导致按钮永久禁用（R1-P2-01） */
  function invalidateInFlightRefreshes(): void {
    activeLoadBookmarksToken = null;
    activeSummaryRefreshToken = null;
    loading = false;
    refreshingSummaries = false;
  }

  function nextRequestId(prefix: string): string {
    requestCounter += 1;
    return `${prefix}-${nowFn()}-${requestCounter}`;
  }

  function getState(): BookmarksControllerState {
    const windowsRecord: Record<string, string> = {};
    for (const [repoId, label] of knownWindowsByRepoId.entries()) {
      windowsRecord[repoId] = label;
    }
    return {
      snapshot: cloneBookmarkStoreSnapshot(snapshot),
      loaded,
      loading,
      refreshingSummaries,
      mutating,
      openingPath,
      initializing,
      collapsedFolderIds: Array.from(collapsedFolderIds),
      lastError,
      lastNotice,
      lastNoticeCategory,
      lastFocusedResult,
      knownOpenRepoIds: Array.from(knownOpenRepoIds),
      knownOpenPaths: Array.from(knownOpenPaths),
      knownWindowsByRepoId: windowsRecord,
      disposed,
    };
  }

  function emit(): void {
    if (disposed) {
      return;
    }
    const current = getState();
    for (const listener of listeners) {
      listener(current);
    }
  }

  function commitSnapshot(next: BookmarkStoreSnapshot): void {
    snapshot = cloneBookmarkStoreSnapshot(next);
    loaded = true;
    // 自动清理已不存在文件夹的折叠记录
    const validFolderIds = new Set(snapshot.folders.map((f) => f.id));
    for (const id of Array.from(collapsedFolderIds)) {
      if (!validFolderIds.has(id)) {
        collapsedFolderIds.delete(id);
      }
    }
    options.onSnapshotChange?.(cloneBookmarkStoreSnapshot(snapshot));
  }

  function subscribe(
    listener: (state: BookmarksControllerState) => void,
  ): () => void {
    listeners.add(listener);
    return () => {
      listeners.delete(listener);
    };
  }

  function setExternalSnapshot(next: BookmarkStoreSnapshot): void {
    if (disposed) {
      return;
    }
    mutationVersion += 1;
    readOrderSeq += 1;
    lastCommittedReadSeq = readOrderSeq;
    invalidateInFlightRefreshes();
    snapshot = cloneBookmarkStoreSnapshot(next);
    loaded = true;
    emit();
  }

  function setOpenWindowInfo(info: OpenWindowMatchState): void {
    if (disposed) {
      return;
    }
    const hasExternalIds = info.openRepoIds !== undefined;
    const hasExternalWindows = info.openWindowsByRepoId !== undefined;
    if (hasExternalIds || hasExternalWindows) {
      knownOpenRepoIds.clear();
    }
    if (info.openRepoIds !== undefined) {
      for (const id of info.openRepoIds) {
        if (id.trim().length > 0) {
          knownOpenRepoIds.add(id.trim());
        }
      }
    }
    if (info.openWindowsByRepoId !== undefined) {
      knownWindowsByRepoId.clear();
      for (const [repoId, label] of Object.entries(info.openWindowsByRepoId)) {
        if (repoId.trim().length > 0 && label.trim().length > 0) {
          knownWindowsByRepoId.set(repoId.trim(), label.trim());
          knownOpenRepoIds.add(repoId.trim());
        }
      }
    }
    if (info.activeRepoId && info.activeRepoId.trim().length > 0) {
      knownOpenRepoIds.add(info.activeRepoId.trim());
    }
    if (info.openRepoPaths !== undefined) {
      knownOpenPaths.clear();
      for (const p of info.openRepoPaths) {
        if (p.trim().length > 0) {
          knownOpenPaths.add(normalizeBookmarkPathKey(p));
        }
      }
    }
    if (info.activeWorktreePath && info.activeWorktreePath.trim().length > 0) {
      knownOpenPaths.add(normalizeBookmarkPathKey(info.activeWorktreePath));
    }
    emit();
  }

  function isFolderCollapsed(folderId: string): boolean {
    return collapsedFolderIds.has(folderId);
  }

  function setFolderCollapsed(folderId: string, collapsed: boolean): void {
    if (disposed) {
      return;
    }
    if (collapsed) {
      collapsedFolderIds.add(folderId);
    } else {
      collapsedFolderIds.delete(folderId);
    }
    emit();
  }

  function toggleFolderCollapsed(folderId: string): boolean {
    const next = !collapsedFolderIds.has(folderId);
    setFolderCollapsed(folderId, next);
    return next;
  }

  function clearFeedback(): void {
    if (disposed) {
      return;
    }
    lastError = null;
    lastNotice = null;
    lastNoticeCategory = null;
    emit();
  }

  function dispose(): void {
    disposed = true;
    invalidateInFlightRefreshes();
    inFlightMutations = 0;
    mutating = false;
    initializing = false;
    openingPath = null;
    listeners.clear();
    inFlightOpens.clear();
    activeInitContexts.clear();
  }

  const kernel: BookmarksControllerKernel = {
    isDisposed: () => disposed,
    getSnapshot: () => snapshot,
    getMutationVersion: () => mutationVersion,
    bumpMutationVersion: () => {
      mutationVersion += 1;
      return mutationVersion;
    },
    nextReadOrderSeq: () => {
      readOrderSeq += 1;
      return readOrderSeq;
    },
    getLastCommittedReadSeq: () => lastCommittedReadSeq,
    setLastCommittedReadSeq: (seq) => {
      lastCommittedReadSeq = seq;
    },
    nextLoadBookmarksToken: () => {
      loadBookmarksSeq += 1;
      return loadBookmarksSeq;
    },
    isActiveLoadBookmarksToken: (token) => activeLoadBookmarksToken === token,
    setActiveLoadBookmarksToken: (token) => {
      activeLoadBookmarksToken = token;
    },
    nextSummaryRefreshToken: () => {
      summaryRefreshSeq += 1;
      return summaryRefreshSeq;
    },
    isActiveSummaryRefreshToken: (token) => activeSummaryRefreshToken === token,
    setActiveSummaryRefreshToken: (token) => {
      activeSummaryRefreshToken = token;
    },
    setLoading: (value) => {
      loading = value;
    },
    setRefreshingSummaries: (value) => {
      refreshingSummaries = value;
    },
    beginMutationCount: () => {
      inFlightMutations += 1;
      mutating = true;
    },
    endMutationCount: () => {
      inFlightMutations = Math.max(0, inFlightMutations - 1);
      mutating = inFlightMutations > 0;
    },
    setOpeningPath: (path) => {
      openingPath = path;
    },
    getOpeningPath: () => openingPath,
    setInitializing: (value) => {
      initializing = value;
    },
    setLastError: (error) => {
      lastError = error;
    },
    getLastError: () => lastError,
    setLastNotice: (notice, category = 'general') => {
      lastNotice = notice;
      lastNoticeCategory = notice === null ? null : category;
    },
    setLastFocusedResult: (result) => {
      lastFocusedResult = result;
    },
    recordConfirmedOpenWindow: (info) => {
      if (info.repoId.trim().length > 0) {
        knownOpenRepoIds.add(info.repoId.trim());
        if (info.windowLabel.trim().length > 0) {
          knownWindowsByRepoId.set(
            info.repoId.trim(),
            info.windowLabel.trim(),
          );
        }
      }
      if (info.canonicalWorktreePath.trim().length > 0) {
        knownOpenPaths.add(
          normalizeBookmarkPathKey(info.canonicalWorktreePath),
        );
      }
      if (info.canonicalGitDirPath.trim().length > 0) {
        knownOpenPaths.add(normalizeBookmarkPathKey(info.canonicalGitDirPath));
      }
    },
    findInFlightOpenByKeys: (keys) => {
      for (const [token, entry] of inFlightOpens.entries()) {
        for (const key of keys) {
          if (key.length > 0 && entry.keys.has(key)) {
            return token;
          }
        }
      }
      return null;
    },
    beginInFlightOpen: (keys, initContext = null) => {
      inFlightOpenSeq += 1;
      const token = inFlightOpenSeq;
      const keySet = new Set<string>();
      for (const key of keys) {
        if (key.length > 0) {
          keySet.add(key);
        }
      }
      const contextMap = new Map<string, BookmarksInFlightInitContext>();
      // 继承此刻所有正在执行中的初始化上下文，最终仅在响应 repoId 严格匹配时才会消费（P2-06）
      for (const activeCtx of activeInitContexts.values()) {
        if (activeCtx.repoId.trim().length > 0) {
          contextMap.set(activeCtx.repoId.trim(), { ...activeCtx });
        }
      }
      if (initContext && initContext.repoId.trim().length > 0) {
        contextMap.set(initContext.repoId.trim(), { ...initContext });
      }
      inFlightOpens.set(token, {
        keys: keySet,
        initContextsByRepoId: contextMap,
      });
      return token;
    },
    attachInFlightOpenInitContext: (openToken, keys, context) => {
      const entry = inFlightOpens.get(openToken);
      if (!entry) {
        return;
      }
      for (const key of keys) {
        if (key.length > 0) {
          entry.keys.add(key);
        }
      }
      const repoId = context.repoId.trim();
      const defaultBranch = context.defaultBranch.trim();
      if (repoId.length > 0 && defaultBranch.length > 0) {
        entry.initContextsByRepoId.set(repoId, {
          repoId,
          defaultBranch,
          bookmarkError: context.bookmarkError,
        });
      }
    },
    resolveInFlightOpenInitContext: (openToken, actualRepoId) => {
      const entry = inFlightOpens.get(openToken);
      const repoId = actualRepoId.trim();
      if (!entry || repoId.length === 0) {
        return null;
      }
      const matched = entry.initContextsByRepoId.get(repoId);
      return matched ? { ...matched } : null;
    },
    finishInFlightOpen: (openToken) => {
      inFlightOpens.delete(openToken);
    },
    beginActiveInitContext: (context) => {
      activeInitSeq += 1;
      const initToken = activeInitSeq;
      const normalized: BookmarksInFlightInitContext = {
        repoId: context.repoId.trim(),
        defaultBranch: context.defaultBranch.trim(),
        bookmarkError: context.bookmarkError,
      };
      if (normalized.repoId.length > 0 && normalized.defaultBranch.length > 0) {
        activeInitContexts.set(initToken, normalized);
        // 同步广播给此刻已在途的开窗请求，仅在其响应 repoId 与本次初始化一致时生效
        for (const entry of inFlightOpens.values()) {
          entry.initContextsByRepoId.set(normalized.repoId, { ...normalized });
        }
      }
      return initToken;
    },
    updateActiveInitContextBookmarkError: (initToken, bookmarkError) => {
      const current = activeInitContexts.get(initToken);
      if (!current) {
        return;
      }
      const updated: BookmarksInFlightInitContext = {
        ...current,
        bookmarkError,
      };
      activeInitContexts.set(initToken, updated);
      for (const entry of inFlightOpens.values()) {
        if (entry.initContextsByRepoId.has(updated.repoId)) {
          entry.initContextsByRepoId.set(updated.repoId, { ...updated });
        }
      }
    },
    finishActiveInitContext: (initToken) => {
      activeInitContexts.delete(initToken);
    },
    hasActiveInitBookmarkError: () => {
      for (const ctx of activeInitContexts.values()) {
        if (ctx.bookmarkError !== null) {
          return true;
        }
      }
      return false;
    },
    invalidateInFlightRefreshes,
    nextRequestId,
    commitSnapshot,
    emit,
  };

  const refreshActions = createBookmarksRefreshActions(kernel, {
    listBookmarks: listBookmarksFn,
    listRefs: listRefsFn,
  });

  const mutationActions = createBookmarksMutationActions(kernel, {
    mutateBookmarks: mutateBookmarksFn,
  });

  const repoActions = createBookmarksRepoActions(kernel, {
    focusOrOpenRepo: focusOrOpenRepoFn,
    initRepo: initRepoFn,
    defaultPreferredWindowLabel,
    addBookmark: mutationActions.addBookmark,
    onRepoOpened: options.onRepoOpened,
    onRepoInitialized: options.onRepoInitialized,
    onRequestClone: options.onRequestClone,
  });

  return {
    getState,
    subscribe,
    setExternalSnapshot,
    setOpenWindowInfo,
    isFolderCollapsed,
    toggleFolderCollapsed,
    setFolderCollapsed,
    ...refreshActions,
    ...mutationActions,
    ...repoActions,
    clearFeedback,
    dispose,
  };
}
