<script lang="ts">
  // 提交历史底部分页栏：加载更多按钮 / 全部加载提示，保留原 DOM 与 scoped 样式
  let {
    hasMore,
    isLoadingMore,
    isLoadingInitial,
    canLoadMore,
    totalCount,
    onLoadMore,
  }: {
    hasMore: boolean;
    isLoadingMore: boolean;
    isLoadingInitial: boolean;
    canLoadMore: boolean;
    totalCount: number;
    onLoadMore: () => void;
  } = $props();
</script>

<footer class="commit-list-footer" data-testid="commit-list-footer">
  {#if hasMore}
    <button
      type="button"
      class="load-more-btn"
      data-testid="commit-list-load-more-btn"
      disabled={isLoadingMore || isLoadingInitial || !canLoadMore}
      aria-busy={isLoadingMore ? 'true' : undefined}
      onclick={onLoadMore}
    >
      {isLoadingMore ? '正在加载更多提交...' : '加载更多提交'}
    </button>
  {:else}
    <span class="footer-end-label" data-testid="commit-list-end-label">
      已加载全部 {totalCount} 条提交
    </span>
  {/if}
</footer>

<style>
  .commit-list-footer {
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--space-2) var(--space-3);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .load-more-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
  }

  .load-more-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .load-more-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .load-more-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  .footer-end-label {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
