<script module lang="ts">
  // 导出侧边栏五分区树构建、受控选择解析与键盘导航纯函数，供父级组件与单元测试直接复用
  export {
    SIDEBAR_SECTION_ORDER,
    SIDEBAR_SECTION_TITLES,
    buildBranchTree,
    flattenVisibleSidebarNodes,
    focusSidebarTreeNode,
    getNextFocusableNodeId,
    normalizeRemoteBranchRef,
    resolveEffectiveSelectedId,
    resolveSidebarKeyAction,
    toSidebarSelectionItem,
    type SidebarBranchFolderNode,
    type SidebarBranchInput,
    type SidebarBranchLeafNode,
    type SidebarBranchTreeNode,
    type SidebarItemKind,
    type SidebarKeyActionResult,
    type SidebarRemoteInput,
    type SidebarSectionId,
    type SidebarSelectionItem,
    type SidebarSubmoduleInput,
    type SidebarTagInput,
    type SidebarTreeDomRoot,
    type SidebarTreeInput,
    type SidebarVisibleNode,
  } from '$stores/focus.svelte';
</script>

<script lang="ts">
  // Tower 风格原生三栏侧边栏：严格按 WORKSPACE / BRANCHES / REMOTES / TAGS / SUBMODULES 组织并接入三栏真实 DOM 焦点链
  import {
    detectKeyboardPlatform,
    flattenVisibleSidebarNodes,
    focusSidebarTreeNode,
    focusStore,
    resolveEffectiveSelectedId,
    toSidebarSelectionItem,
    type FocusablePaneTarget,
    type SidebarVisibleNode,
  } from '$stores/focus.svelte';
  import SidebarDetachedHead from './SidebarDetachedHead.svelte';
  import SidebarNodeRow from './SidebarNodeRow.svelte';
  import SidebarSectionHeader from './SidebarSectionHeader.svelte';
  import SidebarEmbeddedRefTree from './SidebarEmbeddedRefTree.svelte';
  import type { BranchSelectionEvent } from './branches-types';
  import {
    buildDetachedHeadMenuEntry,
    resolveSidebarDetachedHeadInfo,
  } from './detached-head-model';
  import type { SidebarProps } from './sidebar-types';
  import {
    applySidebarKeyAction,
    buildFallbackLocalBranchEntries,
    buildFallbackRemoteBranchEntries,
    buildFallbackTagEntries,
    buildOuterNavigableNodes,
    buildSidebarSectionEntries,
    filterFocusableSidebarNodes,
    getSidebarEmptySectionText,
    mergeCollapsedToggleMap,
    resolveEffectiveSidebarFocusedId,
    shouldUseRefTreeView,
  } from './sidebar-model';

  let {
    workingCopyChangeCount = 0,
    branches = [],
    remotes = [],
    tags = [],
    submodules = [],
    refTree = undefined,
    headKind = undefined,
    headOid = undefined,
    headBranch = undefined,
    canCreateBranchAtHead = undefined,
    selectedRef = undefined,
    branchesDirty = undefined,
    branchesLastFetchTimestampMs = undefined,
    isBusy = false,
    branchesDisabled = false,
    showBranchesStatusMeta = true,
    selectedId = undefined,
    defaultSelectedId = 'workspace:working_copy',
    initialCollapsedIds = [],
    deliveredWaves = undefined,
    focus = focusStore,
    platform = detectKeyboardPlatform(),
    showBookmarksEntry = false,
    bookmarksSelected = false,
    onSelect,
    onSelectBookmarks,
    onToggleCollapse,
    onBrowseRef = undefined,
    onCheckoutRef = undefined,
    onBranchContextAction = undefined,
    onCreateTrackingBranch = undefined,
    onNewBranchFrom = undefined,
    onRenameBranch = undefined,
    onDeleteBranch = undefined,
    onMergeIntoCurrent = undefined,
    onRebaseCurrentOnto = undefined,
    onCreateBranchAtHead = undefined,
    remoteEntries = null,
    remotesLoading = false,
    remotesError = null,
    tagEntries = null,
    tagsLoading = false,
    tagsError = null,
    verifyTagSignatures = false,
    onAddRemote = undefined,
    onEditRemote = undefined,
    onRenameRemote = undefined,
    onDeleteRemote = undefined,
    onPruneRemote = undefined,
    onRefreshRemotes = undefined,
    onCreateTag = undefined,
    onCheckoutTag = undefined,
    onDeleteTagLocal = undefined,
    onPushTagSingle = undefined,
    onPushTagsAll = undefined,
    onDeleteTagRemote = undefined,
    onToggleVerifyTagSignatures = undefined,
    onRefreshTags = undefined,
  }: SidebarProps = $props();

  // 仅在非受控模式下保存用户本地点击选择，绝不覆盖外部受控 selectedId
  let internalSelectedId = $state<string | null | undefined>(undefined);
  let userFocusedId = $state<string | null>(null);
  let toggledCollapseMap = $state<Record<string, boolean>>({});
  let treeElement = $state<HTMLDivElement | null>(null);

  const isControlled = $derived<boolean>(selectedId !== undefined);
  const uncontrolledSelectedId = $derived<string | null>(
    internalSelectedId !== undefined ? internalSelectedId : defaultSelectedId,
  );

  const collapsedSet = $derived<ReadonlySet<string>>(
    mergeCollapsedToggleMap(initialCollapsedIds, toggledCollapseMap),
  );

  const detachedHeadInfo = $derived(
    resolveSidebarDetachedHeadInfo({
      headKind,
      headOid,
      snapshot: refTree ?? null,
      canCreateBranchAtHead,
      isBusy,
      disabled: branchesDisabled,
    }),
  );

  const sanitizedBranchesForTree = $derived(
    detachedHeadInfo !== null
      ? branches.map((branch) => ({ ...branch, isHead: false }))
      : branches,
  );

  const effectiveWorkingCopyDirty = $derived<boolean>(
    branchesDirty !== undefined
      ? branchesDirty
      : (refTree?.dirty ?? false) || workingCopyChangeCount > 0,
  );

  const visibleNodes = $derived<SidebarVisibleNode[]>(
    flattenVisibleSidebarNodes({
      workingCopyChangeCount,
      branches: sanitizedBranchesForTree,
      remotes,
      tags,
      submodules,
      collapsedIds: collapsedSet,
      deliveredWaves,
    }),
  );

  const activeSelectedId = $derived<string | null>(
    resolveEffectiveSelectedId({
      controlledSelectedId: selectedId,
      uncontrolledSelectedId,
      visibleNodes,
    }),
  );

  const isDetachedHeadSelected = $derived<boolean>(
    detachedHeadInfo !== null &&
      (selectedRef === 'HEAD' ||
        ((selectedRef === null || selectedRef === undefined) &&
          activeSelectedId === 'workspace:history')),
  );

  const sectionEntries = $derived(
    buildSidebarSectionEntries(visibleNodes, {
      refTree: refTree ?? null,
      remoteEntries,
      tagEntries,
      isDetachedHead: detachedHeadInfo !== null,
      hasLocalHead:
        detachedHeadInfo === null &&
        (refTree !== null && refTree !== undefined
          ? refTree.localBranches.some((entry) => entry.isHead)
          : headKind !== 'Unborn' &&
            sanitizedBranchesForTree.some((branch) => branch.isHead === true)),
    }),
  );

  const useRefTreeView = $derived<boolean>(
    shouldUseRefTreeView({
      refTree,
      hasCallback:
        onBrowseRef !== undefined ||
        onCheckoutRef !== undefined ||
        onBranchContextAction !== undefined ||
        onCreateTrackingBranch !== undefined ||
        onNewBranchFrom !== undefined ||
        onRenameBranch !== undefined ||
        onDeleteBranch !== undefined ||
        onMergeIntoCurrent !== undefined ||
        onRebaseCurrentOnto !== undefined ||
        remoteEntries !== null ||
        tagEntries !== null ||
        onAddRemote !== undefined ||
        onCreateTag !== undefined,
    }),
  );

  // 当父级启用 11C 引用树视图但权威 refTree 尚未返回时，从轻量 branches/remotes/tags 构造降级 RefEntry 列表
  const fallbackLocalBranchEntries = $derived(
    buildFallbackLocalBranchEntries(refTree, branches, detachedHeadInfo !== null),
  );
  const fallbackRemoteBranchEntries = $derived(
    buildFallbackRemoteBranchEntries(refTree, remotes),
  );
  const fallbackTagEntries = $derived(
    buildFallbackTagEntries(refTree, tags),
  );

  const outerNavigableNodes = $derived<SidebarVisibleNode[]>(
    buildOuterNavigableNodes(visibleNodes, useRefTreeView),
  );

  const focusableNodes = $derived<SidebarVisibleNode[]>(
    filterFocusableSidebarNodes(outerNavigableNodes),
  );

  const effectiveFocusedId = $derived<string | null>(
    resolveEffectiveSidebarFocusedId({
      userFocusedId,
      activeSelectedId,
      focusableNodes,
    }),
  );

  // 外部受控 selectedId 变更时重置游标聚焦，确保高亮与 roving tabindex 同步跟随外部状态
  let lastExternalSelectedId: string | null | undefined = undefined;
  $effect(() => {
    const nextExternal = selectedId;
    if (nextExternal !== lastExternalSelectedId) {
      lastExternalSelectedId = nextExternal;
      if (nextExternal !== undefined) {
        userFocusedId = null;
      }
    }
  });

  // 将真实侧边栏树焦点目标注册到 focusStore，三栏切换时直接把 DOM 焦点落到当前唯一活跃树节点
  $effect(() => {
    const targetFocusStore = focus;
    const currentTree = treeElement;
    if (!currentTree) {
      return;
    }
    const paneTarget: FocusablePaneTarget = {
      focus: () => {
        focusActiveTreeItem();
      },
    };
    return targetFocusStore.registerPaneTarget('sidebar', paneTarget);
  });

  function handleSidebarFocusIn(): void {
    focus.setScope('sidebar', { isTextInputFocused: false });
  }

  function focusActiveTreeItem(): void {
    const targetId = effectiveFocusedId;
    if (targetId !== null && focusSidebarTreeNode(treeElement, targetId)) {
      userFocusedId = targetId;
      return;
    }
    treeElement?.focus();
  }

  function handleTreeContainerFocus(event: FocusEvent): void {
    if (event.target === event.currentTarget) {
      focusActiveTreeItem();
    }
  }

  function focusNodeElement(nodeId: string): void {
    userFocusedId = nodeId;
    focusSidebarTreeNode(treeElement, nodeId);
  }

  function setCollapsed(nodeId: string, collapsed: boolean): void {
    toggledCollapseMap = {
      ...toggledCollapseMap,
      [nodeId]: collapsed,
    };
    onToggleCollapse?.(nodeId, collapsed);
  }

  function toggleCollapse(nodeId: string): void {
    const currentlyCollapsed = collapsedSet.has(nodeId);
    setCollapsed(nodeId, !currentlyCollapsed);
  }

  function selectNode(node: SidebarVisibleNode): void {
    if (node.disabled || !node.selectable) {
      return;
    }
    focus.setScope('sidebar', { isTextInputFocused: false });
    userFocusedId = node.id;
    if (!isControlled) {
      internalSelectedId = node.id;
    }

    const item = toSidebarSelectionItem(node);
    focus.setSelectedSidebarItem(item);
    onSelect?.(item);
  }

  function handleSectionClick(node: SidebarVisibleNode): void {
    if (node.disabled) {
      return;
    }
    focus.setScope('sidebar', { isTextInputFocused: false });
    userFocusedId = node.id;
    toggleCollapse(node.id);
  }

  function handleItemClick(node: SidebarVisibleNode): void {
    if (node.disabled) {
      return;
    }
    if (node.selectable) {
      selectNode(node);
    } else {
      focus.setScope('sidebar', { isTextInputFocused: false });
      userFocusedId = node.id;
    }
    if (node.expandable) {
      toggleCollapse(node.id);
    }
  }

  function handleEmbeddedBrowseRef(event: BranchSelectionEvent): void {
    focus.setScope('sidebar', { isTextInputFocused: false });
    onBrowseRef?.(event);
  }

  function handleFallbackDetachedHeadBrowse(source: 'click' | 'keyboard'): void {
    if (detachedHeadInfo === null) {
      return;
    }
    focus.setScope('sidebar', { isTextInputFocused: false });
    if (onBrowseRef !== undefined) {
      onBrowseRef({
        entry: buildDetachedHeadMenuEntry(detachedHeadInfo),
        refName: 'HEAD',
        shortName: detachedHeadInfo.label,
        intent: 'BrowseHistory',
        source,
      });
      return;
    }
    const historyNode = visibleNodes.find(
      (node) => node.id === 'workspace:history',
    );
    if (historyNode && !historyNode.disabled) {
      selectNode(historyNode);
    }
  }

  function handleEmbeddedCheckoutRef(event: BranchSelectionEvent): void {
    focus.setScope('sidebar', { isTextInputFocused: false });
    if (isBusy || branchesDisabled) {
      return;
    }
    onCheckoutRef?.(event);
  }

  function handleTreeKeyDown(event: KeyboardEvent): void {
    applySidebarKeyAction({
      event,
      outerNavigableNodes,
      effectiveFocusedId,
      platform,
      onFocusNode: focusNodeElement,
      onExpand: (nodeId) => {
        userFocusedId = nodeId;
        setCollapsed(nodeId, false);
      },
      onCollapse: (nodeId) => {
        userFocusedId = nodeId;
        setCollapsed(nodeId, true);
      },
      onToggle: (nodeId) => {
        userFocusedId = nodeId;
        toggleCollapse(nodeId);
      },
      onSelect: selectNode,
    });
  }
</script>

<aside
  class="turret-sidebar"
  data-testid="tower-sidebar"
  data-focus-scope="sidebar"
  aria-label="仓库导航侧边栏"
  onfocusin={handleSidebarFocusIn}
>
  {#if showBookmarksEntry}
    <div class="sidebar-bookmarks-bar" data-testid="sidebar-bookmarks-bar">
      <button
        type="button"
        class={[
          'sidebar-bookmarks-btn',
          bookmarksSelected && 'sidebar-bookmarks-btn-selected',
        ]}
        data-testid="sidebar-item-bookmarks"
        aria-current={bookmarksSelected ? 'page' : undefined}
        onclick={() => {
          focus.setScope('sidebar', { isTextInputFocused: false });
          onSelectBookmarks?.();
        }}
      >
        <svg
          class="node-icon"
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
          <path d="M4 2.5h8v11l-4-2.8-4 2.8z" />
        </svg>
        <span class="row-label">Bookmarks</span>
      </button>
    </div>
  {/if}

  <div
    {@attach (node) => { treeElement = node; return () => { treeElement = null; }; }}
    class="sidebar-tree"
    role="tree"
    tabindex={-1}
    aria-label="仓库分区导航树"
    onfocus={handleTreeContainerFocus}
    onkeydown={handleTreeKeyDown}
  >
    {#each sectionEntries as entry (entry.sectionId)}
      <section
        class="sidebar-section"
        data-testid={`sidebar-section-${entry.sectionId}`}
        data-section={entry.sectionId}
      >
        {#if entry.header}
          <SidebarSectionHeader
            {entry}
            {effectiveFocusedId}
            onHeaderClick={handleSectionClick}
            onHeaderFocus={(header) => {
              if (!header.disabled) {
                userFocusedId = header.id;
              }
            }}
          />

          {#if entry.header.expanded}
            <div
              class="sidebar-group"
              role="group"
              aria-label={entry.title}
              data-testid={`sidebar-group-${entry.sectionId}`}
            >
              {#if useRefTreeView && (entry.sectionId === 'branches' || entry.sectionId === 'remotes' || entry.sectionId === 'tags')}
                <SidebarEmbeddedRefTree
                  sectionId={entry.sectionId}
                  {refTree}
                  {headKind}
                  {headOid}
                  {headBranch}
                  {canCreateBranchAtHead}
                  {isDetachedHeadSelected}
                  {fallbackLocalBranchEntries}
                  {fallbackRemoteBranchEntries}
                  {fallbackTagEntries}
                  {branchesDirty}
                  {branchesLastFetchTimestampMs}
                  {selectedRef}
                  {showBranchesStatusMeta}
                  {isBusy}
                  {branchesDisabled}
                  {onToggleCollapse}
                  onBrowseRef={handleEmbeddedBrowseRef}
                  onCheckoutRef={handleEmbeddedCheckoutRef}
                  {onBranchContextAction}
                  {onCreateTrackingBranch}
                  {onNewBranchFrom}
                  {onRenameBranch}
                  {onDeleteBranch}
                  {onMergeIntoCurrent}
                  {onRebaseCurrentOnto}
                  {onCreateBranchAtHead}
                  {remoteEntries}
                  {remotesLoading}
                  {remotesError}
                  {tagEntries}
                  {tagsLoading}
                  {tagsError}
                  {verifyTagSignatures}
                  {onAddRemote}
                  {onEditRemote}
                  {onRenameRemote}
                  {onDeleteRemote}
                  {onPruneRemote}
                  {onRefreshRemotes}
                  {onCreateTag}
                  {onCheckoutTag}
                  {onDeleteTagLocal}
                  {onPushTagSingle}
                  {onPushTagsAll}
                  {onDeleteTagRemote}
                  {onToggleVerifyTagSignatures}
                  {onRefreshTags}
                />
              {:else}
                {#if entry.sectionId === 'branches' && detachedHeadInfo !== null}
                  <SidebarDetachedHead
                    info={detachedHeadInfo}
                    dirty={effectiveWorkingCopyDirty}
                    isSelected={isDetachedHeadSelected}
                    testId="sidebar-detached-head"
                    onBrowse={handleFallbackDetachedHeadBrowse}
                    {onCreateBranchAtHead}
                  />
                {/if}
                {#if entry.items.length > 0}
                  {#each entry.items as node (node.id)}
                    <SidebarNodeRow
                      {node}
                      {activeSelectedId}
                      {effectiveFocusedId}
                      {workingCopyChangeCount}
                      workingCopyDirty={effectiveWorkingCopyDirty}
                      onActivate={handleItemClick}
                      onFocus={(focusedNode) => {
                        if (!focusedNode.disabled) {
                          userFocusedId = focusedNode.id;
                        }
                      }}
                    />
                  {/each}
                {:else if !(entry.sectionId === 'branches' && detachedHeadInfo !== null)}
                  <p
                    class="sidebar-empty"
                    data-testid={`sidebar-empty-${entry.sectionId}`}
                  >
                    {getSidebarEmptySectionText(entry.sectionId)}
                  </p>
                {/if}
              {/if}
            </div>
          {/if}
        {/if}
      </section>
    {/each}
  </div>
</aside>

<style>
  .turret-sidebar {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-width: var(--sidebar-min-width);
    background: var(--bg-sidebar);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    overflow-x: hidden;
    overflow-y: auto;
    box-sizing: border-box;
    user-select: none;
    -webkit-user-select: none;
  }

  .sidebar-bookmarks-bar {
    padding: var(--space-2) var(--space-2) var(--space-1);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .sidebar-bookmarks-btn {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    width: 100%;
    padding: var(--space-1) var(--space-2);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 500;
    text-align: left;
    cursor: pointer;
  }

  .sidebar-bookmarks-btn:hover {
    background: var(--bg-surface-hover);
  }

  .sidebar-bookmarks-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .sidebar-bookmarks-btn-selected {
    background: var(--bg-selected);
    color: var(--accent-primary);
    font-weight: 600;
  }

  .sidebar-bookmarks-btn-selected:hover {
    background: var(--bg-selected);
  }

  .sidebar-tree {
    display: flex;
    flex-direction: column;
    gap: var(--sidebar-section-gap);
    padding: var(--space-2) var(--sidebar-tree-pad-x);
    min-width: 0;
    box-sizing: border-box;
    outline: none;
  }

  .sidebar-section {
    display: flex;
    flex-direction: column;
    gap: var(--sidebar-row-gap);
    min-width: 0;
  }

  .sidebar-group {
    display: flex;
    flex-direction: column;
    gap: var(--sidebar-row-gap);
    min-width: 0;
  }

  .node-icon {
    flex-shrink: 0;
  }

  .row-label {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .sidebar-empty {
    margin: 0;
    padding: var(--space-half) var(--space-2);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }
</style>
