<script lang="ts">
  // 提交历史虚拟滚动视口与底部分页组合：保留原 attach 滚动容器 DOM 与 scoped 样式
  import type { CommitSummaryEntry, RefTreeSnapshot } from '$lib/ipc_m11';
  import {
    COMMIT_GRAPH_MAX_COLUMN_WIDTH,
    type CommitGraphLayout,
  } from './commit-graph-layout';
  import type { CommitVirtualWindowItem } from './commit-list-types';
  import CommitListRow from './CommitListRow.svelte';
  import CommitListFooter from './CommitListFooter.svelte';

  let {
    activeEntries,
    renderedItems,
    graphLayout,
    graphMaxColumnWidth = COMMIT_GRAPH_MAX_COLUMN_WIDTH,
    availableRowWidth = null,
    windowWidth = null,
    activeSelectedOid,
    refs,
    activeDescendantId,
    safeViewportHeight,
    totalHeight,
    renderedStartIndex,
    renderedEndIndex,
    hasMore,
    isLoadingMore,
    isLoadingInitial,
    canLoadMore,
    onScrollContainerChange,
    onViewportScroll,
    onListKeyDown,
    onRowMouseDown,
    onSelectEntry,
    onRowContextMenu = undefined,
    onLoadMore,
  }: {
    activeEntries: readonly CommitSummaryEntry[];
    renderedItems: readonly CommitVirtualWindowItem<CommitSummaryEntry>[];
    graphLayout: CommitGraphLayout;
    graphMaxColumnWidth?: number;
    availableRowWidth?: number | null;
    windowWidth?: number | null;
    activeSelectedOid: string | null;
    refs: RefTreeSnapshot | null;
    activeDescendantId: string | undefined;
    safeViewportHeight: number;
    totalHeight: number;
    renderedStartIndex: number;
    renderedEndIndex: number;
    hasMore: boolean;
    isLoadingMore: boolean;
    isLoadingInitial: boolean;
    canLoadMore: boolean;
    onScrollContainerChange: (node: HTMLDivElement | null) => void;
    onViewportScroll: (event: UIEvent & { currentTarget: HTMLDivElement }) => void;
    onListKeyDown: (event: KeyboardEvent) => void;
    onRowMouseDown: (event: MouseEvent) => void;
    onSelectEntry: (
      entry: CommitSummaryEntry,
      index: number,
      reveal: boolean,
      ensureFocus?: boolean,
    ) => void;
    onRowContextMenu?: (
      entry: CommitSummaryEntry,
      index: number,
      event: MouseEvent,
    ) => void;
    onLoadMore: () => void;
  } = $props();
</script>

<div
  {@attach (node) => {
    onScrollContainerChange(node);
    return () => {
      onScrollContainerChange(null);
    };
  }}
  class="commit-viewport"
  data-testid="commit-list-viewport"
  data-total-rows={activeEntries.length}
  data-rendered-rows={renderedItems.length}
  data-start-index={renderedStartIndex}
  data-end-index={renderedEndIndex}
  data-graph-max-lanes={graphLayout.maxLanes}
  data-graph-max-column-width={graphMaxColumnWidth}
  data-graph-unresolved-count={graphLayout.unresolvedRowCount}
  role="listbox"
  tabindex="0"
  aria-label="提交历史虚拟列表"
  aria-activedescendant={activeDescendantId}
  style={`height: ${safeViewportHeight}px;`}
  onscroll={onViewportScroll}
  onkeydown={onListKeyDown}
>
  <div class="commit-virtual-canvas" style={`height: ${totalHeight}px;`}>
    {#each renderedItems as vItem (vItem.item.oid)}
      <CommitListRow
        entry={vItem.item}
        virtualIndex={vItem.index}
        top={vItem.top}
        size={vItem.size}
        {activeSelectedOid}
        {refs}
        graphRow={graphLayout.rows[vItem.index]}
        graphMaxLanes={graphLayout.maxLanes}
        {graphMaxColumnWidth}
        {availableRowWidth}
        {windowWidth}
        onMouseDown={onRowMouseDown}
        onActivate={onSelectEntry}
        onContextMenu={onRowContextMenu}
        onListKeyDown={onListKeyDown}
      />
    {/each}
  </div>
</div>

<CommitListFooter
  {hasMore}
  {isLoadingMore}
  {isLoadingInitial}
  {canLoadMore}
  totalCount={activeEntries.length}
  onLoadMore={onLoadMore}
/>

<style>
  .commit-viewport {
    position: relative;
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    overflow-x: hidden;
    overscroll-behavior: none;
    background: var(--bg-panel);
  }

  .commit-viewport:focus-visible {
    outline: none;
    box-shadow: inset var(--focus-ring);
  }

  .commit-virtual-canvas {
    position: relative;
    width: 100%;
  }
</style>
