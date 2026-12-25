<script lang="ts">
  // 提交历史空态提示：保留原有 no-repo / loading / empty 分支 DOM 与 scoped 样式
  let {
    noRepo,
    loading,
  }: {
    noRepo: boolean;
    loading: boolean;
  } = $props();
</script>

{#if noRepo}
  <div class="commit-list-empty" data-testid="commit-list-no-repo">
    请先打开本地仓库以浏览提交历史。
  </div>
{:else if loading}
  <div class="commit-list-empty" data-testid="commit-list-loading" role="status" aria-live="polite">
    正在加载提交历史...
  </div>
{:else}
  <div class="commit-list-empty" data-testid="commit-list-empty">
    当前引用下尚无提交记录。
  </div>
{/if}

<style>
  .commit-list-empty {
    padding: var(--space-3);
    color: var(--text-muted);
    font-size: var(--font-size-sm);
  }
</style>
