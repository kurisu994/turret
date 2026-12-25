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
    type BookmarksOpenRepoResult, type BookmarksInitRepoInput, type BookmarksInitRepoResult,
    type BookmarksActionResult, type BookmarkFolderTreeGroup, type BookmarksGroupedView,
    type BookmarksRefreshSummaryOptions, type BookmarksIpcDeps, type OpenWindowMatchState,
    type RepoOpenWindowStatus, type BookmarksControllerState, type BookmarksControllerOptions,
    type BookmarksController, type BookmarksProps,
  };
</script>

<script lang="ts">
  // 仓库书签启动台：支持文件夹分组管理、工作区状态摘要与差值刷新、最近仓库、添加/Init/Clone 入口与单仓单窗聚焦防重
  import { untrack } from 'svelte';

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
    listBookmarks = undefined,
    mutateBookmarks = undefined,
    focusOrOpenRepo = undefined,
    initRepo = undefined,
    listRefs = undefined,
    onSnapshotChange = undefined,
    onOpenRepo = undefined,
    onRepoInitialized = undefined,
    onRequestClone = undefined,
  }: BookmarksProps = $props();

  const internalController = createBookmarksController({
    initialSnapshot: untrack(() => snapshot ?? null),
    initialCollapsedFolderIds: untrack(() => initialCollapsedFolderIds),
    openRepoIds: untrack(() => openRepoIds),
    openRepoPaths: untrack(() => openRepoPaths),
    openWindowsByRepoId: untrack(() => openWindowsByRepoId),
    preferredWindowLabel: untrack(() => preferredWindowLabel),
    listBookmarks: () => (listBookmarks ?? bookmarksList)(),
    mutateBookmarks: (req) => (mutateBookmarks ?? bookmarksMutate)(req),
    focusOrOpenRepo: (req) => (focusOrOpenRepo ?? windowFocusOrOpenRepo)(req),
    initRepo: (req) => (initRepo ?? repoInit)(req),
    listRefs: (req) => (listRefs ?? repoListRefs)(req),
    onSnapshotChange: (next) => onSnapshotChange?.(next),
    onRepoOpened: (res) => onOpenRepo?.(res),
    onRepoInitialized: (res) => onRepoInitialized?.(res),
    onRequestClone: (req) => onRequestClone?.(req),
  });

  const activeController = $derived<BookmarksController>(
    controller ?? internalController,
  );

  let stateTick = $state<number>(0);
  let filterQuery = $state<string>('');
  let activePanel = $state<'none' | 'add' | 'init' | 'folder'>('none');

  // 添加已有仓库表单状态
  let addPath = $state<string>('');
  let addName = $state<string>('');
  let addFolderId = $state<string>('');

  // Init 新仓库表单状态
  let initPath = $state<string>('');
  let initDefaultBranch = $state<string>('main');
  let initBookmarkName = $state<string>('');
  let initFolderId = $state<string>('');
  let initAddToBookmarks = $state<boolean>(true);
  let initOpenAfter = $state<boolean>(true);

  // 新建文件夹表单状态
  let newFolderName = $state<string>('');
  let newFolderParentId = $state<string>('');

  // 行内编辑文件夹状态
  let editingFolderId = $state<string | null>(null);
  let editingFolderName = $state<string>('');

  // 行内编辑书签状态（重命名 + 移动文件夹）
  let editingBookmarkId = $state<string | null>(null);
  let editingBookmarkName = $state<string>('');
  let editingBookmarkFolderId = $state<string>('');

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
  const addPathInputId = $derived(`${idPrefix}-add-path`);
  const addNameInputId = $derived(`${idPrefix}-add-name`);
  const addFolderSelectId = $derived(`${idPrefix}-add-folder`);
  const initPathInputId = $derived(`${idPrefix}-init-path`);
  const initBranchInputId = $derived(`${idPrefix}-init-branch`);
  const initNameInputId = $derived(`${idPrefix}-init-name`);
  const initFolderSelectId = $derived(`${idPrefix}-init-folder`);
  const initAddBookmarkId = $derived(`${idPrefix}-init-add-bookmark`);
  const initOpenAfterId = $derived(`${idPrefix}-init-open-after`);
  const newFolderNameInputId = $derived(`${idPrefix}-new-folder-name`);
  const newFolderParentSelectId = $derived(`${idPrefix}-new-folder-parent`);

  function togglePanel(panel: 'add' | 'init' | 'folder'): void {
    const nextPanel = activePanel === panel ? 'none' : panel;
    if (activePanel === 'add' && nextPanel !== 'add') {
      addPath = '';
      addName = '';
      addFolderId = '';
    }
    activePanel = nextPanel;
    activeController.clearFeedback();
  }

  async function handleAddBookmarkSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const res = await activeController.addBookmark({
      name: addName,
      worktreePath: addPath,
      folderId: addFolderId.length > 0 ? addFolderId : null,
    });
    if (res.ok) {
      addPath = '';
      addName = '';
      addFolderId = '';
      activePanel = 'none';
    }
  }

  async function handleInitRepoSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const res = await activeController.initRepo({
      targetPath: initPath,
      defaultBranch: initDefaultBranch.trim().length > 0 ? initDefaultBranch.trim() : null,
      bookmarkName: initBookmarkName.trim().length > 0 ? initBookmarkName.trim() : null,
      folderId: initFolderId.length > 0 ? initFolderId : null,
      addToBookmarks: initAddToBookmarks,
      openAfterInit: initOpenAfter,
    });
    if (res.ok) {
      initPath = '';
      initBookmarkName = '';
      activePanel = 'none';
    }
  }

  async function handleCreateFolderSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const res = await activeController.createFolder(
      newFolderName,
      newFolderParentId.length > 0 ? newFolderParentId : null,
    );
    if (res.ok) {
      newFolderName = '';
      newFolderParentId = '';
      activePanel = 'none';
    }
  }

  function startEditFolder(folder: BookmarkFolder): void {
    editingFolderId = folder.id;
    editingFolderName = folder.name;
  }

  function cancelEditFolder(): void {
    editingFolderId = null;
    editingFolderName = '';
  }

  async function handleSaveFolderRename(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (editingFolderId === null) {
      return;
    }
    const res = await activeController.renameFolder(
      editingFolderId,
      editingFolderName,
    );
    if (res.ok) {
      cancelEditFolder();
    }
  }

  function startEditBookmark(entry: BookmarkEntry): void {
    editingBookmarkId = entry.id;
    editingBookmarkName = entry.name;
    editingBookmarkFolderId = entry.folderId ?? '';
  }

  function cancelEditBookmark(): void {
    editingBookmarkId = null;
    editingBookmarkName = '';
    editingBookmarkFolderId = '';
  }

  async function handleSaveBookmarkEdit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (editingBookmarkId === null) {
      return;
    }
    const res = await activeController.updateBookmark({
      bookmarkId: editingBookmarkId,
      name: editingBookmarkName,
      folderId:
        editingBookmarkFolderId.length > 0 ? editingBookmarkFolderId : null,
    });
    if (res.ok) {
      cancelEditBookmark();
    }
  }

  function handleRequestCloneClick(): void {
    // Clone 分组选择由 CloneDialog 自身独立管理，绝不隐式沿用「添加已有仓库」表单中已取消或未提交的 addFolderId
    activeController.requestClone({
      folderId: null,
      suggestedTargetPath: null,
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

{#snippet bookmarkRow(entry: BookmarkEntry)}
  {@const openStatus = getBookmarkOpenStatus(entry)}
  {@const delta = formatSyncDeltaSummary(entry.summary)}
  {@const branchLabel = entry.summary
    ? formatHeadRefLabel(entry.summary.headRef)
    : null}
  {@const fetchLabel = entry.summary
    ? formatLastFetchTime(entry.summary.lastFetchTimestampMs)
    : '摘要不可用'}
  <li
    class="bookmark-item"
    data-testid={`bookmark-item-${entry.id}`}
    data-bookmark-id={entry.id}
    data-open={openStatus.isOpen ? 'true' : 'false'}
    data-dirty={entry.summary?.dirty ? 'true' : 'false'}
  >
    {#if editingBookmarkId === entry.id}
      <form
        class="inline-edit-form"
        data-testid={`bookmark-edit-form-${entry.id}`}
        onsubmit={handleSaveBookmarkEdit}
      >
        <input
          type="text"
          class="bm-input"
          aria-label="书签显示名称"
          data-testid={`bookmark-edit-name-${entry.id}`}
          value={editingBookmarkName}
          oninput={(event) => {
            editingBookmarkName = event.currentTarget.value;
          }}
        />
        <select
          class="bm-select"
          aria-label="所属书签文件夹"
          data-testid={`bookmark-edit-folder-${entry.id}`}
          value={editingBookmarkFolderId}
          onchange={(event) => {
            editingBookmarkFolderId = event.currentTarget.value;
          }}
        >
          <option value="">未分组</option>
          {#each sortedFolders as folder (folder.id)}
            <option value={folder.id}>{folder.name}</option>
          {/each}
        </select>
        <button
          type="submit"
          class="bm-btn bm-btn-primary bm-btn-compact"
          data-testid={`bookmark-edit-save-${entry.id}`}
          disabled={controllerState.mutating || editingBookmarkName.trim().length === 0}
        >
          保存
        </button>
        <button
          type="button"
          class="bm-btn bm-btn-compact"
          data-testid={`bookmark-edit-cancel-${entry.id}`}
          onclick={cancelEditBookmark}
        >
          取消
        </button>
      </form>
    {:else}
      <div class="bookmark-row">
        <button
          type="button"
          class={[
            'bookmark-open-btn',
            openStatus.isOpen && 'bookmark-open-btn-active',
          ]}
          data-testid={`bookmark-open-${entry.id}`}
          disabled={controllerState.openingPath === entry.worktreePath}
          onclick={() =>
            void activeController.openRepo(
              entry.worktreePath,
              preferredWindowLabel,
            )}
        >
          <span class="bookmark-icon" aria-hidden="true">
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <path d="M3.5 2.5h9v11l-4.5-2.8-4.5 2.8z" />
            </svg>
          </span>
          <span class="bookmark-main">
            <span class="bookmark-title-line">
              <span class="bookmark-name">{entry.name}</span>
              {#if openStatus.isOpen}
                <span
                  class="bm-badge bm-badge-open"
                  data-testid={`bookmark-open-badge-${entry.id}`}
                  title={openStatus.windowLabel
                    ? `已在窗口 ${openStatus.windowLabel} 打开，点击聚焦原窗`
                    : '已在窗口中打开，点击聚焦原窗'}
                >
                  已打开 · 聚焦窗口
                </span>
              {/if}
              {#if branchLabel}
                <span
                  class="bm-badge bm-badge-branch"
                  data-testid={`bookmark-branch-${entry.id}`}
                >
                  {branchLabel}
                </span>
              {:else}
                <span
                  class="bm-badge bm-badge-warning"
                  data-testid={`bookmark-unavailable-${entry.id}`}
                >
                  仓库不可访问
                </span>
              {/if}
              {#if entry.summary?.dirty}
                <span
                  class="bm-badge bm-badge-dirty"
                  data-testid={`bookmark-dirty-${entry.id}`}
                  title="存在未提交的工作区或暂存区变更"
                >
                  未提交变更
                </span>
              {/if}
            </span>

            <span class="bookmark-meta-line">
              <span class="bookmark-path" title={entry.worktreePath}>
                {entry.worktreePath}
              </span>
              {#if entry.summary}
                <span
                  class="bookmark-summary-strip"
                  aria-label={delta.ariaLabel}
                >
                  {#if delta.ahead > 0}
                    <span
                      class="delta-ahead"
                      data-testid={`bookmark-ahead-${entry.id}`}
                    >
                      ↑{delta.ahead}
                    </span>
                  {/if}
                  {#if delta.behind > 0}
                    <span
                      class="delta-behind"
                      data-testid={`bookmark-behind-${entry.id}`}
                    >
                      ↓{delta.behind}
                    </span>
                  {/if}
                  {#if delta.diverged}
                    <span
                      class="bm-badge bm-badge-diverged"
                      data-testid={`bookmark-diverged-${entry.id}`}
                    >
                      分叉
                    </span>
                  {/if}
                  <span
                    class="fetch-time"
                    data-testid={`bookmark-fetch-time-${entry.id}`}
                  >
                    {fetchLabel}
                  </span>
                </span>
              {/if}
            </span>
          </span>
        </button>

        <div class="bookmark-actions" role="group" aria-label={`书签 ${entry.name} 操作`}>
          <button
            type="button"
            class="bm-btn bm-btn-compact"
            data-testid={`bookmark-refresh-${entry.id}`}
            title="刷新该仓库的分支、差值与脏状态"
            disabled={controllerState.refreshingSummaries}
            onclick={() =>
              void activeController.refreshSummaries({
                bookmarkIds: [entry.id],
                preferListRefs: true,
              })}
          >
            刷新
          </button>
          <button
            type="button"
            class="bm-btn bm-btn-compact"
            data-testid={`bookmark-pin-${entry.id}`}
            title="将此书签置顶"
            disabled={controllerState.mutating}
            onclick={() => void activeController.pinBookmark(entry.id)}
          >
            置顶
          </button>
          <button
            type="button"
            class="bm-btn bm-btn-compact"
            data-testid={`bookmark-edit-${entry.id}`}
            title="重命名或移动所属文件夹"
            disabled={controllerState.mutating}
            onclick={() => startEditBookmark(entry)}
          >
            编辑
          </button>
          <button
            type="button"
            class="bm-btn bm-btn-danger bm-btn-compact"
            data-testid={`bookmark-remove-${entry.id}`}
            title="从书签列表移除（不删除磁盘文件）"
            disabled={controllerState.mutating}
            onclick={() => void activeController.removeBookmark(entry.id)}
          >
            移除
          </button>
        </div>
      </div>
    {/if}
  </li>
{/snippet}

<section
  class="bookmarks-root"
  data-testid="bookmarks-manager"
  data-focus-scope="bookmarks"
  data-loaded={controllerState.loaded ? 'true' : 'false'}
  data-loading={controllerState.loading ? 'true' : 'false'}
  data-refreshing={controllerState.refreshingSummaries ? 'true' : 'false'}
  aria-label="仓库书签管理器"
>
  <header class="bookmarks-header">
    <div class="header-heading">
      <h2 class="bookmarks-title">Bookmarks</h2>
      <span class="bookmarks-counts" data-testid="bookmarks-counts">
        {currentSnapshot.bookmarks.length} 个书签 · {currentSnapshot.recents.length} 个最近仓库
      </span>
    </div>

    <div class="header-actions" role="toolbar" aria-label="仓库书签操作">
      <button
        type="button"
        class={['bm-btn', activePanel === 'add' && 'bm-btn-active']}
        data-testid="bookmarks-toggle-add-btn"
        onclick={() => togglePanel('add')}
      >
        添加已有仓库
      </button>
      <button
        type="button"
        class={['bm-btn', activePanel === 'init' && 'bm-btn-active']}
        data-testid="bookmarks-toggle-init-btn"
        onclick={() => togglePanel('init')}
      >
        Init 新仓库
      </button>
      <button
        type="button"
        class="bm-btn bm-btn-primary"
        data-testid="bookmarks-clone-btn"
        onclick={handleRequestCloneClick}
      >
        Clone 仓库
      </button>
      <button
        type="button"
        class={['bm-btn', activePanel === 'folder' && 'bm-btn-active']}
        data-testid="bookmarks-toggle-folder-btn"
        onclick={() => togglePanel('folder')}
      >
        新建文件夹
      </button>
      <button
        type="button"
        class="bm-btn"
        data-testid="bookmarks-refresh-btn"
        disabled={controllerState.loading || controllerState.refreshingSummaries}
        onclick={() => void activeController.refreshSummaries()}
      >
        {controllerState.refreshingSummaries || controllerState.loading
          ? '刷新中…'
          : '刷新差值'}
      </button>
    </div>
  </header>

  <div class="bookmarks-search-bar">
    <label class="sr-only" for={filterInputId}>筛选书签与最近仓库</label>
    <input
      id={filterInputId}
      type="text"
      class="bm-input"
      data-testid="bookmarks-filter-input"
      placeholder="筛选书签名称、路径或当前分支…"
      value={filterQuery}
      oninput={(event) => {
        filterQuery = event.currentTarget.value;
      }}
    />
  </div>

  {#if controllerState.lastError}
    <div
      class="bm-banner bm-banner-error"
      role="alert"
      data-testid="bookmarks-error-banner"
      data-error-code={controllerState.lastError.code}
    >
      <span>
        [{controllerState.lastError.code}] {controllerState.lastError.message}
      </span>
      <button
        type="button"
        class="bm-btn bm-btn-compact"
        data-testid="bookmarks-error-dismiss"
        onclick={() => activeController.clearFeedback()}
      >
        关闭
      </button>
    </div>
  {/if}

  {#if controllerState.lastNotice}
    <div
      class="bm-banner bm-banner-notice"
      role="status"
      data-testid="bookmarks-notice-banner"
    >
      <span>{controllerState.lastNotice}</span>
      <button
        type="button"
        class="bm-btn bm-btn-compact"
        onclick={() => activeController.clearFeedback()}
      >
        关闭
      </button>
    </div>
  {/if}

  {#if activePanel === 'add'}
    <form
      class="bm-panel-form"
      data-testid="bookmarks-add-form"
      onsubmit={handleAddBookmarkSubmit}
    >
      <div class="form-title">添加已有本地 Git 仓库</div>
      <div class="form-grid">
        <div class="form-field">
          <label class="form-label" for={addPathInputId}>本地仓库路径</label>
          <input
            id={addPathInputId}
            type="text"
            class="bm-input bm-input-mono"
            data-testid="bookmarks-add-path-input"
            placeholder="/path/to/local/repo"
            value={addPath}
            disabled={controllerState.mutating}
            oninput={(event) => {
              addPath = event.currentTarget.value;
            }}
          />
        </div>
        <div class="form-field">
          <label class="form-label" for={addNameInputId}>显示别名（可选）</label>
          <input
            id={addNameInputId}
            type="text"
            class="bm-input"
            data-testid="bookmarks-add-name-input"
            placeholder="留空时自动取目录名"
            value={addName}
            disabled={controllerState.mutating}
            oninput={(event) => {
              addName = event.currentTarget.value;
            }}
          />
        </div>
        <div class="form-field">
          <label class="form-label" for={addFolderSelectId}>归属文件夹</label>
          <select
            id={addFolderSelectId}
            class="bm-select"
            data-testid="bookmarks-add-folder-select"
            value={addFolderId}
            disabled={controllerState.mutating}
            onchange={(event) => {
              addFolderId = event.currentTarget.value;
            }}
          >
            <option value="">未分组</option>
            {#each sortedFolders as folder (folder.id)}
              <option value={folder.id}>{folder.name}</option>
            {/each}
          </select>
        </div>
      </div>
      <div class="form-footer">
        <button
          type="button"
          class="bm-btn"
          onclick={() => {
            addPath = '';
            addName = '';
            addFolderId = '';
            activePanel = 'none';
          }}
        >
          取消
        </button>
        <button
          type="submit"
          class="bm-btn bm-btn-primary"
          data-testid="bookmarks-add-submit"
          disabled={controllerState.mutating || addPath.trim().length === 0}
        >
          {controllerState.mutating ? '校验并添加中…' : '确认添加'}
        </button>
      </div>
    </form>
  {/if}

  {#if activePanel === 'init'}
    <form
      class="bm-panel-form"
      data-testid="bookmarks-init-form"
      onsubmit={handleInitRepoSubmit}
    >
      <div class="form-title">初始化新的本地 Git 仓库 (git init)</div>
      <div class="form-grid">
        <div class="form-field">
          <label class="form-label" for={initPathInputId}>目标目录路径</label>
          <input
            id={initPathInputId}
            type="text"
            class="bm-input bm-input-mono"
            data-testid="bookmarks-init-path-input"
            placeholder="/path/to/new-repo"
            value={initPath}
            disabled={controllerState.initializing}
            oninput={(event) => {
              initPath = event.currentTarget.value;
            }}
          />
        </div>
        <div class="form-field">
          <label class="form-label" for={initBranchInputId}>默认分支名（可选）</label>
          <input
            id={initBranchInputId}
            type="text"
            class="bm-input bm-input-mono"
            data-testid="bookmarks-init-branch-input"
            placeholder="main"
            value={initDefaultBranch}
            disabled={controllerState.initializing}
            oninput={(event) => {
              initDefaultBranch = event.currentTarget.value;
            }}
          />
        </div>
        <div class="form-field">
          <label class="form-label" for={initNameInputId}>书签名称（可选）</label>
          <input
            id={initNameInputId}
            type="text"
            class="bm-input"
            data-testid="bookmarks-init-name-input"
            placeholder="留空时自动取目录名"
            value={initBookmarkName}
            disabled={controllerState.initializing}
            oninput={(event) => {
              initBookmarkName = event.currentTarget.value;
            }}
          />
        </div>
        <div class="form-field">
          <label class="form-label" for={initFolderSelectId}>归属文件夹</label>
          <select
            id={initFolderSelectId}
            class="bm-select"
            data-testid="bookmarks-init-folder-select"
            value={initFolderId}
            disabled={controllerState.initializing || !initAddToBookmarks}
            onchange={(event) => {
              initFolderId = event.currentTarget.value;
            }}
          >
            <option value="">未分组</option>
            {#each sortedFolders as folder (folder.id)}
              <option value={folder.id}>{folder.name}</option>
            {/each}
          </select>
        </div>
      </div>

      <div class="form-checks">
        <label class="check-label" for={initAddBookmarkId}>
          <input
            id={initAddBookmarkId}
            type="checkbox"
            data-testid="bookmarks-init-add-bookmark-checkbox"
            checked={initAddToBookmarks}
            disabled={controllerState.initializing}
            onchange={(event) => {
              initAddToBookmarks = event.currentTarget.checked;
            }}
          />
          <span>初始化成功后登记到书签</span>
        </label>
        <label class="check-label" for={initOpenAfterId}>
          <input
            id={initOpenAfterId}
            type="checkbox"
            data-testid="bookmarks-init-open-after-checkbox"
            checked={initOpenAfter}
            disabled={controllerState.initializing}
            onchange={(event) => {
              initOpenAfter = event.currentTarget.checked;
            }}
          />
          <span>初始化成功后立即打开仓库窗口</span>
        </label>
      </div>

      <div class="form-footer">
        <button
          type="button"
          class="bm-btn"
          onclick={() => {
            addPath = '';
            addName = '';
            addFolderId = '';
            activePanel = 'none';
          }}
        >
          取消
        </button>
        <button
          type="submit"
          class="bm-btn bm-btn-primary"
          data-testid="bookmarks-init-submit"
          disabled={controllerState.initializing || initPath.trim().length === 0}
        >
          {controllerState.initializing ? '初始化中…' : '初始化仓库'}
        </button>
      </div>
    </form>
  {/if}

  {#if activePanel === 'folder'}
    <form
      class="bm-panel-form"
      data-testid="bookmarks-folder-form"
      onsubmit={handleCreateFolderSubmit}
    >
      <div class="form-title">新建书签文件夹</div>
      <div class="form-grid">
        <div class="form-field">
          <label class="form-label" for={newFolderNameInputId}>文件夹名称</label>
          <input
            id={newFolderNameInputId}
            type="text"
            class="bm-input"
            data-testid="bookmarks-folder-name-input"
            placeholder="例如：工作项目 / 开源仓库"
            value={newFolderName}
            disabled={controllerState.mutating}
            oninput={(event) => {
              newFolderName = event.currentTarget.value;
            }}
          />
        </div>
        <div class="form-field">
          <label class="form-label" for={newFolderParentSelectId}>父文件夹（可选）</label>
          <select
            id={newFolderParentSelectId}
            class="bm-select"
            data-testid="bookmarks-folder-parent-select"
            value={newFolderParentId}
            disabled={controllerState.mutating}
            onchange={(event) => {
              newFolderParentId = event.currentTarget.value;
            }}
          >
            <option value="">顶层分组</option>
            {#each sortedFolders as folder (folder.id)}
              <option value={folder.id}>{folder.name}</option>
            {/each}
          </select>
        </div>
      </div>
      <div class="form-footer">
        <button
          type="button"
          class="bm-btn"
          onclick={() => {
            addPath = '';
            addName = '';
            addFolderId = '';
            activePanel = 'none';
          }}
        >
          取消
        </button>
        <button
          type="submit"
          class="bm-btn bm-btn-primary"
          data-testid="bookmarks-folder-submit"
          disabled={controllerState.mutating || newFolderName.trim().length === 0}
        >
          创建文件夹
        </button>
      </div>
    </form>
  {/if}

  <div class="bookmarks-body">
    <!-- 文件夹分组与书签列表 -->
    <section
      class="bookmarks-section"
      data-testid="bookmarks-folders-section"
      aria-label="书签与文件夹分组"
    >
      <div class="section-heading">书签列表</div>

      {#if groupedView.folders.length === 0 && groupedView.ungrouped.length === 0}
        <p class="empty-hint" data-testid="bookmarks-empty-state">
          暂无匹配的仓库书签；可点击上方「添加已有仓库」「Init 新仓库」或「Clone 仓库」开始管理。
        </p>
      {:else}
        {#each groupedView.folders as group (group.folder.id)}
          <div
            class="folder-group"
            style={`--folder-depth: ${group.depth}`}
            data-testid={`bookmark-folder-${group.folder.id}`}
            data-folder-id={group.folder.id}
            data-collapsed={group.collapsed ? 'true' : 'false'}
          >
            {#if editingFolderId === group.folder.id}
              <form
                class="inline-edit-form"
                data-testid={`bookmark-folder-rename-form-${group.folder.id}`}
                onsubmit={handleSaveFolderRename}
              >
                <input
                  type="text"
                  class="bm-input"
                  aria-label="重命名书签文件夹"
                  data-testid={`bookmark-folder-rename-input-${group.folder.id}`}
                  value={editingFolderName}
                  oninput={(event) => {
                    editingFolderName = event.currentTarget.value;
                  }}
                />
                <button
                  type="submit"
                  class="bm-btn bm-btn-primary bm-btn-compact"
                  data-testid={`bookmark-folder-rename-save-${group.folder.id}`}
                  disabled={controllerState.mutating ||
                    editingFolderName.trim().length === 0}
                >
                  保存
                </button>
                <button
                  type="button"
                  class="bm-btn bm-btn-compact"
                  onclick={cancelEditFolder}
                >
                  取消
                </button>
              </form>
            {:else}
              <div class="folder-header">
                <button
                  type="button"
                  class="folder-toggle-btn"
                  aria-expanded={!group.collapsed}
                  data-testid={`bookmark-folder-toggle-${group.folder.id}`}
                  onclick={() =>
                    activeController.toggleFolderCollapsed(group.folder.id)}
                >
                  <svg
                    class={[
                      'chevron-icon',
                      !group.collapsed && 'chevron-icon-expanded',
                    ]}
                    width="12"
                    height="12"
                    viewBox="0 0 16 16"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.6"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    aria-hidden="true"
                  >
                    <path d="M6 4l4 4-4 4" />
                  </svg>
                  <svg
                    class="folder-icon"
                    width="13"
                    height="13"
                    viewBox="0 0 16 16"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.4"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                    aria-hidden="true"
                  >
                    <path d="M2.5 4.5h4l1.2 1.5h5.8v6.5h-11z" />
                  </svg>
                  <span class="folder-name">{group.folder.name}</span>
                  <span class="folder-count">{group.totalBookmarkCount}</span>
                </button>

                <div
                  class="folder-actions"
                  role="group"
                  aria-label={`文件夹 ${group.folder.name} 操作`}
                >
                  <button
                    type="button"
                    class="bm-btn bm-btn-compact"
                    data-testid={`bookmark-folder-rename-${group.folder.id}`}
                    disabled={controllerState.mutating}
                    onclick={() => startEditFolder(group.folder)}
                  >
                    重命名
                  </button>
                  <button
                    type="button"
                    class="bm-btn bm-btn-danger bm-btn-compact"
                    data-testid={`bookmark-folder-remove-${group.folder.id}`}
                    disabled={controllerState.mutating}
                    onclick={() =>
                      void activeController.removeFolder(group.folder.id)}
                  >
                    删除
                  </button>
                </div>
              </div>
            {/if}

            {#if !group.collapsed}
              {#if group.bookmarks.length > 0}
                <ul
                  class="bookmark-list"
                  data-testid={`bookmark-folder-list-${group.folder.id}`}
                >
                  {#each group.bookmarks as entry (entry.id)}
                    {@render bookmarkRow(entry)}
                  {/each}
                </ul>
              {:else}
                <p class="folder-empty-hint">该文件夹内暂无直接书签</p>
              {/if}
            {/if}
          </div>
        {/each}

        {#if groupedView.ungrouped.length > 0}
          <div class="ungrouped-block" data-testid="bookmarks-ungrouped-section">
            {#if groupedView.folders.length > 0}
              <div class="sub-heading">未分组书签</div>
            {/if}
            <ul class="bookmark-list" data-testid="bookmarks-ungrouped-list">
              {#each groupedView.ungrouped as entry (entry.id)}
                {@render bookmarkRow(entry)}
              {/each}
            </ul>
          </div>
        {/if}
      {/if}
    </section>

    <!-- 最近打开仓库列表 -->
    <section
      class="bookmarks-section"
      data-testid="bookmarks-recents-section"
      aria-label="最近打开仓库"
    >
      <div class="section-heading">最近打开仓库</div>

      {#if filteredSnapshot.recents.length === 0}
        <p class="empty-hint" data-testid="bookmarks-recents-empty">
          暂无最近打开记录。
        </p>
      {:else}
        <ul class="recent-list" data-testid="bookmarks-recents-list">
          {#each filteredSnapshot.recents as recent, index (`${recent.canonicalGitDirPath}:${index}`)}
            {@const openStatus = getRecentOpenStatus(recent)}
            {@const alreadyBookmarked = isRecentBookmarked(recent)}
            <li
              class="recent-item"
              data-testid={`recent-repo-item-${index}`}
              data-open={openStatus.isOpen ? 'true' : 'false'}
            >
              <button
                type="button"
                class={[
                  'recent-open-btn',
                  openStatus.isOpen && 'bookmark-open-btn-active',
                ]}
                data-testid={`recent-repo-open-${index}`}
                disabled={controllerState.openingPath === recent.worktreePath}
                onclick={() =>
                  void activeController.openRepo(
                    recent.worktreePath,
                    preferredWindowLabel,
                  )}
              >
                <span class="bookmark-icon" aria-hidden="true">
                  <svg
                    width="14"
                    height="14"
                    viewBox="0 0 16 16"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.5"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  >
                    <circle cx="8" cy="8" r="5.5" />
                    <path d="M8 5v3.2l2.2 1.3" />
                  </svg>
                </span>
                <span class="bookmark-main">
                  <span class="bookmark-title-line">
                    <span class="bookmark-name">{recent.displayName}</span>
                    {#if openStatus.isOpen}
                      <span
                        class="bm-badge bm-badge-open"
                        data-testid={`recent-open-badge-${index}`}
                      >
                        已打开 · 聚焦窗口
                      </span>
                    {/if}
                  </span>
                  <span class="bookmark-meta-line">
                    <span class="bookmark-path" title={recent.worktreePath}>
                      {recent.worktreePath}
                    </span>
                    <span class="fetch-time">
                      {formatLastOpenedTime(recent.lastOpenedAtMs)}
                    </span>
                  </span>
                </span>
              </button>

              {#if !alreadyBookmarked}
                <button
                  type="button"
                  class="bm-btn bm-btn-compact"
                  data-testid={`recent-add-bookmark-${index}`}
                  disabled={controllerState.mutating}
                  onclick={() =>
                    void activeController.addBookmark({
                      name: recent.displayName,
                      worktreePath: recent.worktreePath,
                      folderId: null,
                    })}
                >
                  加入书签
                </button>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </section>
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

  .bookmarks-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding-bottom: var(--space-2);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .header-heading {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
  }

  .bookmarks-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .bookmarks-counts {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .header-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .bookmarks-search-bar {
    display: flex;
    align-items: center;
  }

  .sr-only {
    position: absolute;
    width: var(--space-hairline);
    height: var(--space-hairline);
    padding: 0;
    margin: 0;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
    border: 0;
  }

  .bm-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
  }

  .bm-banner-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .bm-banner-notice {
    background: var(--bg-selected);
    color: var(--text-primary);
  }

  .bm-panel-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-3);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
  }

  .form-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .form-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(14rem, 1fr));
    gap: var(--space-2);
  }

  .form-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .form-label {
    font-size: var(--font-size-xs);
    font-weight: 500;
    color: var(--text-secondary);
  }

  .form-checks {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-3);
  }

  .check-label {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    cursor: pointer;
  }

  .form-footer {
    display: flex;
    justify-content: flex-end;
    gap: var(--space-2);
  }

  .bm-input,
  .bm-select {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
  }

  .bm-input-mono {
    font-family: var(--font-mono);
  }

  .bm-input:focus,
  .bm-select:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .bm-btn {
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .bm-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .bm-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .bm-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .bm-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .bm-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }

  .bm-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .bm-btn-danger {
    color: var(--status-error-text);
    border-color: var(--border-subtle);
  }

  .bm-btn-danger:hover:not(:disabled) {
    background: var(--status-error-bg);
    border-color: var(--status-error-text);
  }

  .bm-btn-compact {
    padding: var(--space-half) var(--space-2);
  }

  .bookmarks-body {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    min-height: 0;
  }

  .bookmarks-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .section-heading {
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
    text-transform: uppercase;
    color: var(--text-muted);
  }

  .sub-heading {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
    margin-bottom: var(--space-1);
  }

  .folder-group {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding-inline-start: calc(var(--folder-depth, 0) * var(--space-3));
  }

  .folder-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .folder-toggle-btn {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    flex: 1;
    min-width: 0;
    padding: 0;
    border: none;
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 600;
    text-align: left;
    cursor: pointer;
  }

  .folder-toggle-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
    border-radius: var(--radius-sm);
  }

  .chevron-icon {
    flex-shrink: 0;
    color: var(--text-muted);
    transition: transform 0.12s ease;
  }

  .chevron-icon-expanded {
    transform: rotate(90deg);
  }

  .folder-icon {
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .folder-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .folder-count {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .folder-actions {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .bookmark-list,
  .recent-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .bookmark-item,
  .recent-item {
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
  }

  .recent-item {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding-inline-end: var(--space-2);
  }

  .bookmark-row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding-inline-end: var(--space-2);
  }

  .bookmark-open-btn,
  .recent-open-btn {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    flex: 1;
    min-width: 0;
    padding: var(--space-2);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    text-align: left;
    cursor: pointer;
  }

  .bookmark-open-btn:hover:not(:disabled),
  .recent-open-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .bookmark-open-btn:focus-visible,
  .recent-open-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .bookmark-open-btn-active {
    background: var(--bg-selected);
  }

  .bookmark-icon {
    flex-shrink: 0;
    margin-top: var(--space-half);
    color: var(--text-secondary);
  }

  .bookmark-main {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    flex: 1;
    min-width: 0;
  }

  .bookmark-title-line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .bookmark-name {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .bookmark-meta-line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .bookmark-path {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .bookmark-summary-strip {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
    font-size: var(--font-size-xs);
  }

  .bm-badge {
    display: inline-flex;
    align-items: center;
    padding: var(--space-hairline) var(--space-1);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 500;
    white-space: nowrap;
  }

  .bm-badge-open {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .bm-badge-branch {
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    color: var(--text-secondary);
    font-family: var(--font-mono);
  }

  .bm-badge-dirty {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .bm-badge-warning {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .bm-badge-diverged {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .delta-ahead {
    font-family: var(--font-mono);
    color: var(--diff-add-text);
    font-weight: 600;
  }

  .delta-behind {
    font-family: var(--font-mono);
    color: var(--diff-del-text);
    font-weight: 600;
  }

  .fetch-time {
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }

  .bookmark-actions {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .inline-edit-form {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-2);
  }

  .inline-edit-form .bm-input,
  .inline-edit-form .bm-select {
    flex: 1;
    min-width: 8rem;
  }

  .empty-hint,
  .folder-empty-hint {
    margin: 0;
    padding: var(--space-2);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
