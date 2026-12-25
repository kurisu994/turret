<script module lang="ts">
  // 引用树纯逻辑、类型与导航工具统一由同目录 TS 模块提供，组件仅保留展示与交互接线
  export {
    REF_TREE_GROUP_TITLES,
    type RefTreeMode,
    type RefTreeGroupKind,
    type RefTreeNodeKind,
    type RefTreeFolderNode,
    type RefTreeRemoteGroupNode,
    type RefTreeLeafNode,
    type RefTreeNode,
    type RefTreeVisibleNode,
    type RefTreeSelectPayload,
    type RefTreeContextMenuPayload,
    type RefSyncDeltaView,
    type RefTreeKeyAction,
    type BuildVisibleRefTreeInput,
    type RefTreeProps,
  } from './ref-tree-types';
  export {
    mapRefKindToGroup,
    resolveRefLeafNodeId,
    resolveRemoteBranchParts,
    buildLocalBranchRefTree,
    buildRemoteBranchRefTree,
    buildTagRefTree,
  } from './ref-tree-build';
  export { flattenVisibleRefTreeNodes } from './ref-tree-flatten';
  export {
    resolveEffectiveRefTreeSelectedId,
    formatRefAheadBehind,
    formatRefRowAriaLabel,
    formatRefTreeLastFetchTime,
    getRefTreeNodeTestId,
  } from './ref-tree-format';
  export {
    resolveRefTreeKeyAction,
    resolveRefTreeNodeContextMenuAnchor,
    focusRefTreeNode,
  } from './ref-tree-navigation';
</script>

<script lang="ts">
  // 通用 Git 引用树组件：消费 src/app.css Token，提供 `/` 路径折叠、HEAD/差值/分叉/脏状态/Fetch 时间展示与完整键盘导航
  import RefTreeRow from './RefTreeRow.svelte';
  import { resolveSidebarDetachedHeadInfo } from './detached-head-model';
  import { flattenVisibleRefTreeNodes } from './ref-tree-flatten';
  import type { RefTreeProps, RefTreeVisibleNode } from './ref-tree-types';
  import {
    formatRefTreeLastFetchTime,
    resolveEffectiveRefTreeSelectedId,
  } from './ref-tree-format';
  import {
    buildRefTreeBrowsePayload,
    buildRefTreeCheckoutPayload,
    buildRefTreeCollapsedSet,
    buildRefTreeContextMenuPayload,
    resolveEffectiveRefTreeFocusedId,
    resolveRefTreeEffectiveDirty,
    resolveRefTreeEffectiveLastFetchMs,
    resolveRefTreeEmptyText,
    resolveRefTreeLastFetchFullTitle,
    resolveRefTreeShouldShowMetaBar,
    resolveRefTreeNodeClickIntent,
    resolveRefTreeNodeDoubleClickIntent,
  } from './ref-tree-model';
  import {
    focusRefTreeNode,
    handleRefTreeKeyEvent,
  } from './ref-tree-navigation';

  let {
    mode = 'local',
    snapshot = null,
    entries = undefined,
    headKind = undefined,
    headOid = undefined,
    dirty = undefined,
    lastFetchTimestampMs = undefined,
    nowMs = undefined,
    selectedRef = undefined,
    defaultSelectedRef = null,
    initialCollapsedIds = [],
    collapseTagPaths = true,
    showMetaBar = undefined,
    disableHeadCheckout = false,
    ariaLabel = 'Git 引用导航树',
    emptyText = undefined,
    testIdPrefix = 'ref-tree',
    onToggleCollapse = undefined,
    onSelect = undefined,
    onBrowseRef = undefined,
    onCheckoutRef = undefined,
    onContextMenu = undefined,
  }: RefTreeProps = $props();

  let internalSelectedRef = $state<string | null | undefined>(undefined);
  let userFocusedId = $state<string | null>(null);
  let toggledCollapseMap = $state<Record<string, boolean>>({});
  let treeElement = $state<HTMLDivElement | null>(null);

  const isControlled = $derived<boolean>(selectedRef !== undefined);
  const uncontrolledSelectedRef = $derived<string | null>(
    internalSelectedRef !== undefined ? internalSelectedRef : defaultSelectedRef,
  );

  const effectiveDirty = $derived<boolean>(
    resolveRefTreeEffectiveDirty(dirty, snapshot),
  );

  const effectiveLastFetchMs = $derived<number | null>(
    resolveRefTreeEffectiveLastFetchMs(lastFetchTimestampMs, snapshot),
  );

  const shouldShowMetaBar = $derived<boolean>(
    resolveRefTreeShouldShowMetaBar({
      showMetaBar,
      snapshot,
      dirty,
      lastFetchTimestampMs,
    }),
  );

  const lastFetchText = $derived<string>(
    formatRefTreeLastFetchTime(effectiveLastFetchMs, nowMs),
  );

  const lastFetchFullTitle = $derived<string>(
    resolveRefTreeLastFetchFullTitle(effectiveLastFetchMs),
  );

  const resolvedEmptyText = $derived<string>(
    resolveRefTreeEmptyText(mode, emptyText),
  );

  const collapsedSet = $derived<ReadonlySet<string>>(
    buildRefTreeCollapsedSet(initialCollapsedIds, toggledCollapseMap),
  );

  const isDetachedHead = $derived<boolean>(
    resolveSidebarDetachedHeadInfo({
      headKind,
      headOid,
      snapshot,
    }) !== null,
  );

  const visibleNodes = $derived<RefTreeVisibleNode[]>(
    flattenVisibleRefTreeNodes({
      mode,
      snapshot,
      entries,
      collapsedIds: collapsedSet,
      collapseTagPaths,
      isDetachedHead,
    }),
  );

  const activeSelectedId = $derived<string | null>(
    resolveEffectiveRefTreeSelectedId({
      controlledSelectedRef: selectedRef,
      uncontrolledSelectedRef,
      visibleNodes,
    }),
  );

  const effectiveFocusedId = $derived<string | null>(
    resolveEffectiveRefTreeFocusedId({
      userFocusedId,
      activeSelectedId,
      visibleNodes,
    }),
  );

  // 外部受控 selectedRef 变更时同步游标聚焦，避免旧游标停留在历史位置
  let lastExternalSelectedRef: string | null | undefined = undefined;
  $effect(() => {
    const nextExternal = selectedRef;
    if (nextExternal !== lastExternalSelectedRef) {
      lastExternalSelectedRef = nextExternal;
      if (nextExternal !== undefined) {
        userFocusedId = null;
      }
    }
  });

  function setNodeCollapsed(nodeId: string, collapsed: boolean): void {
    toggledCollapseMap = {
      ...toggledCollapseMap,
      [nodeId]: collapsed,
    };
    onToggleCollapse?.(nodeId, collapsed);
  }

  function toggleNodeCollapse(nodeId: string): void {
    setNodeCollapsed(nodeId, !collapsedSet.has(nodeId));
  }

  function focusNode(nodeId: string): void {
    userFocusedId = nodeId;
    focusRefTreeNode(treeElement, nodeId);
  }

  function handleTreeContainerFocus(event: FocusEvent): void {
    if (event.target === event.currentTarget && effectiveFocusedId !== null) {
      focusNode(effectiveFocusedId);
    }
  }

  function emitBrowseSelection(
    node: RefTreeVisibleNode,
    source: 'click' | 'keyboard',
  ): void {
    const payload = buildRefTreeBrowsePayload(node, source);
    if (!payload) {
      return;
    }
    userFocusedId = node.id;
    if (!isControlled) {
      internalSelectedRef = node.id;
    }
    onBrowseRef?.(payload);
    onSelect?.(payload);
  }

  function handleNodeClick(node: RefTreeVisibleNode): void {
    userFocusedId = node.id;
    const intent = resolveRefTreeNodeClickIntent(node);
    if (intent === 'toggle') {
      toggleNodeCollapse(node.id);
      return;
    }
    if (intent === 'browse') {
      // 单击引用严格仅触发 BrowseHistory 意图，绝不隐式检出或修改 HEAD
      emitBrowseSelection(node, 'click');
    }
  }

  function handleNodeDoubleClick(node: RefTreeVisibleNode): void {
    const intent = resolveRefTreeNodeDoubleClickIntent(node, disableHeadCheckout);
    if (intent === 'none') {
      return;
    }
    userFocusedId = node.id;
    const payload = buildRefTreeCheckoutPayload(node);
    if (!payload) {
      return;
    }
    onCheckoutRef?.(payload);
    onSelect?.(payload);
  }

  function handleNodeContextMenu(
    node: RefTreeVisibleNode,
    event: MouseEvent,
  ): void {
    if (!onContextMenu) {
      return;
    }
    const payload = buildRefTreeContextMenuPayload(node, event);
    if (!payload) {
      return;
    }
    event.preventDefault?.();
    userFocusedId = node.id;
    onContextMenu(payload);
  }

  function executeTreeKeyDown(
    focusedNodeId: string | null,
    event: KeyboardEvent,
    fallbackTarget?: unknown,
  ): void {
    handleRefTreeKeyEvent({
      nodes: visibleNodes,
      focusedNodeId,
      event,
      treeElement,
      fallbackTarget,
      onFocusNode: focusNode,
      onSetFocusedNode: (nodeId) => {
        userFocusedId = nodeId;
      },
      onSetCollapsed: setNodeCollapsed,
      onToggleCollapse: toggleNodeCollapse,
      onBrowseSelection: emitBrowseSelection,
      onContextMenu,
    });
  }

  function handleTreeKeyDown(event: KeyboardEvent): void {
    executeTreeKeyDown(effectiveFocusedId, event);
  }

  function handleNodeKeyDown(
    node: RefTreeVisibleNode,
    event: KeyboardEvent,
  ): void {
    executeTreeKeyDown(node.id, event, event.currentTarget);
  }
</script>

<div
  class="ref-tree-root"
  data-testid={testIdPrefix}
  data-mode={mode}
  data-dirty={effectiveDirty ? 'true' : 'false'}
>
  {#if shouldShowMetaBar}
    <div
      class="ref-tree-meta"
      data-testid={`${testIdPrefix}-meta`}
    >
      <span
        class="ref-tree-last-fetch"
        data-testid={`${testIdPrefix}-last-fetch`}
        title={lastFetchFullTitle}
      >
        {lastFetchText}
      </span>

      {#if effectiveDirty}
        <span
          class="ref-tree-dirty-pill"
          data-testid={`${testIdPrefix}-status-dirty`}
          title="工作区存在未提交改动"
        >
          Dirty
        </span>
      {/if}
    </div>
  {/if}

  <div
    {@attach (node) => { treeElement = node; return () => { treeElement = null; }; }}
    class="ref-tree-list"
    role="tree"
    tabindex={-1}
    aria-label={ariaLabel}
    data-testid={`${testIdPrefix}-tree`}
    onfocus={handleTreeContainerFocus}
    onkeydown={handleTreeKeyDown}
  >
    {#if visibleNodes.length > 0}
      {#each visibleNodes as node (node.id)}
        <RefTreeRow
          {node}
          {activeSelectedId}
          {effectiveFocusedId}
          {testIdPrefix}
          {effectiveDirty}
          onActivate={handleNodeClick}
          onDoubleActivate={handleNodeDoubleClick}
          onContextMenu={handleNodeContextMenu}
          onKeyDown={handleNodeKeyDown}
          onFocus={(focusedNode) => {
            userFocusedId = focusedNode.id;
          }}
        />
      {/each}
    {:else}
      <p
        class="ref-tree-empty"
        data-testid={`${testIdPrefix}-empty`}
      >
        {resolvedEmptyText}
      </p>
    {/if}
  </div>
</div>

<style>
  .ref-tree-root {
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

  .ref-tree-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    min-width: 0;
  }

  .ref-tree-last-fetch {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .ref-tree-dirty-pill {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .ref-tree-list {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    outline: none;
    min-width: 0;
  }

  .ref-tree-empty {
    margin: 0;
    padding: var(--space-half) var(--space-2);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }
</style>
