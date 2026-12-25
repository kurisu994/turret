<script lang="ts">
  // 提交历史虚拟滚动视口与底部分页组合：保留原 attach 滚动容器 DOM 与 scoped 样式
  import type { CommitSummaryEntry, RefTreeSnapshot } from '$lib/ipc_m11';
  import type { CommitVirtualWindowItem } from './commit-list-types';
  import CommitListRow from './CommitListRow.svelte';
  import CommitListFooter from './CommitListFooter.svelte';

  let {
    activeEntries,
    renderedItems,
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
    onLoadMore,
  }: {
    activeEntries: readonly CommitSummaryEntry[];
    renderedItems: readonly CommitVirtualWindowItem<CommitSummaryEntry>[];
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
        onMouseDown={onRowMouseDown}
        onActivate={onSelectEntry}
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
