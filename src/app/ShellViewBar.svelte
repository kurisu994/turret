<script lang="ts">
  // 主视图分段切换控件：Working Copy / History / Bookmarks 与当前历史引用/Amend/Stashes 元信息徽标。
  // 支持嵌入单条主工具栏（embedded=true）及独立渲染，保留完整 ARIA tablist 键盘交互与既有 data-testid。
  import type { ShellActiveView } from './shell-constants';

  let {
    activeView,
    hasRepo,
    amendActive,
    activeHistoryRefLabel,
    embedded = false,
    onSwitchWorkingCopy,
    onSwitchHistory,
    onSwitchBookmarks,
  }: {
    activeView: ShellActiveView;
    hasRepo: boolean;
    amendActive: boolean;
    activeHistoryRefLabel: string;
    embedded?: boolean;
    onSwitchWorkingCopy: () => void;
    onSwitchHistory: () => void;
    onSwitchBookmarks: () => void;
  } = $props();

  let workingCopyBtnEl = $state<HTMLButtonElement | null>(null);
  let historyBtnEl = $state<HTMLButtonElement | null>(null);
  let bookmarksBtnEl = $state<HTMLButtonElement | null>(null);

  /** 计算 Roving tabindex 唯一可停靠页签（无仓库或处于侧栏 Stashes 视图时回退至 Working Copy） */
  const activeTabStopView = $derived<ShellActiveView>(
    activeView === 'stashes' || (activeView === 'history' && !hasRepo)
      ? 'working_copy'
      : activeView,
  );

  /** 在 tablist 中响应左右方向键与 Home/End，循环切换并聚焦可用视图标签 */
  function handleTabListKeyDown(event: KeyboardEvent): void {
    const enabledTabs: Array<{
      view: ShellActiveView;
      el: HTMLButtonElement | null;
      activate: () => void;
    }> = [
      {
        view: 'working_copy',
        el: workingCopyBtnEl,
        activate: onSwitchWorkingCopy,
      },
      ...(hasRepo
        ? [
            {
              view: 'history' as const,
              el: historyBtnEl,
              activate: onSwitchHistory,
            },
          ]
        : []),
      {
        view: 'bookmarks',
        el: bookmarksBtnEl,
        activate: onSwitchBookmarks,
      },
    ];
    if (enabledTabs.length <= 1) {
      return;
    }

    const currentIdx = Math.max(
      0,
      enabledTabs.findIndex((item) => item.view === activeView),
    );
    let nextIdx = -1;
    if (event.key === 'ArrowRight') {
      nextIdx = (currentIdx + 1) % enabledTabs.length;
    } else if (event.key === 'ArrowLeft') {
      nextIdx = (currentIdx - 1 + enabledTabs.length) % enabledTabs.length;
    } else if (event.key === 'Home') {
      nextIdx = 0;
    } else if (event.key === 'End') {
      nextIdx = enabledTabs.length - 1;
    }
    if (nextIdx < 0) {
      return;
    }

    event.preventDefault();
    const target = enabledTabs[nextIdx];
    target.activate();
    target.el?.focus();
  }
</script>

<nav
  class={['shell-view-bar', embedded && 'shell-view-bar-embedded']}
  data-testid="shell-view-bar"
  data-embedded={embedded ? 'true' : 'false'}
  aria-label="主视图切换"
>
  <div
    class="shell-view-tabs"
    role="tablist"
    aria-label="工作区视图"
    tabindex="-1"
    onkeydown={handleTabListKeyDown}
  >
    <button
      type="button"
      role="tab"
      tabindex={activeTabStopView === 'working_copy' ? 0 : -1}
      class={['shell-view-btn', activeView === 'working_copy' && 'shell-view-btn-active']}
      data-testid="shell-view-tab-working-copy"
      aria-selected={activeView === 'working_copy'}
      aria-label="工作区视图（Working Copy）"
      title="切换到工作区视图（Working Copy）"
      {@attach (node) => {
        workingCopyBtnEl = node;
        return () => {
          workingCopyBtnEl = null;
        };
      }}
      onclick={onSwitchWorkingCopy}
    >
      Working Copy
    </button>
    <button
      type="button"
      role="tab"
      tabindex={activeTabStopView === 'history' ? 0 : -1}
      class={['shell-view-btn', activeView === 'history' && 'shell-view-btn-active']}
      data-testid="shell-view-tab-history"
      aria-selected={activeView === 'history'}
      aria-label="提交历史视图（History）"
      title={hasRepo
        ? '切换到提交历史视图（History）'
        : '请先打开本地仓库后查看提交历史'}
      disabled={!hasRepo}
      {@attach (node) => {
        historyBtnEl = node;
        return () => {
          historyBtnEl = null;
        };
      }}
      onclick={onSwitchHistory}
    >
      History
    </button>
    <button
      type="button"
      role="tab"
      tabindex={activeTabStopView === 'bookmarks' ? 0 : -1}
      class={['shell-view-btn', activeView === 'bookmarks' && 'shell-view-btn-active']}
      data-testid="shell-view-tab-bookmarks"
      aria-selected={activeView === 'bookmarks'}
      aria-label="仓库书签视图（Bookmarks）"
      title="切换到仓库书签管理视图（Bookmarks）"
      {@attach (node) => {
        bookmarksBtnEl = node;
        return () => {
          bookmarksBtnEl = null;
        };
      }}
      onclick={onSwitchBookmarks}
    >
      Bookmarks
    </button>
  </div>

  {#if (activeView === 'history' && hasRepo) || (activeView === 'stashes' && hasRepo) || (activeView === 'working_copy' && amendActive)}
    <div class="shell-view-meta">
      {#if activeView === 'history' && hasRepo}
        <span
          class="shell-view-pill"
          data-testid="history-active-ref-pill"
          title={`当前浏览的历史引用：${activeHistoryRefLabel}`}
          aria-label={`当前浏览的历史引用：${activeHistoryRefLabel}`}
        >
          Ref: {activeHistoryRefLabel}
        </span>
      {:else if activeView === 'stashes' && hasRepo}
        <span
          class="shell-view-pill shell-view-pill-accent"
          data-testid="shell-stashes-indicator"
          title="当前处于贮藏列表视图（Stashes）"
          aria-label="当前处于贮藏列表视图（Stashes）"
        >
          Stashes
        </span>
      {:else if activeView === 'working_copy' && amendActive}
        <span
          class="shell-view-pill shell-view-pill-accent"
          data-testid="shell-amend-indicator"
          role="status"
          title="当前处于修正上次提交模式（Amend）"
          aria-label="当前处于修正上次提交模式（Amend）"
        >
          Amend Mode
        </span>
      {/if}
    </div>
  {/if}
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
    min-width: 0;
    flex-shrink: 0;
  }

  .shell-view-bar-embedded {
    padding: 0;
    background: transparent;
    border-bottom: none;
    gap: var(--toolbar-group-gap);
    flex: 0 1 auto;
    min-width: min-content;
    max-width: 100%;
  }

  .shell-view-tabs {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    padding: var(--space-half);
    border-radius: var(--radius-md);
    background: var(--bg-segment);
    flex-shrink: 0;
  }

  .shell-view-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    height: var(--control-height-sm);
    padding: 0 var(--toolbar-btn-pad-x);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .shell-view-btn:hover:not(:disabled):not(.shell-view-btn-active) {
    color: var(--text-primary);
    background: var(--bg-surface-hover);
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
    background: var(--bg-elevated);
    border-color: var(--border-subtle);
    color: var(--text-primary);
    font-weight: 600;
    box-shadow: var(--shadow-segment);
  }

  .shell-view-meta {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    /* P2-04：真实消费 --toolbar-pill-min-width 并限制 overflow，确保超长 Ref 胶囊在 1280px 紧凑工具栏中可按 72px 下限收缩省略且不撑开外层 min-content */
    min-width: min(var(--toolbar-pill-min-width), 100%);
    flex: 0 1 auto;
    max-width: var(--toolbar-pill-max-width);
    overflow: hidden;
  }

  .shell-view-pill {
    display: block;
    flex: 0 1 auto;
    min-width: min(var(--toolbar-pill-min-width), 100%);
    height: var(--control-height-sm);
    line-height: calc(var(--control-height-sm) - 2px);
    max-width: min(var(--toolbar-pill-max-width), 100%);
    padding: 0 var(--space-1-5);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    box-sizing: border-box;
  }

  .shell-view-pill-accent {
    border-color: transparent;
    background: var(--bg-selected);
    color: var(--accent-primary);
    font-family: var(--font-sans);
    font-weight: 600;
  }
</style>
