<script lang="ts">
  // 最近打开仓库区块子组件：支持直接聚焦/打开仓库以及一键加入书签
  import type { RecentRepoEntry } from '$lib/ipc_m11';
  import { formatLastOpenedTime } from './Bookmarks.helpers';
  import type { RepoOpenWindowStatus } from './Bookmarks.types';

  interface BookmarkRecentListProps {
    recents: readonly RecentRepoEntry[];
    openingPath: string | null;
    mutating: boolean;
    getRecentOpenStatus: (recent: RecentRepoEntry) => RepoOpenWindowStatus;
    isRecentBookmarked: (recent: RecentRepoEntry) => boolean;
    onOpenRepo: (worktreePath: string) => void;
    onAddRecentToBookmarks: (recent: RecentRepoEntry) => void;
  }

  let {
    recents,
    openingPath,
    mutating,
    getRecentOpenStatus,
    isRecentBookmarked,
    onOpenRepo,
    onAddRecentToBookmarks,
  }: BookmarkRecentListProps = $props();

  const recentItems = $derived(
    recents.map((recent, index) => ({
      recent,
      index,
      openStatus: getRecentOpenStatus(recent),
      alreadyBookmarked: isRecentBookmarked(recent),
    })),
  );
</script>

<section
  class="bookmarks-section"
  data-testid="bookmarks-recents-section"
  aria-label="最近打开仓库"
>
  <div class="section-heading">最近打开仓库</div>

  {#if recentItems.length === 0}
    <p class="empty-hint" data-testid="bookmarks-recents-empty">
      暂无最近打开记录。
    </p>
  {:else}
    <ul class="recent-list" data-testid="bookmarks-recents-list">
      {#each recentItems as item (`${item.recent.canonicalGitDirPath}:${item.index}`)}
        <li
          class="recent-item"
          data-testid={`recent-repo-item-${item.index}`}
          data-open={item.openStatus.isOpen ? 'true' : 'false'}
        >
          <button
            type="button"
            class={[
              'recent-open-btn',
              item.openStatus.isOpen && 'bookmark-open-btn-active',
            ]}
            data-testid={`recent-repo-open-${item.index}`}
            disabled={openingPath === item.recent.worktreePath}
            onclick={() => onOpenRepo(item.recent.worktreePath)}
          >
            <span class="bookmark-icon" aria-hidden="true">
              <svg
                width="14"
                height="14"
                viewBox="0 0 16 16"
                fill="none"
                stroke="currentColor"
                stroke-width="1.5"
                stroke-linecap="round"
                stroke-linejoin="round"
              >
                <circle cx="8" cy="8" r="5.5" />
                <path d="M8 5v3.2l2.2 1.3" />
              </svg>
            </span>
            <span class="bookmark-main">
              <span class="bookmark-title-line">
                <span class="bookmark-name">{item.recent.displayName}</span>
                {#if item.openStatus.isOpen}
                  <span
                    class="bm-badge bm-badge-open"
                    data-testid={`recent-open-badge-${item.index}`}
                  >
                    已打开 · 聚焦窗口
                  </span>
                {/if}
              </span>
              <span class="bookmark-meta-line">
                <span class="bookmark-path" title={item.recent.worktreePath}>
                  {item.recent.worktreePath}
                </span>
                <span class="fetch-time">
                  {formatLastOpenedTime(item.recent.lastOpenedAtMs)}
                </span>
              </span>
            </span>
          </button>

          {#if !item.alreadyBookmarked}
            <button
              type="button"
              class="bm-btn bm-btn-compact"
              data-testid={`recent-add-bookmark-${item.index}`}
              disabled={mutating}
              onclick={() => onAddRecentToBookmarks(item.recent)}
            >
              加入书签
            </button>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
</section>

<style>
  .bookmarks-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .section-heading {
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
    text-transform: uppercase;
    color: var(--text-muted);
  }

  .recent-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .recent-item {
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding-inline-end: var(--space-2);
  }

  .recent-open-btn {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    flex: 1;
    min-width: 0;
    padding: var(--space-2);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    text-align: left;
    cursor: pointer;
  }

  .recent-open-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .recent-open-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .bookmark-open-btn-active {
    background: var(--bg-selected);
  }

  .bookmark-icon {
    flex-shrink: 0;
    margin-top: var(--space-half);
    color: var(--text-secondary);
  }

  .bookmark-main {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    flex: 1;
    min-width: 0;
  }

  .bookmark-title-line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .bookmark-name {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .bookmark-meta-line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .bookmark-path {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .bm-badge {
    display: inline-flex;
    align-items: center;
    padding: var(--space-hairline) var(--space-1);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 500;
    white-space: nowrap;
  }

  .bm-badge-open {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .fetch-time {
    color: var(--text-muted);
    font-size: var(--font-size-xs);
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

  .bm-btn-compact {
    padding: var(--space-half) var(--space-2);
  }

  .empty-hint {
    margin: 0;
    padding: var(--space-2);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
