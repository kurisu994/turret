<script lang="ts">
  // 提交详情加载/错误/空态面板：保留原状态 DOM、父节点重试入口与 scoped 样式
  import type { CommandError } from '$lib/ipc';
  import type { CommitParentSummary } from '$lib/ipc_m11';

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
    <div
      class="parent-selector-bar state-parent-bar"
      data-testid="commit-parent-selector"
      data-parent-mode="merge"
    >
      <span class="parent-bar-label">对比父节点</span>
      <div
        class="parent-selector-group"
        role="group"
        aria-label="选择合并提交对比父节点"
        data-testid="commit-parent-selector-group"
      >
        {#each resolvedParents as parent, idx (parent.oid)}
          <button
            type="button"
            class="parent-btn"
            data-testid={`commit-parent-option-${idx}`}
            data-parent-oid={parent.oid}
            aria-pressed={false}
            onclick={() => onSelectParent(parent.oid)}
          >
            <span class="parent-index">P{idx + 1}</span>
            <code class="parent-sha">{parent.shortOid}</code>
            {#if parent.subject}
              <span class="parent-subject">{parent.subject}</span>
            {/if}
          </button>
        {/each}
      </div>
      <span class="inline-status" data-testid="commit-parent-loading" role="status">
        切换父节点中...
      </span>
    </div>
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
    <div
      class="parent-selector-bar state-parent-bar"
      data-testid="commit-parent-selector"
      data-parent-mode="merge"
    >
      <span class="parent-bar-label">切换其他父节点</span>
      <div
        class="parent-selector-group"
        role="group"
        aria-label="选择合并提交对比父节点"
        data-testid="commit-parent-selector-group"
      >
        {#each resolvedParents as parent, idx (parent.oid)}
          <button
            type="button"
            class="parent-btn"
            data-testid={`commit-parent-option-${idx}`}
            data-parent-oid={parent.oid}
            aria-pressed={false}
            onclick={() => onSelectParent(parent.oid)}
          >
            <span class="parent-index">P{idx + 1}</span>
            <code class="parent-sha">{parent.shortOid}</code>
            {#if parent.subject}
              <span class="parent-subject">{parent.subject}</span>
            {/if}
          </button>
        {/each}
      </div>
    </div>
  {/if}
</div>
{:else}
<div class="state-panel state-panel-empty" data-testid="commit-details-empty">
  请从提交历史列表选择一条提交以查看详情与文件变更。
</div>
{/if}

<style>
  .state-panel {
    padding: var(--space-3);
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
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
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    margin-bottom: var(--space-1);
  }

  .state-desc {
    margin: 0;
    font-size: var(--font-size-xs);
    word-break: break-word;
  }

  .state-parent-bar {
    margin-top: var(--space-2);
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

  .parent-selector-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    padding-top: var(--space-1);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .parent-bar-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .parent-selector-group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .parent-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    max-width: 100%;
  }

  .parent-btn:hover {
    background: var(--bg-surface-hover);
  }

  .parent-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .parent-index {
    font-weight: 600;
    flex-shrink: 0;
  }

  .parent-sha {
    font-family: var(--font-mono);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .parent-subject {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 28ch;
  }

  .inline-status {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
