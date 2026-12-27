<script module lang="ts">
  import { getIpcTransportAdapter, isTauriRuntime } from '$lib/ipc';
  import {
    bookmarksList,
    bookmarksMutate,
    repoInit,
    repoListRefs,
    windowFocusOrOpenRepo,
    type BookmarkEntry,
    type BookmarkFolder,
    type BookmarkStoreSnapshot,
    type RecentRepoEntry,
  } from '$lib/ipc_m11';
  import {
    EMPTY_BOOKMARK_STORE_SNAPSHOT,
    type BookmarksCloneRequest,
    type BookmarksOpenRepoResult,
    type BookmarksInitRepoCallbackMeta,
    type BookmarksInitRepoInput,
    type BookmarksInitRepoResult,
    type BookmarksActionResult,
    type BookmarkFolderTreeGroup,
    type BookmarksGroupedView,
    type BookmarksRefreshSummaryOptions,
    type BookmarksIpcDeps,
    type OpenWindowMatchState,
    type RepoOpenWindowStatus,
    type BookmarksControllerState,
    type BookmarksControllerOptions,
    type BookmarksController,
    type BookmarksNoticeCategory,
    type BookmarksProps,
  } from './Bookmarks.types';
  import {
    cloneBookmarkStoreSnapshot,
    normalizeBookmarkPathKey,
    deriveDefaultBookmarkName,
    sanitizeBookmarkError,
    formatHeadRefLabel,
    formatLastFetchTime,
    formatLastOpenedTime,
    formatSyncDeltaSummary,
    buildBookmarkSummaryFromRefTree,
    buildPinnedBookmarkOrder,
    groupBookmarksByFolder,
    isRepoMarkedOpen,
  } from './Bookmarks.helpers';
  import { createBookmarksController } from './Bookmarks.controller';
  export {
    EMPTY_BOOKMARK_STORE_SNAPSHOT, cloneBookmarkStoreSnapshot, normalizeBookmarkPathKey,
    deriveDefaultBookmarkName, sanitizeBookmarkError, formatHeadRefLabel,
    formatLastFetchTime, formatLastOpenedTime, formatSyncDeltaSummary,
    buildBookmarkSummaryFromRefTree, buildPinnedBookmarkOrder, groupBookmarksByFolder,
    isRepoMarkedOpen, createBookmarksController, type BookmarksCloneRequest,
    type BookmarksOpenRepoResult, type BookmarksInitRepoCallbackMeta, type BookmarksInitRepoInput, type BookmarksInitRepoResult,
    type BookmarksActionResult, type BookmarkFolderTreeGroup, type BookmarksGroupedView,
    type BookmarksRefreshSummaryOptions, type BookmarksIpcDeps, type OpenWindowMatchState,
    type RepoOpenWindowStatus, type BookmarksControllerState, type BookmarksControllerOptions,
    type BookmarksController, type BookmarksNoticeCategory, type BookmarksProps,
  };
</script>

<script lang="ts">
  // 仓库书签启动台协调入口：维护控制器生命周期、筛选分组与窗口打开态同步，并装配顶栏/表单/树视图/最近仓库子组件
  import { untrack } from 'svelte';
  import { pickDirectoryDialog } from '$lib/ipc';
  import BookmarkRecentList from './BookmarkRecentList.svelte';
  import BookmarksActionForms from './BookmarksActionForms.svelte';
  import BookmarksHeaderBar from './BookmarksHeaderBar.svelte';
  import BookmarkTreeSection from './BookmarkTreeSection.svelte';

  let {
    snapshot = undefined,
    controller = undefined,
    autoLoad = true,
    active = true,
    idPrefix = 'bookmarks',
    activeRepoId = null,
    activeWorktreePath = null,
    openRepoIds = undefined,
    openRepoPaths = undefined,
    openWindowsByRepoId = undefined,
    preferredWindowLabel = null,
    initialCollapsedFolderIds = [],
    suppressHostHandledNotices = false,
    listBookmarks = undefined,
    mutateBookmarks = undefined,
    focusOrOpenRepo = undefined,
    initRepo = undefined,
    listRefs = undefined,
    onSnapshotChange = undefined,
    onOpenRepo = undefined,
    onRepoInitialized = undefined,
    onRequestClone = undefined,
    pickDirectory = undefined,
  }: BookmarksProps = $props();

  const internalController = createBookmarksController({
    initialSnapshot: untrack(() => snapshot ?? null),
    initialCollapsedFolderIds: untrack(() => initialCollapsedFolderIds),
    openRepoIds: untrack(() => openRepoIds),
    openRepoPaths: untrack(() => openRepoPaths),
    openWindowsByRepoId: untrack(() => openWindowsByRepoId),
    preferredWindowLabel: untrack(() => preferredWindowLabel),
    getPreferredWindowLabel: () => preferredWindowLabel,
    listBookmarks: () => (listBookmarks ?? bookmarksList)(),
    mutateBookmarks: (req) => (mutateBookmarks ?? bookmarksMutate)(req),
    focusOrOpenRepo: (req) => (focusOrOpenRepo ?? windowFocusOrOpenRepo)(req),
    initRepo: (req) => (initRepo ?? repoInit)(req),
    listRefs: (req) => (listRefs ?? repoListRefs)(req),
    onSnapshotChange: (next) => onSnapshotChange?.(next),
    onRepoOpened: (res) => onOpenRepo?.(res),
    onRepoInitialized: (res, meta) =>
      meta ? onRepoInitialized?.(res, meta) : onRepoInitialized?.(res),
    onRequestClone: (req) => onRequestClone?.(req),
  });

  const activeController = $derived<BookmarksController>(
    controller ?? internalController,
  );

  let stateTick = $state<number>(0);
  let filterQuery = $state<string>('');
  let activePanel = $state<'none' | 'add' | 'init' | 'folder'>('none');
  let browsingLocalDirectory = $state<boolean>(false);

  // 订阅控制器状态变化以驱动视图同步，并在组件卸载时回收内部控制器
  $effect(() => {
    const ctrl = activeController;
    const unsubscribe = ctrl.subscribe(() => {
      untrack(() => {
        stateTick += 1;
      });
    });
    return () => {
      unsubscribe();
    };
  });

  $effect(() => {
    return () => {
      internalController.dispose();
    };
  });

  // 同步外部受控快照到控制器
  let lastSyncedExternalSnapshot: BookmarkStoreSnapshot | null | undefined =
    untrack(() => snapshot);
  $effect(() => {
    const ext = snapshot;
    if (ext !== undefined && ext !== null && ext !== lastSyncedExternalSnapshot) {
      lastSyncedExternalSnapshot = ext;
      untrack(() => {
        activeController.setExternalSnapshot(ext);
      });
    }
  });

  // 同步外部已知打开窗口集合到控制器
  $effect(() => {
    const nextOpenIds = openRepoIds;
    const nextOpenPaths = openRepoPaths;
    const nextWindows = openWindowsByRepoId;
    const nextActiveId = activeRepoId;
    const nextActivePath = activeWorktreePath;
    untrack(() => {
      activeController.setOpenWindowInfo({
        activeRepoId: nextActiveId,
        activeWorktreePath: nextActivePath,
        openRepoIds: nextOpenIds,
        openRepoPaths: nextOpenPaths,
        openWindowsByRepoId: nextWindows,
      });
    });
  });

  // 面板每次挂载或重新激活时刷新权威书签与最近记录快照（即使外部曾传入初始 snapshot 也不长期跳过刷新，R1-P2-03）
  let wasActive = false;
  let lastRefreshedController: BookmarksController | null = null;
  $effect(() => {
    const ctrl = activeController;
    const shouldAutoLoad = autoLoad;
    const isNowActive = active;
    if (!isNowActive) {
      wasActive = false;
      return;
    }
    if (!shouldAutoLoad) {
      wasActive = true;
      return;
    }
    const activatedNow = !wasActive || lastRefreshedController !== ctrl;
    if (!activatedNow) {
      return;
    }
    wasActive = true;
    lastRefreshedController = ctrl;

    const canFetchAuthoritative =
      listBookmarks !== undefined ||
      controller !== undefined ||
      isTauriRuntime() ||
      getIpcTransportAdapter() !== null;
    const shouldFetch = untrack(() => {
      if (canFetchAuthoritative) {
        return true;
      }
      return !ctrl.getState().loaded;
    });
    if (shouldFetch) {
      void ctrl.refreshBookmarks();
    }
  });

  const controllerState = $derived.by<BookmarksControllerState>(() => {
    void stateTick;
    return activeController.getState();
  });

  const currentSnapshot = $derived<BookmarkStoreSnapshot>(
    controllerState.snapshot,
  );

  // 当父壳传入外部窗口打开映射时以其为权威来源，不将陈旧本地累积记录合并回来（R1-P2-03）
  const hasExternalOpenWindowAuthority = $derived(
    openRepoIds !== undefined ||
      openRepoPaths !== undefined ||
      openWindowsByRepoId !== undefined,
  );

  const openWindowState = $derived.by<OpenWindowMatchState>(() => {
    const mergedRepoIds = new Set<string>(
      hasExternalOpenWindowAuthority ? [] : controllerState.knownOpenRepoIds,
    );
    if (activeRepoId && activeRepoId.trim().length > 0) {
      mergedRepoIds.add(activeRepoId.trim());
    }
    if (openRepoIds) {
      for (const id of openRepoIds) {
        if (id.trim().length > 0) {
          mergedRepoIds.add(id.trim());
        }
      }
    }
    if (openWindowsByRepoId) {
      for (const [id, label] of Object.entries(openWindowsByRepoId)) {
        if (id.trim().length > 0 && label.trim().length > 0) {
          mergedRepoIds.add(id.trim());
        }
      }
    }

    const mergedPaths = new Set<string>(
      hasExternalOpenWindowAuthority ? [] : controllerState.knownOpenPaths,
    );
    if (activeWorktreePath && activeWorktreePath.trim().length > 0) {
      mergedPaths.add(normalizeBookmarkPathKey(activeWorktreePath));
    }
    if (openRepoPaths) {
      for (const p of openRepoPaths) {
        if (p.trim().length > 0) {
          mergedPaths.add(normalizeBookmarkPathKey(p));
        }
      }
    }

    const mergedWindows: Record<string, string> = hasExternalOpenWindowAuthority
      ? { ...(openWindowsByRepoId ?? {}) }
      : { ...controllerState.knownWindowsByRepoId };

    return {
      activeRepoId,
      activeWorktreePath,
      openRepoIds: mergedRepoIds,
      openRepoPaths: mergedPaths,
      openWindowsByRepoId: mergedWindows,
    };
  });

  const filteredSnapshot = $derived.by<BookmarkStoreSnapshot>(() => {
    const q = filterQuery.trim().toLowerCase();
    if (q.length === 0) {
      return currentSnapshot;
    }
    return {
      ...currentSnapshot,
      bookmarks: currentSnapshot.bookmarks.filter((entry) => {
        const branch = formatHeadRefLabel(entry.summary?.headRef ?? null).toLowerCase();
        return (
          entry.name.toLowerCase().includes(q) ||
          entry.worktreePath.toLowerCase().includes(q) ||
          branch.includes(q)
        );
      }),
      recents: currentSnapshot.recents.filter(
        (recent) =>
          recent.displayName.toLowerCase().includes(q) ||
          recent.worktreePath.toLowerCase().includes(q),
      ),
    };
  });

  const groupedView = $derived<BookmarksGroupedView>(
    groupBookmarksByFolder(
      filteredSnapshot,
      controllerState.collapsedFolderIds,
    ),
  );

  const bookmarkedPathKeys = $derived.by<ReadonlySet<string>>(() => {
    const keys = new Set<string>();
    for (const entry of currentSnapshot.bookmarks) {
      keys.add(normalizeBookmarkPathKey(entry.canonicalGitDirPath));
      keys.add(normalizeBookmarkPathKey(entry.worktreePath));
    }
    return keys;
  });

  const sortedFolders = $derived<BookmarkFolder[]>(
    [...currentSnapshot.folders].sort((a, b) => a.sortOrder - b.sortOrder),
  );

  const filterInputId = $derived(`${idPrefix}-filter-input`);

  // 仅抑制确实已由宿主壳通过 ShellNotices 接管展示且无残余错误的重复提示横幅：
  // - 存在 lastError（如初始化成功但添加书签失败）时，bookmarks-error-banner 始终完整可见；
  // - repo_open 在宿主托管模式下由主壳统一展示；
  // - repo_init 仅当宿主同时绑定了 onRepoInitialized 接管初始化提示时才抑制。
  const displayedNotice = $derived<string | null>(
    suppressHostHandledNotices &&
      controllerState.lastError === null &&
      (controllerState.lastNoticeCategory === 'repo_open' ||
        (controllerState.lastNoticeCategory === 'repo_init' &&
          onRepoInitialized !== undefined))
      ? null
      : controllerState.lastNotice,
  );

  function togglePanel(panel: 'add' | 'init' | 'folder'): void {
    activePanel = activePanel === panel ? 'none' : panel;
    activeController.clearFeedback();
  }

  function handleRequestCloneClick(): void {
    // Clone 分组选择由 CloneDialog 自身独立管理，绝不隐式沿用「添加已有仓库」表单中已取消或未提交的 addFolderId
    activeController.requestClone({
      folderId: null,
      suggestedTargetPath: null,
    });
  }

  function handleOpenRepo(worktreePath: string): void {
    void activeController.openRepo(worktreePath, preferredWindowLabel);
  }

  /** 启动台顶栏「打开本地仓库」：优先系统文件夹选择器直开，无原生弹窗环境自动展开添加面板 */
  async function handleOpenLocalDirectory(): Promise<void> {
    if (browsingLocalDirectory) {
      return;
    }
    browsingLocalDirectory = true;
    try {
      const picker = pickDirectory ?? pickDirectoryDialog;
      const outcome = await picker({
        title: '打开本地 Git 仓库',
        prompt: '打开',
        defaultPath: activeWorktreePath,
        canCreateDirectories: false,
      });
      if (outcome.status === 'selected') {
        void activeController.openRepo(outcome.path, preferredWindowLabel);
        return;
      }
      if (outcome.status === 'unsupported') {
        activePanel = 'add';
      }
    } catch {
      activePanel = 'add';
    } finally {
      browsingLocalDirectory = false;
    }
  }

  async function handleBrowseAddPath(currentPath: string): Promise<string | null> {
    const picker = pickDirectory ?? pickDirectoryDialog;
    try {
      const outcome = await picker({
        title: '选择已有本地 Git 仓库目录',
        prompt: '选择',
        defaultPath: currentPath.trim() || activeWorktreePath,
        canCreateDirectories: false,
      });
      return outcome.status === 'selected' ? outcome.path : null;
    } catch {
      return null;
    }
  }

  async function handleBrowseInitPath(currentPath: string): Promise<string | null> {
    const picker = pickDirectory ?? pickDirectoryDialog;
    try {
      const outcome = await picker({
        title: '选择或新建初始化仓库目录',
        prompt: '选择',
        defaultPath: currentPath.trim() || activeWorktreePath,
        canCreateDirectories: true,
      });
      return outcome.status === 'selected' ? outcome.path : null;
    } catch {
      return null;
    }
  }

  function handleRefreshBookmark(bookmarkId: string): void {
    void activeController.refreshSummaries({
      bookmarkIds: [bookmarkId],
      preferListRefs: true,
    });
  }

  function handleAddRecentToBookmarks(recent: RecentRepoEntry): void {
    void activeController.addBookmark({
      name: recent.displayName,
      worktreePath: recent.worktreePath,
      folderId: null,
    });
  }

  function getBookmarkOpenStatus(entry: BookmarkEntry): RepoOpenWindowStatus {
    return isRepoMarkedOpen(
      {
        repoId: entry.summary?.repoId ?? null,
        worktreePath: entry.worktreePath,
        canonicalGitDirPath: entry.canonicalGitDirPath,
      },
      openWindowState,
    );
  }

  function getRecentOpenStatus(recent: RecentRepoEntry): RepoOpenWindowStatus {
    return isRepoMarkedOpen(
      {
        worktreePath: recent.worktreePath,
        canonicalGitDirPath: recent.canonicalGitDirPath,
      },
      openWindowState,
    );
  }

  function isRecentBookmarked(recent: RecentRepoEntry): boolean {
    return (
      bookmarkedPathKeys.has(
        normalizeBookmarkPathKey(recent.canonicalGitDirPath),
      ) || bookmarkedPathKeys.has(normalizeBookmarkPathKey(recent.worktreePath))
    );
  }
</script>

<section
  class="bookmarks-root"
  data-testid="bookmarks-manager"
  data-focus-scope="bookmarks"
  data-loaded={controllerState.loaded ? 'true' : 'false'}
  data-loading={controllerState.loading ? 'true' : 'false'}
  data-refreshing={controllerState.refreshingSummaries ? 'true' : 'false'}
  aria-label="仓库书签管理器"
>
  <BookmarksHeaderBar
    bookmarkCount={currentSnapshot.bookmarks.length}
    recentCount={currentSnapshot.recents.length}
    {activePanel}
    loading={controllerState.loading}
    browsingDirectory={browsingLocalDirectory}
    refreshingSummaries={controllerState.refreshingSummaries}
    {filterInputId}
    {filterQuery}
    lastError={controllerState.lastError}
    lastNotice={displayedNotice}
    onOpenLocalDirectory={() => void handleOpenLocalDirectory()}
    onTogglePanel={togglePanel}
    onRequestClone={handleRequestCloneClick}
    onRefreshSummaries={() => void activeController.refreshSummaries()}
    onFilterQueryChange={(value) => {
      filterQuery = value;
    }}
    onClearFeedback={() => activeController.clearFeedback()}
  />

  <BookmarksActionForms
    {activePanel}
    {idPrefix}
    {sortedFolders}
    mutating={controllerState.mutating}
    initializing={controllerState.initializing}
    onAddBookmark={async (input) => (await activeController.addBookmark(input)).ok}
    onInitRepo={async (input) => (await activeController.initRepo(input)).ok}
    onCreateFolder={async (name, parentId) =>
      (await activeController.createFolder(name, parentId)).ok}
    onBrowseAddPath={handleBrowseAddPath}
    onBrowseInitPath={handleBrowseInitPath}
    onClosePanel={() => {
      activePanel = 'none';
    }}
  />

  <div class="bookmarks-body">
    <BookmarkTreeSection
      {groupedView}
      {sortedFolders}
      openingPath={controllerState.openingPath}
      refreshingSummaries={controllerState.refreshingSummaries}
      mutating={controllerState.mutating}
      {getBookmarkOpenStatus}
      onToggleFolderCollapsed={(folderId) =>
        activeController.toggleFolderCollapsed(folderId)}
      onRenameFolder={async (folderId, name) =>
        (await activeController.renameFolder(folderId, name)).ok}
      onRemoveFolder={(folderId) => void activeController.removeFolder(folderId)}
      onOpenRepo={handleOpenRepo}
      onRefreshBookmark={handleRefreshBookmark}
      onPinBookmark={(bookmarkId) =>
        void activeController.pinBookmark(bookmarkId)}
      onUpdateBookmark={async (input) =>
        (await activeController.updateBookmark(input)).ok}
      onRemoveBookmark={(bookmarkId) =>
        void activeController.removeBookmark(bookmarkId)}
    />

    <BookmarkRecentList
      recents={filteredSnapshot.recents}
      openingPath={controllerState.openingPath}
      mutating={controllerState.mutating}
      {getRecentOpenStatus}
      {isRecentBookmarked}
      onOpenRepo={handleOpenRepo}
      onAddRecentToBookmarks={handleAddRecentToBookmarks}
    />
  </div>
</section>

<style>
  .bookmarks-root {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    height: 100%;
    padding: var(--space-3);
    box-sizing: border-box;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    overflow-y: auto;
  }

  .bookmarks-body {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    min-height: 0;
  }
</style>
