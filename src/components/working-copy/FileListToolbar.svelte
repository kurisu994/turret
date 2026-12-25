<script lang="ts">
  // Working Copy 文件列表头部：变更统计、树形/扁平视图切换、Stage/Unstage 批量操作、错误条与列头
  import type { CommandError } from '$lib/ipc';
  import type {
    FileListBulkActionKind,
    FileListViewMode,
  } from './fileListModel';

  interface FileListToolbarProps {
    /** 当前变更文件总数 */
    fileCount: number;
    /** 已全量暂存文件数 */
    stagedFileCount: number;
    /** 部分暂存（半选）文件数 */
    partialFileCount: number;
    /** 存在冲突的文件数 */
    conflictFileCount: number;
    /** 当前生效的视图模式（tree / flat） */
    activeViewMode: FileListViewMode;
    /** Stage All 是否可执行 */
    canStageAll: boolean;
    /** Unstage All 是否可执行 */
    canUnstageAll: boolean;
    /** Stage All 禁用提示文案 */
    stageAllDisabledReason: string | null;
    /** Unstage All 禁用提示文案 */
    unstageAllDisabledReason: string | null;
    /** 当前在途批量操作类型 */
    pendingBulkAction: FileListBulkActionKind | null;
    /** 当前生效的列表结构化错误 */
    effectiveError: CommandError | null;
    /** 当前内联错误是否允许直接重试（例如冲突文件外部编辑器打开失败后重试） */
    canRetryError?: boolean;
    /** 是否展示关闭错误按钮（仅组件内部动作/编辑器错误可本地关闭） */
    canDismissError: boolean;
    /** 切换树形/扁平视图回调 */
    onSwitchViewMode: (mode: FileListViewMode) => void;
    /** 触发全部暂存回调 */
    onStageAll: () => void;
    /** 触发全部取消暂存回调 */
    onUnstageAll: () => void;
    /** 重试当前可重试内联错误回调 */
    onRetryError?: () => void;
    /** 关闭当前内联错误回调 */
    onDismissError: () => void;
  }

  let {
    fileCount,
    stagedFileCount,
    partialFileCount,
    conflictFileCount,
    activeViewMode,
    canStageAll,
    canUnstageAll,
    stageAllDisabledReason,
    unstageAllDisabledReason,
    pendingBulkAction,
    effectiveError,
    canRetryError = false,
    canDismissError,
    onSwitchViewMode,
    onStageAll,
    onUnstageAll,
    onRetryError,
    onDismissError,
  }: FileListToolbarProps = $props();
</script>

<header class="file-list-toolbar">
  <div class="file-summary" data-testid="file-list-summary">
    <span class="summary-count">{fileCount} 个变更文件</span>
    {#if stagedFileCount > 0}
      <span class="summary-pill summary-pill-staged">已暂存 {stagedFileCount}</span>
    {/if}
    {#if partialFileCount > 0}
      <span class="summary-pill summary-pill-partial">部分暂存 {partialFileCount}</span>
    {/if}
    {#if conflictFileCount > 0}
      <span class="summary-pill summary-pill-conflict">冲突 {conflictFileCount}</span>
    {/if}
  </div>

  <div class="toolbar-controls">
    <div class="view-mode-group" role="group" aria-label="文件列表视图切换">
      <button
        type="button"
        class={['tool-btn', activeViewMode === 'tree' && 'tool-btn-active']}
        data-testid="file-list-mode-tree"
        aria-pressed={activeViewMode === 'tree'}
        onclick={() => onSwitchViewMode('tree')}
      >
        树形
      </button>
      <button
        type="button"
        class={['tool-btn', activeViewMode === 'flat' && 'tool-btn-active']}
        data-testid="file-list-mode-flat"
        aria-pressed={activeViewMode === 'flat'}
        onclick={() => onSwitchViewMode('flat')}
      >
        扁平
      </button>
    </div>

    <div class="bulk-actions" role="group" aria-label="批量暂存操作">
      <button
        type="button"
        class="tool-btn"
        data-testid="file-list-stage-all"
        disabled={!canStageAll}
        aria-disabled={!canStageAll ? 'true' : undefined}
        title={stageAllDisabledReason ?? '暂存全部未暂存变更'}
        onclick={onStageAll}
      >
        {#if pendingBulkAction === 'stage_all'}
          暂存中...
        {:else}
          Stage All
        {/if}
      </button>
      <button
        type="button"
        class="tool-btn"
        data-testid="file-list-unstage-all"
        disabled={!canUnstageAll}
        aria-disabled={!canUnstageAll ? 'true' : undefined}
        title={unstageAllDisabledReason ?? '取消暂存全部已暂存文件'}
        onclick={onUnstageAll}
      >
        {#if pendingBulkAction === 'unstage_all'}
          撤销中...
        {:else}
          Unstage All
        {/if}
      </button>
    </div>
  </div>
</header>

{#if effectiveError}
  <div
    class="file-list-error"
    role="alert"
    data-testid="file-list-error"
    data-error-code={effectiveError.code}
    data-error-retryable={effectiveError.retryable ? 'true' : 'false'}
  >
    <span class="error-code-badge">{effectiveError.code}</span>
    <span
      class="error-text"
      data-testid="file-list-error-message"
      title={effectiveError.message}
    >
      {effectiveError.message}
    </span>
    {#if canRetryError && onRetryError}
      <button
        type="button"
        class="tool-btn"
        data-testid="file-list-error-retry"
        onclick={onRetryError}
      >
        重试
      </button>
    {/if}
    {#if canDismissError}
      <button
        type="button"
        class="tool-btn"
        data-testid="file-list-error-dismiss"
        onclick={onDismissError}
      >
        关闭
      </button>
    {/if}
  </div>
{/if}

<div class="column-header" aria-hidden="true">
  <span class="col-checkbox">暂存</span>
  <span class="col-status" title="暂存区状态 (Index)">I</span>
  <span class="col-status" title="工作区状态 (Worktree)">W</span>
  <span class="col-path">路径</span>
</div>

<style>
  .file-list-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .file-summary {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .summary-count {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .summary-pill {
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 500;
  }

  .summary-pill-staged {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .summary-pill-partial {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .summary-pill-conflict {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .toolbar-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }

  .view-mode-group,
  .bulk-actions {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
  }

  .tool-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
  }

  .tool-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .tool-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .tool-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .tool-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    color: var(--accent-primary);
    font-weight: 600;
  }

  .file-list-error {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .error-code-badge {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    font-family: var(--font-mono);
    font-weight: 600;
    flex-shrink: 0;
  }

  .error-text {
    flex: 1;
    min-width: 0;
    word-break: break-word;
  }

  .column-header {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
    flex-shrink: 0;
  }

  .col-checkbox {
    width: calc(var(--space-3) + var(--space-2));
    flex-shrink: 0;
  }

  .col-status {
    width: calc(var(--space-3) + var(--space-1));
    text-align: center;
    font-family: var(--font-mono);
    flex-shrink: 0;
  }

  .col-path {
    flex: 1;
    min-width: 0;
  }
</style>
