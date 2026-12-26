<script module lang="ts">
  // 侧边栏分支区块纯逻辑、右键菜单规则与类型统一由同目录 TS 模块提供，组件仅保留展示与交互接线
  export type {
    RefSyncDeltaView,
    RefTreeContextMenuPayload,
    RefTreeFolderNode,
    RefTreeLeafNode,
    RefTreeMode,
    RefTreeNode,
    RefTreeRemoteGroupNode,
    RefTreeSelectPayload,
    RefTreeVisibleNode,
    BranchContextMenuActionId,
    BranchContextMenuItem,
    BranchContextMenuState,
    BranchSelectionEvent,
    BranchContextActionEvent,
    BuildBranchContextMenuOptions,
    BranchesProps,
  } from './branches-types';
  export {
    BRANCH_CONTEXT_MENU_ACTION_ORDER,
    BRANCH_CONTEXT_MENU_LABELS,
    REMOTE_BRANCH_CONTEXT_MENU_ACTION_ORDER,
  } from './branches-types';
  export {
    REMOTE_BRANCH_CHECKOUT_DETACHED_LABEL,
    isBranchCheckoutAllowed,
    isRemoteSymbolicHeadEntry,
    suggestLocalBranchNameFromRemote,
    buildBranchContextMenuItems,
    formatBranchesLastFetchTime,
    resolveBranchesEntries,
    resolveBranchesTreeAriaLabel,
  } from './branches-model';
</script>

<script lang="ts">
  // 侧边栏 BRANCHES 区块组件：基于 RefTree.svelte 展示分支层级树、状态摘要，并通过 props 回调派发 BrowseHistory / Checkout 与 6 项右键菜单动作
  import { untrack } from 'svelte';
  import type { HeadKind } from '$lib/ipc';
  import type { RefEntry } from '$lib/ipc_m11';
  import RefTree from './RefTree.svelte';
  import BranchContextMenu from './BranchContextMenu.svelte';
  import SidebarDetachedHead from './SidebarDetachedHead.svelte';
  import {
    buildDetachedHeadContextMenuItems,
    buildDetachedHeadMenuEntry,
    resolveSidebarDetachedHeadInfo,
  } from './detached-head-model';
  import type {
    BranchContextMenuItem,
    BranchContextMenuState,
    BranchesProps,
  } from './branches-types';
  import type {
    RefTreeContextMenuPayload,
    RefTreeSelectPayload,
  } from './ref-tree-types';
  import {
    buildBranchContextMenuItems,
    formatBranchesLastFetchTime,
    isBranchCheckoutAllowed,
    resolveBranchesEmptyText,
    resolveBranchesEntries,
    resolveBranchesSectionTitle,
    resolveBranchesTreeAriaLabel,
  } from './branches-model';
  import {
    buildBranchBrowseEvent,
    buildBranchCheckoutEvent,
    buildBranchContextActionEvent,
    buildBranchContextCheckoutEvent,
    claimActiveBranchContextMenu,
    computeBranchContextMenuPositionStyle,
    handleBranchMenuKeyDown,
    isEventInsideMenu,
    releaseActiveBranchContextMenu,
    restoreFocusToTriggerNode,
  } from './branches-menu';

  let {
    snapshot = null,
    branches = undefined,
    mode = 'local',
    headKind = undefined,
    headOid = undefined,
    headBranch = undefined,
    canCreateBranchAtHead = undefined,
    isDetachedHeadSelected = undefined,
    dirty = undefined,
    lastFetchTimestampMs = undefined,
    nowMs = undefined,
    selectedRef = undefined,
    defaultSelectedRef = null,
    initialCollapsedIds = [],
    collapseTagPaths = true,
    expanded = undefined,
    defaultExpanded = true,
    showSectionHeader = true,
    title = undefined,
    showStatusMeta = true,
    isBusy = false,
    disabled = false,
    emptyText = undefined,
    ariaLabel = undefined,
    treeTestIdPrefix = 'branches-tree',
    onToggleSection = undefined,
    onToggleCollapse = undefined,
    onSelectRef = undefined,
    onBrowseRef = undefined,
    onCheckoutRef = undefined,
    onContextAction = undefined,
    onCreateTrackingBranch = undefined,
    onNewBranchFrom = undefined,
    onRenameBranch = undefined,
    onDeleteBranch = undefined,
    onMergeIntoCurrent = undefined,
    onRebaseCurrentOnto = undefined,
    onCreateBranchAtHead = undefined,
  }: BranchesProps = $props();

  const menuInstanceId = Symbol('branches-context-menu');

  let internalExpanded = $state<boolean>(untrack(() => defaultExpanded));
  let contextMenu = $state<BranchContextMenuState | null>(null);
  let contextMenuSessionSeq = $state<number>(0);
  let lastFocusedMenuSessionSeq = 0;
  let sectionElement = $state<HTMLElement | null>(null);
  let menuElement = $state<HTMLDivElement | null>(null);

  const isSectionExpanded = $derived<boolean>(
    expanded !== undefined ? expanded : internalExpanded,
  );

  const isContextMenuOpen = $derived<boolean>(contextMenu !== null);

  const effectiveTitle = $derived<string>(
    resolveBranchesSectionTitle(mode, title),
  );

  const effectiveEmptyText = $derived<string>(
    resolveBranchesEmptyText(mode, emptyText),
  );

  const effectiveTreeAriaLabel = $derived<string>(
    resolveBranchesTreeAriaLabel(mode, ariaLabel),
  );

  const effectiveEntries = $derived<readonly RefEntry[]>(
    resolveBranchesEntries(snapshot, branches, mode),
  );

  const effectiveDirty = $derived<boolean>(
    dirty !== undefined ? dirty : (snapshot?.dirty ?? false),
  );

  const effectiveLastFetchMs = $derived<number | null>(
    lastFetchTimestampMs !== undefined
      ? lastFetchTimestampMs
      : (snapshot?.lastFetchTimestampMs ?? null),
  );

  const shouldRenderStatusMeta = $derived<boolean>(
    showStatusMeta &&
      (snapshot !== null ||
        dirty !== undefined ||
        lastFetchTimestampMs !== undefined),
  );

  const lastFetchText = $derived<string>(
    formatBranchesLastFetchTime(effectiveLastFetchMs, nowMs),
  );

  const lastFetchTitle = $derived.by<string>(() => {
    if (
      effectiveLastFetchMs === null ||
      !Number.isFinite(effectiveLastFetchMs) ||
      effectiveLastFetchMs <= 0
    ) {
      return '尚未执行远程 Fetch';
    }
    return `上次 Fetch 时间：${new Date(effectiveLastFetchMs).toISOString()}`;
  });

  const detachedHeadInfo = $derived(
    resolveSidebarDetachedHeadInfo({
      headKind,
      headOid,
      snapshot,
      canCreateBranchAtHead,
      isBusy,
      disabled,
    }),
  );

  const effectiveHeadKind = $derived<HeadKind | null>(
    headKind !== undefined
      ? headKind
      : detachedHeadInfo !== null
        ? 'Detached'
        : snapshot !== null &&
            snapshot.headRef !== null &&
            snapshot.headOid === null
          ? 'Unborn'
          : snapshot !== null && snapshot.headRef !== null
            ? 'Normal'
            : null,
  );

  const effectiveHeadBranch = $derived.by<string | null>(() => {
    if (detachedHeadInfo !== null) {
      return null;
    }
    if (headBranch !== undefined) {
      return headBranch;
    }
    const localHead = snapshot?.localBranches.find((entry) => entry.isHead);
    if (localHead) {
      return localHead.shortName;
    }
    const rawHeadRef = snapshot?.headRef?.trim() ?? '';
    if (rawHeadRef.startsWith('refs/heads/')) {
      return rawHeadRef.slice('refs/heads/'.length);
    }
    return null;
  });

  const effectiveHeadOid = $derived<string | null>(
    headOid !== undefined ? headOid : (snapshot?.headOid ?? null),
  );

  const contextMenuItems = $derived<BranchContextMenuItem[]>(
    contextMenu === null
      ? []
      : contextMenu.isDetachedHead === true && detachedHeadInfo !== null
        ? buildDetachedHeadContextMenuItems(detachedHeadInfo, {
            hasCreateBranchHandler: onCreateBranchAtHead !== undefined,
            isBusy,
            disabled,
          })
        : buildBranchContextMenuItems(contextMenu.entry, {
            isBusy,
            disabled,
            currentHeadBranch: effectiveHeadBranch,
            currentHeadKind: effectiveHeadKind,
            currentHeadOid: effectiveHeadOid,
          }),
  );

  const contextMenuPositionStyle = $derived<string | undefined>(
    computeBranchContextMenuPositionStyle(contextMenu, {
      items: contextMenuItems,
    }),
  );

  const isDetachedHeadBrowsing = $derived<boolean>(
    detachedHeadInfo !== null &&
      (isDetachedHeadSelected === true || selectedRef === 'HEAD'),
  );

  function closeContextMenu(restoreFocus = false): void {
    const previousTriggerId = contextMenu?.triggerNodeId ?? null;
    releaseActiveBranchContextMenu(menuInstanceId);
    if (contextMenu === null) {
      return;
    }
    contextMenu = null;
    if (restoreFocus && previousTriggerId !== null) {
      restoreFocusToTriggerNode(sectionElement, previousTriggerId);
    }
  }

  // 当仓库切换时自动关闭旧仓上下文菜单，杜绝跨仓误操作
  let lastRepoId: string | null | undefined = undefined;
  $effect(() => {
    const nextRepoId = snapshot?.repoId ?? null;
    if (lastRepoId !== undefined && nextRepoId !== lastRepoId) {
      releaseActiveBranchContextMenu(menuInstanceId);
      contextMenu = null;
    }
    lastRepoId = nextRepoId;
  });

  // 当区块收起或目标分支从列表消失时自动关闭陈旧上下文菜单，并在分支元信息刷新时同步最新条目
  $effect(() => {
    const entriesNow = effectiveEntries;
    const expandedNow = isSectionExpanded;
    const currentMenu = untrack(() => contextMenu);
    if (currentMenu === null) {
      return;
    }
    if (!expandedNow) {
      releaseActiveBranchContextMenu(menuInstanceId);
      contextMenu = null;
      return;
    }
    if (currentMenu.isDetachedHead === true) {
      if (detachedHeadInfo === null) {
        releaseActiveBranchContextMenu(menuInstanceId);
        contextMenu = null;
      }
      return;
    }
    const matched = entriesNow.find(
      (entry) => entry.fullName === currentMenu.entry.fullName,
    );
    if (!matched) {
      releaseActiveBranchContextMenu(menuInstanceId);
      contextMenu = null;
    } else if (matched !== currentMenu.entry) {
      contextMenu = {
        ...currentMenu,
        entry: matched,
      };
    }
  });

  // 每次新建菜单打开会话时将焦点移至首个可用菜单项（全部禁用时聚焦菜单容器），支持开箱即用键盘导航
  $effect(() => {
    const currentMenuEl = menuElement;
    const currentSession = contextMenuSessionSeq;
    if (
      !isContextMenuOpen ||
      !currentMenuEl ||
      currentSession === lastFocusedMenuSessionSeq
    ) {
      return;
    }
    lastFocusedMenuSessionSeq = currentSession;
    const items = untrack(() => contextMenuItems);
    const firstEnabled = items.find((item) => !item.disabled);
    const targetEl: unknown = firstEnabled
      ? currentMenuEl.querySelector(`[data-action="${firstEnabled.id}"]`)
      : currentMenuEl;
    const focusTarget = targetEl ?? currentMenuEl;
    if (
      focusTarget !== null &&
      typeof focusTarget === 'object' &&
      typeof Reflect.get(focusTarget, 'focus') === 'function'
    ) {
      (Reflect.get(focusTarget, 'focus') as () => void).call(focusTarget);
    }
  });

  // 菜单打开期间在 window 级监听 Escape、外部点击与捕获阶段外部右键以可靠关闭菜单，关闭或卸载时立即清理监听与互斥占位
  $effect(() => {
    if (!isContextMenuOpen) {
      return;
    }
    if (
      typeof window === 'undefined' ||
      typeof window.addEventListener !== 'function'
    ) {
      return () => {
        releaseActiveBranchContextMenu(menuInstanceId);
      };
    }

    const handleWindowKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault?.();
        closeContextMenu(true);
      }
    };

    const handleWindowOutsideInteraction = (event: Event): void => {
      if (!isEventInsideMenu(event, menuElement)) {
        closeContextMenu(false);
      }
    };

    window.addEventListener('keydown', handleWindowKeyDown);
    window.addEventListener('mousedown', handleWindowOutsideInteraction);
    window.addEventListener('pointerdown', handleWindowOutsideInteraction);
    window.addEventListener('contextmenu', handleWindowOutsideInteraction, true);

    return () => {
      window.removeEventListener('keydown', handleWindowKeyDown);
      window.removeEventListener('mousedown', handleWindowOutsideInteraction);
      window.removeEventListener('pointerdown', handleWindowOutsideInteraction);
      window.removeEventListener(
        'contextmenu',
        handleWindowOutsideInteraction,
        true,
      );
      releaseActiveBranchContextMenu(menuInstanceId);
    };
  });

  function toggleSection(): void {
    const next = !isSectionExpanded;
    if (expanded === undefined) {
      internalExpanded = next;
    }
    if (!next) {
      closeContextMenu(false);
    }
    onToggleSection?.(next);
  }

  function handleTreeBrowseRef(payload: RefTreeSelectPayload): void {
    closeContextMenu(false);
    const event = buildBranchBrowseEvent(payload);
    onBrowseRef?.(event);
    onSelectRef?.(event);
  }

  function handleTreeCheckoutRef(payload: RefTreeSelectPayload): void {
    closeContextMenu(false);
    const check = isBranchCheckoutAllowed(payload.entry, { isBusy, disabled });
    if (!check.allowed) {
      return;
    }
    const event = buildBranchCheckoutEvent(payload);
    onCheckoutRef?.(event);
    onSelectRef?.(event);
  }

  function handleTreeContextMenu(payload: RefTreeContextMenuPayload): void {
    claimActiveBranchContextMenu(menuInstanceId, () => {
      contextMenu = null;
    });
    contextMenuSessionSeq += 1;
    contextMenu = {
      entry: payload.entry,
      triggerNodeId: payload.node.id,
      clientX: payload.clientX,
      clientY: payload.clientY,
      isDetachedHead: false,
    };
  }

  function handleDetachedHeadBrowse(source: 'click' | 'keyboard'): void {
    if (detachedHeadInfo === null) {
      return;
    }
    closeContextMenu(false);
    const event = {
      entry: buildDetachedHeadMenuEntry(detachedHeadInfo),
      refName: 'HEAD',
      shortName: detachedHeadInfo.label,
      intent: 'BrowseHistory' as const,
      source,
    };
    onBrowseRef?.(event);
    onSelectRef?.(event);
  }

  function handleDetachedHeadContextMenu(anchor: {
    clientX: number;
    clientY: number;
  }): void {
    if (detachedHeadInfo === null) {
      return;
    }
    claimActiveBranchContextMenu(menuInstanceId, () => {
      contextMenu = null;
    });
    contextMenuSessionSeq += 1;
    contextMenu = {
      entry: buildDetachedHeadMenuEntry(detachedHeadInfo),
      triggerNodeId: 'detached:HEAD',
      clientX: anchor.clientX,
      clientY: anchor.clientY,
      isDetachedHead: true,
    };
  }

  function dispatchContextMenuAction(item: BranchContextMenuItem): void {
    if (item.disabled || contextMenu === null) {
      return;
    }
    const targetEntry = contextMenu.entry;
    const isDetachedAction = contextMenu.isDetachedHead === true;
    closeContextMenu(false);

    if (isDetachedAction) {
      if (item.id === 'new_branch_from' && detachedHeadInfo?.fullOid) {
        onCreateBranchAtHead?.(detachedHeadInfo.fullOid);
      }
      onContextAction?.(buildBranchContextActionEvent(item.id, targetEntry));
      return;
    }

    if (item.id === 'checkout') {
      const selectionEvent = buildBranchContextCheckoutEvent(targetEntry);
      onCheckoutRef?.(selectionEvent);
      onSelectRef?.(selectionEvent);
      onContextAction?.(buildBranchContextActionEvent('checkout', targetEntry));
      return;
    }

    const actionEvent = buildBranchContextActionEvent(item.id, targetEntry);

    switch (item.id) {
      case 'create_tracking_branch':
        onCreateTrackingBranch?.(targetEntry);
        break;
      case 'new_branch_from':
        onNewBranchFrom?.(targetEntry);
        break;
      case 'rename':
        onRenameBranch?.(targetEntry);
        break;
      case 'delete':
        onDeleteBranch?.(targetEntry);
        break;
      case 'merge_into_current':
        onMergeIntoCurrent?.(targetEntry);
        break;
      case 'rebase_current_onto':
        onRebaseCurrentOnto?.(targetEntry);
        break;
    }

    onContextAction?.(actionEvent);
  }

  function handleMenuKeyDown(event: KeyboardEvent): void {
    handleBranchMenuKeyDown({
      event,
      items: contextMenuItems,
      menuElement,
      onClose: closeContextMenu,
      onDispatch: dispatchContextMenuAction,
    });
  }
</script>

<section
  {@attach (node) => { sectionElement = node; return () => { sectionElement = null; }; }}
  class="branches-section"
  data-testid="branches-section"
  data-mode={mode}
  data-dirty={effectiveDirty ? 'true' : 'false'}
  aria-label={effectiveTitle}
>
  {#if showSectionHeader}
    <button
      type="button"
      class="branches-section-header"
      data-testid="branches-section-toggle"
      aria-expanded={isSectionExpanded}
      onclick={toggleSection}
    >
      <svg
        class={['chevron-icon', isSectionExpanded && 'chevron-icon-expanded']}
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
      <span class="branches-section-title">{effectiveTitle}</span>
      {#if effectiveEntries.length > 0}
        <span
          class="branches-section-count"
          data-testid="branches-section-count"
        >
          {effectiveEntries.length}
        </span>
      {/if}
    </button>
  {/if}

  {#if isSectionExpanded}
    {#if shouldRenderStatusMeta}
      <div
        class="branches-status-meta"
        data-testid="branches-status-meta"
      >
        <span
          class="branches-last-fetch"
          data-testid="branches-last-fetch"
          title={lastFetchTitle}
        >
          {lastFetchText}
        </span>
        {#if effectiveDirty}
          <span
            class="branches-dirty-badge"
            data-testid="branches-dirty-badge"
            title="工作区存在未提交改动"
          >
            工作区有改动
          </span>
        {/if}
      </div>
    {/if}

    {#if (mode === 'local' || mode === 'all') && detachedHeadInfo !== null}
      <div class="branches-detached-slot" data-testid="branches-detached-slot">
        <SidebarDetachedHead
          info={detachedHeadInfo}
          dirty={effectiveDirty}
          isSelected={isDetachedHeadBrowsing}
          testId="sidebar-detached-head"
          onBrowse={handleDetachedHeadBrowse}
          {onCreateBranchAtHead}
          onContextMenu={handleDetachedHeadContextMenu}
        />
      </div>
    {/if}

    <div class="branches-tree-host" data-testid="branches-tree-host">
      <RefTree
        {mode}
        {snapshot}
        entries={branches}
        {headKind}
        {headOid}
        dirty={effectiveDirty}
        lastFetchTimestampMs={effectiveLastFetchMs}
        {nowMs}
        {selectedRef}
        {defaultSelectedRef}
        {initialCollapsedIds}
        {collapseTagPaths}
        showMetaBar={false}
        disableHeadCheckout={mode === 'local'}
        ariaLabel={effectiveTreeAriaLabel}
        emptyText={effectiveEmptyText}
        testIdPrefix={treeTestIdPrefix}
        {onToggleCollapse}
        onBrowseRef={handleTreeBrowseRef}
        onCheckoutRef={handleTreeCheckoutRef}
        onContextMenu={handleTreeContextMenu}
      />
    </div>
  {/if}

  {#if contextMenu !== null}
    <BranchContextMenu
      {contextMenu}
      {mode}
      items={contextMenuItems}
      positionStyle={contextMenuPositionStyle}
      onAction={dispatchContextMenuAction}
      onKeyDown={handleMenuKeyDown}
      onMenuElementChange={(element) => {
        menuElement = element;
      }}
    />
  {/if}
</section>

<style>
  .branches-section {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: none;
    -webkit-user-select: none;
  }

  .branches-section-header {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    width: 100%;
    padding: var(--space-1);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-muted);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
    text-align: left;
    cursor: pointer;
  }

  .branches-section-header:hover {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
  }

  .branches-section-header:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .chevron-icon {
    flex-shrink: 0;
    transition: transform 120ms ease;
  }

  .chevron-icon-expanded {
    transform: rotate(90deg);
  }

  .branches-section-title {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .branches-section-count {
    flex-shrink: 0;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .branches-status-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    row-gap: var(--space-half);
    column-gap: var(--space-1);
    padding: 0 var(--sidebar-row-pad-end) var(--space-half) var(--space-1);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    min-width: 0;
  }

  .branches-last-fetch {
    flex: 1 0 auto;
    min-width: min(100%, var(--sidebar-meta-min-width));
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .branches-dirty-badge {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .branches-detached-slot {
    width: 100%;
    min-width: 0;
  }

  .branches-tree-host {
    min-width: 0;
  }
</style>
