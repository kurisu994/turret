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
    /** 本次将提交的已暂存文件总数（全暂存 + 部分暂存非冲突文件） */
    commitIncludedCount?: number;
    /** 存在工作区未暂存变更的文件数 */
    unstagedFileCount?: number;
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
    commitIncludedCount,
    unstagedFileCount = 0,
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

  const resolvedCommitIncludedCount = $derived<number>(
    commitIncludedCount ?? stagedFileCount + partialFileCount,
  );
</script>

<header class="file-list-toolbar" data-testid="file-list-toolbar">
  <div
    class="file-summary"
    data-testid="file-list-summary"
    data-staged-count={resolvedCommitIncludedCount}
    data-partial-count={partialFileCount}
    data-unstaged-count={unstagedFileCount}
    data-conflict-count={conflictFileCount}
  >
    <span class="summary-count">{fileCount} 个变更</span>
    <span
      class={[
        'summary-pill',
        resolvedCommitIncludedCount > 0 ? 'summary-pill-staged' : 'summary-pill-neutral',
      ]}
      data-testid="file-list-summary-staged"
      title={
        resolvedCommitIncludedCount > 0
          ? `本次将提交 ${resolvedCommitIncludedCount} 个已暂存文件（全暂存 ${stagedFileCount}，部分暂存 ${partialFileCount}）`
          : '当前暂存区暂无将提交的文件'
      }
    >
      将提交 {resolvedCommitIncludedCount}
    </span>
    {#if partialFileCount > 0}
      <span
        class="summary-pill summary-pill-partial"
        data-testid="file-list-summary-partial"
        title={`有 ${partialFileCount} 个文件同时含已暂存与未暂存更改，仅暂存部分会进入本次提交`}
      >
        部分暂存 {partialFileCount}
      </span>
    {/if}
    {#if unstagedFileCount > 0}
      <span
        class="summary-pill summary-pill-unstaged"
        data-testid="file-list-summary-unstaged"
        title={`工作区存在 ${unstagedFileCount} 个未暂存文件变更`}
      >
        未暂存 {unstagedFileCount}
      </span>
    {/if}
    {#if conflictFileCount > 0}
      <span
        class="summary-pill summary-pill-conflict"
        data-testid="file-list-summary-conflict"
        title={`存在 ${conflictFileCount} 个冲突文件，解决并暂存后才可继续`}
      >
        冲突 {conflictFileCount}
      </span>
    {/if}
  </div>

  <div class="toolbar-controls">
    <div class="view-mode-group" role="group" aria-label="文件列表视图切换">
      <button
        type="button"
        class={['segment-btn', activeViewMode === 'tree' && 'segment-btn-active']}
        data-testid="file-list-mode-tree"
        aria-pressed={activeViewMode === 'tree'}
        onclick={() => onSwitchViewMode('tree')}
      >
        树形
      </button>
      <button
        type="button"
        class={['segment-btn', activeViewMode === 'flat' && 'segment-btn-active']}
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
    gap: var(--wc-toolbar-gap);
    padding: var(--wc-toolbar-pad-y) var(--wc-toolbar-pad-x);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
    min-width: 0;
  }

  .file-summary {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
    max-width: 100%;
  }

  .summary-count {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .summary-pill {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-1-5);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 500;
    white-space: nowrap;
  }

  .summary-pill-neutral {
    background: var(--bg-panel);
    border-color: var(--border-subtle);
    color: var(--text-muted);
  }

  .summary-pill-staged {
    background: var(--wc-staged-bg);
    border-color: var(--wc-staged-border);
    color: var(--wc-staged-text);
  }

  .summary-pill-partial {
    background: var(--wc-partial-bg);
    border-color: var(--wc-partial-border);
    color: var(--wc-partial-text);
  }

  .summary-pill-unstaged {
    background: var(--wc-unstaged-bg);
    border-color: var(--wc-unstaged-border);
    color: var(--wc-unstaged-text);
  }

  .summary-pill-conflict {
    background: var(--status-error-bg);
    border-color: var(--wc-conflict-row-border);
    color: var(--status-error-text);
  }

  .toolbar-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--wc-toolbar-gap);
    min-width: 0;
    max-width: 100%;
  }

  .view-mode-group {
    display: inline-flex;
    align-items: center;
    padding: var(--space-half);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-segment);
    flex-shrink: 0;
  }

  .segment-btn {
    padding: var(--space-half) var(--space-1-5);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .segment-btn:hover {
    color: var(--text-primary);
  }

  .segment-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .segment-btn-active {
    background: var(--bg-panel);
    color: var(--accent-primary);
    font-weight: 600;
    box-shadow: var(--shadow-segment);
  }

  .bulk-actions {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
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

  .file-list-error {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-1) var(--wc-toolbar-pad-x);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
    min-width: 0;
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
    padding: var(--space-1) var(--wc-toolbar-pad-x);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
    flex-shrink: 0;
  }

  .col-checkbox {
    width: var(--wc-checkbox-col-width);
    text-align: center;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .col-status {
    width: var(--wc-status-col-width);
    text-align: center;
    font-family: var(--font-mono);
    flex-shrink: 0;
  }

  .col-path {
    flex: 1;
    min-width: 0;
  }
</style>
