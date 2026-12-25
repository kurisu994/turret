<script lang="ts">
  // 提交历史工具栏：ref 筛选下拉与刷新按钮，保留原 DOM 与 scoped 样式
  import type { CommitSummaryEntry } from '$lib/ipc_m11';
  import type {
    CommitListController,
    CommitRefFilterOption,
  } from './commit-list-types';

  let {
    activeRefName,
    effectiveRefOptions,
    effectiveRepoId,
    entries,
    activeEntries,
    hasMore,
    activeController,
    isLoadingInitial,
    onRefSelectChange,
    onRefresh,
  }: {
    activeRefName: string | null;
    effectiveRefOptions: readonly CommitRefFilterOption[];
    effectiveRepoId: string | null;
    entries: readonly CommitSummaryEntry[] | undefined;
    activeEntries: readonly CommitSummaryEntry[];
    hasMore: boolean;
    activeController: CommitListController | null;
    isLoadingInitial: boolean;
    onRefSelectChange: (
      event: Event & { currentTarget: HTMLSelectElement },
    ) => void;
    onRefresh: () => void;
  } = $props();
</script>

<header class="commit-list-toolbar" data-testid="commit-list-toolbar">
  <div class="toolbar-ref-filter">
    <label class="ref-filter-label" for="commit-list-ref-select">引用</label>
    <select
      id="commit-list-ref-select"
      class="ref-filter-select"
      data-testid="commit-list-ref-select"
      aria-label="按引用筛选提交历史"
      value={activeRefName ?? ''}
      disabled={effectiveRepoId === null && entries === undefined}
      onchange={onRefSelectChange}
    >
      {#each effectiveRefOptions as opt (opt.value ?? '__HEAD__')}
        <option value={opt.value ?? ''}>{opt.label}</option>
      {/each}
    </select>
  </div>

  <div class="toolbar-meta">
    <span class="commit-count" data-testid="commit-list-count">
      已加载 {activeEntries.length} 条{#if hasMore}+{/if}
    </span>
    {#if activeController !== null}
      <button
        type="button"
        class="toolbar-btn"
        data-testid="commit-list-refresh-btn"
        disabled={effectiveRepoId === null || isLoadingInitial}
        onclick={onRefresh}
      >
        {isLoadingInitial ? '加载中...' : '刷新'}
      </button>
    {/if}
  </div>
</header>

<style>
  .commit-list-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    min-height: var(--toolbar-height);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .toolbar-ref-filter {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    flex: 1;
  }

  .ref-filter-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .ref-filter-select {
    min-width: 0;
    max-width: 100%;
    flex: 1;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .ref-filter-select:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .toolbar-meta {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-shrink: 0;
  }

  .commit-count {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    white-space: nowrap;
  }

  .toolbar-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
  }

  .toolbar-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .toolbar-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .toolbar-btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
</style>
