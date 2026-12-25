<script lang="ts">
  // 工具栏左侧仓库摘要区：应用标识、仓库名、HEAD 分支/分离头、进行中操作与冲突数徽标
  import type { ToolbarRepoSummary } from './Toolbar.types';

  interface ToolbarRepoSummaryProps {
    repoSummary: ToolbarRepoSummary;
  }

  let { repoSummary }: ToolbarRepoSummaryProps = $props();
</script>

<div class="toolbar-repo-summary" data-testid="toolbar-repo-summary">
  <span class="toolbar-brand">Turret</span>
  <span
    class="repo-name"
    data-testid="toolbar-repo-name"
    title={repoSummary.worktreePath ?? '未打开本地仓库'}
  >
    {repoSummary.repoName}
  </span>

  {#if repoSummary.headLabel}
    <span
      class={[
        'repo-head-badge',
        repoSummary.headKind === 'Detached' && 'repo-head-badge-warning',
      ]}
      data-testid="toolbar-head-badge"
    >
      {repoSummary.headLabel}
    </span>
  {/if}

  {#if repoSummary.operationLabel}
    <span class="repo-op-badge" data-testid="toolbar-operation-badge">
      {repoSummary.operationLabel}
    </span>
  {/if}

  {#if repoSummary.conflictCount > 0}
    <span class="repo-conflict-badge" data-testid="toolbar-conflict-badge">
      冲突 {repoSummary.conflictCount}
    </span>
  {/if}
</div>

<style>
  .toolbar-repo-summary {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    flex: 1;
  }

  .toolbar-brand {
    font-size: var(--font-size-md);
    font-weight: 600;
    white-space: nowrap;
  }

  .repo-name {
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .repo-head-badge,
  .repo-op-badge,
  .repo-conflict-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .repo-head-badge {
    background: var(--bg-surface);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .repo-head-badge-warning,
  .repo-op-badge {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .repo-conflict-badge {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }
</style>
