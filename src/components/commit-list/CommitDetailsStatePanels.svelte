<script lang="ts">
  // 提交详情加载/错误/空态面板：复用 CommitDetailsParentBar 提供切换其他父节点的原子恢复出口
  import type { CommandError } from '$lib/ipc';
  import type { CommitParentSummary } from '$lib/ipc_m11';
  import CommitDetailsParentBar from './CommitDetailsParentBar.svelte';

  let {
    kind,
    resolvedParents = [],
    detailError = null,
    hasController = false,
    onSelectParent = () => {},
    onRetryDetail = () => {},
  }: {
    kind: 'loading' | 'error' | 'empty';
    resolvedParents?: readonly CommitParentSummary[];
    detailError?: CommandError | null;
    hasController?: boolean;
    onSelectParent?: (parentOid: string) => void;
    onRetryDetail?: () => void;
  } = $props();

  const errorCode = $derived(detailError?.code ?? '');
  const errorMessage = $derived(detailError?.message ?? '');
</script>

{#if kind === 'loading'}
  <div
    class="state-panel"
    data-testid="commit-details-loading"
    role="status"
    aria-live="polite"
  >
    <div>正在加载提交详情...</div>
    {#if resolvedParents.length >= 2}
      <CommitDetailsParentBar
        mode="merge"
        parents={resolvedParents}
        selectedParentOid={null}
        label="对比父节点"
        isLoading={true}
        embeddedInStatePanel={true}
        {onSelectParent}
      />
    {/if}
  </div>
{:else if kind === 'error'}
  <div
    class="state-panel state-panel-error"
    data-testid="commit-details-error"
    data-error-code={errorCode}
    role="alert"
  >
    <div class="state-header">
      <strong>无法加载提交详情 [{errorCode}]</strong>
      {#if hasController}
        <button
          type="button"
          class="action-btn"
          data-testid="commit-details-retry-btn"
          onclick={onRetryDetail}
        >
          重试
        </button>
      {/if}
    </div>
    <p class="state-desc">{errorMessage}</p>
    {#if resolvedParents.length >= 2}
      <CommitDetailsParentBar
        mode="merge"
        parents={resolvedParents}
        selectedParentOid={null}
        label="切换其他父节点"
        isLoading={false}
        embeddedInStatePanel={true}
        {onSelectParent}
      />
    {/if}
  </div>
{:else}
  <div class="state-panel state-panel-empty" data-testid="commit-details-empty">
    请从提交历史列表选择一条提交以查看详情与文件变更。
  </div>
{/if}

<style>
  .state-panel {
    padding: var(--details-pad-y) var(--details-pad-x);
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
    min-width: 0;
  }

  .state-panel-empty {
    color: var(--text-muted);
  }

  .state-panel-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .state-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    margin-bottom: var(--space-1);
  }

  .state-desc {
    margin: 0;
    font-size: var(--font-size-xs);
    overflow-wrap: anywhere;
    word-break: break-word;
  }

  .action-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .action-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .action-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }
</style>
