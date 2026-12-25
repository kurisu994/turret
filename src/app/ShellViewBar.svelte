<script lang="ts">
  // 顶部主视图切换条：Working Copy / History / Bookmarks 与当前历史引用/Amend 徽标。
  type ShellActiveView = 'working_copy' | 'history' | 'bookmarks';

  let {
    activeView,
    hasRepo,
    amendActive,
    activeHistoryRefLabel,
    onSwitchWorkingCopy,
    onSwitchHistory,
    onSwitchBookmarks,
  }: {
    activeView: ShellActiveView;
    hasRepo: boolean;
    amendActive: boolean;
    activeHistoryRefLabel: string;
    onSwitchWorkingCopy: () => void;
    onSwitchHistory: () => void;
    onSwitchBookmarks: () => void;
  } = $props();
</script>

<nav
  class="shell-view-bar"
  data-testid="shell-view-bar"
  aria-label="主视图切换"
>
  <div class="shell-view-tabs" role="tablist" aria-label="工作区视图">
    <button
      type="button"
      role="tab"
      class={['shell-view-btn', activeView === 'working_copy' && 'shell-view-btn-active']}
      data-testid="shell-view-tab-working-copy"
      aria-selected={activeView === 'working_copy'}
      onclick={onSwitchWorkingCopy}
    >
      Working Copy
    </button>
    <button
      type="button"
      role="tab"
      class={['shell-view-btn', activeView === 'history' && 'shell-view-btn-active']}
      data-testid="shell-view-tab-history"
      aria-selected={activeView === 'history'}
      disabled={!hasRepo}
      onclick={onSwitchHistory}
    >
      History
    </button>
    <button
      type="button"
      role="tab"
      class={['shell-view-btn', activeView === 'bookmarks' && 'shell-view-btn-active']}
      data-testid="shell-view-tab-bookmarks"
      aria-selected={activeView === 'bookmarks'}
      onclick={onSwitchBookmarks}
    >
      Bookmarks
    </button>
  </div>

  <div class="shell-view-meta">
    {#if activeView === 'history' && hasRepo}
      <span class="shell-view-pill" data-testid="history-active-ref-pill">
        Ref: {activeHistoryRefLabel}
      </span>
    {:else if activeView === 'working_copy' && amendActive}
      <span class="shell-view-pill shell-view-pill-accent" data-testid="shell-amend-indicator">
        Amend Mode
      </span>
    {/if}
  </div>
</nav>

<style>
  .shell-view-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .shell-view-tabs {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  .shell-view-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .shell-view-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .shell-view-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .shell-view-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .shell-view-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    color: var(--text-primary);
    font-weight: 600;
  }

  .shell-view-meta {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .shell-view-pill {
    padding: var(--space-hairline) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .shell-view-pill-accent {
    border-color: var(--accent-primary);
    background: var(--bg-selected);
    color: var(--accent-primary);
    font-weight: 600;
  }
</style>
