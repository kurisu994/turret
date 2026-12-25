<script lang="ts">
  // 书签页顶栏、筛选搜索框与反馈横幅子组件：无外层包裹元素，直接作为 .bookmarks-root 的 Flex 子项渲染
  import type { CommandError } from '$lib/ipc';

  interface BookmarksHeaderBarProps {
    bookmarkCount: number;
    recentCount: number;
    activePanel: 'none' | 'add' | 'init' | 'folder';
    loading: boolean;
    refreshingSummaries: boolean;
    filterInputId: string;
    filterQuery: string;
    lastError: CommandError | null;
    lastNotice: string | null;
    onTogglePanel: (panel: 'add' | 'init' | 'folder') => void;
    onRequestClone: () => void;
    onRefreshSummaries: () => void;
    onFilterQueryChange: (value: string) => void;
    onClearFeedback: () => void;
  }

  let {
    bookmarkCount,
    recentCount,
    activePanel,
    loading,
    refreshingSummaries,
    filterInputId,
    filterQuery,
    lastError,
    lastNotice,
    onTogglePanel,
    onRequestClone,
    onRefreshSummaries,
    onFilterQueryChange,
    onClearFeedback,
  }: BookmarksHeaderBarProps = $props();
</script>

<header class="bookmarks-header">
  <div class="header-heading">
    <h2 class="bookmarks-title">Bookmarks</h2>
    <span class="bookmarks-counts" data-testid="bookmarks-counts">
      {bookmarkCount} 个书签 · {recentCount} 个最近仓库
    </span>
  </div>

  <div class="header-actions" role="toolbar" aria-label="仓库书签操作">
    <button
      type="button"
      class={['bm-btn', activePanel === 'add' && 'bm-btn-active']}
      data-testid="bookmarks-toggle-add-btn"
      onclick={() => onTogglePanel('add')}
    >
      添加已有仓库
    </button>
    <button
      type="button"
      class={['bm-btn', activePanel === 'init' && 'bm-btn-active']}
      data-testid="bookmarks-toggle-init-btn"
      onclick={() => onTogglePanel('init')}
    >
      Init 新仓库
    </button>
    <button
      type="button"
      class="bm-btn bm-btn-primary"
      data-testid="bookmarks-clone-btn"
      onclick={onRequestClone}
    >
      Clone 仓库
    </button>
    <button
      type="button"
      class={['bm-btn', activePanel === 'folder' && 'bm-btn-active']}
      data-testid="bookmarks-toggle-folder-btn"
      onclick={() => onTogglePanel('folder')}
    >
      新建文件夹
    </button>
    <button
      type="button"
      class="bm-btn"
      data-testid="bookmarks-refresh-btn"
      disabled={loading || refreshingSummaries}
      onclick={onRefreshSummaries}
    >
      {refreshingSummaries || loading ? '刷新中…' : '刷新差值'}
    </button>
  </div>
</header>

<div class="bookmarks-search-bar">
  <label class="sr-only" for={filterInputId}>筛选书签与最近仓库</label>
  <input
    id={filterInputId}
    type="text"
    class="bm-input"
    data-testid="bookmarks-filter-input"
    placeholder="筛选书签名称、路径或当前分支…"
    value={filterQuery}
    oninput={(event) => onFilterQueryChange(event.currentTarget.value)}
  />
</div>

{#if lastError}
  <div
    class="bm-banner bm-banner-error"
    role="alert"
    data-testid="bookmarks-error-banner"
    data-error-code={lastError.code}
  >
    <span>[{lastError.code}] {lastError.message}</span>
    <button
      type="button"
      class="bm-btn bm-btn-compact"
      data-testid="bookmarks-error-dismiss"
      onclick={onClearFeedback}
    >
      关闭
    </button>
  </div>
{/if}

{#if lastNotice}
  <div
    class="bm-banner bm-banner-notice"
    role="status"
    data-testid="bookmarks-notice-banner"
  >
    <span>{lastNotice}</span>
    <button
      type="button"
      class="bm-btn bm-btn-compact"
      onclick={onClearFeedback}
    >
      关闭
    </button>
  </div>
{/if}

<style>
  .bookmarks-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding-bottom: var(--space-2);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .header-heading {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
  }

  .bookmarks-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .bookmarks-counts {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .header-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .bookmarks-search-bar {
    display: flex;
    align-items: center;
  }

  .sr-only {
    position: absolute;
    width: var(--space-hairline);
    height: var(--space-hairline);
    padding: 0;
    margin: 0;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
    border: 0;
  }

  .bm-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
  }

  .bm-banner-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .bm-banner-notice {
    background: var(--bg-selected);
    color: var(--text-primary);
  }

  .bm-input {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
  }

  .bm-input:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .bm-btn {
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .bm-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .bm-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .bm-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .bm-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .bm-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }

  .bm-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .bm-btn-compact {
    padding: var(--space-half) var(--space-2);
  }
</style>
