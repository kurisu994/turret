<script lang="ts">
  // 单条仓库书签展示与行内编辑子组件：直接渲染 <li> 保持原列表语义与 DOM 层级
  import type { BookmarkEntry, BookmarkFolder } from '$lib/ipc_m11';
  import {
    formatHeadRefLabel,
    formatLastFetchTime,
    formatSyncDeltaSummary,
  } from './Bookmarks.helpers';
  import type { RepoOpenWindowStatus } from './Bookmarks.types';

  interface BookmarkRowProps {
    entry: BookmarkEntry;
    openStatus: RepoOpenWindowStatus;
    sortedFolders: readonly BookmarkFolder[];
    isEditing: boolean;
    editingName: string;
    editingFolderId: string;
    openingPath: string | null;
    refreshingSummaries: boolean;
    mutating: boolean;
    onOpen: (worktreePath: string) => void;
    onRefresh: (bookmarkId: string) => void;
    onPin: (bookmarkId: string) => void;
    onStartEdit: (entry: BookmarkEntry) => void;
    onCancelEdit: () => void;
    onEditingNameChange: (value: string) => void;
    onEditingFolderIdChange: (value: string) => void;
    onSaveEdit: (event: SubmitEvent) => void;
    onRemove: (bookmarkId: string) => void;
  }

  let {
    entry,
    openStatus,
    sortedFolders,
    isEditing,
    editingName,
    editingFolderId,
    openingPath,
    refreshingSummaries,
    mutating,
    onOpen,
    onRefresh,
    onPin,
    onStartEdit,
    onCancelEdit,
    onEditingNameChange,
    onEditingFolderIdChange,
    onSaveEdit,
    onRemove,
  }: BookmarkRowProps = $props();

  const delta = $derived(formatSyncDeltaSummary(entry.summary));
  const branchLabel = $derived<string | null>(
    entry.summary ? formatHeadRefLabel(entry.summary.headRef) : null,
  );
  const fetchLabel = $derived<string>(
    entry.summary
      ? formatLastFetchTime(entry.summary.lastFetchTimestampMs)
      : '摘要不可用',
  );
</script>

<li
  class="bookmark-item"
  data-testid={`bookmark-item-${entry.id}`}
  data-bookmark-id={entry.id}
  data-open={openStatus.isOpen ? 'true' : 'false'}
  data-dirty={entry.summary?.dirty ? 'true' : 'false'}
>
  {#if isEditing}
    <form
      class="inline-edit-form"
      data-testid={`bookmark-edit-form-${entry.id}`}
      onsubmit={onSaveEdit}
    >
      <input
        type="text"
        class="bm-input"
        aria-label="书签显示名称"
        data-testid={`bookmark-edit-name-${entry.id}`}
        value={editingName}
        oninput={(event) => onEditingNameChange(event.currentTarget.value)}
      />
      <select
        class="bm-select"
        aria-label="所属书签文件夹"
        data-testid={`bookmark-edit-folder-${entry.id}`}
        value={editingFolderId}
        onchange={(event) => onEditingFolderIdChange(event.currentTarget.value)}
      >
        <option value="">未分组</option>
        {#each sortedFolders as folder (folder.id)}
          <option value={folder.id}>{folder.name}</option>
        {/each}
      </select>
      <button
        type="submit"
        class="bm-btn bm-btn-primary bm-btn-compact"
        data-testid={`bookmark-edit-save-${entry.id}`}
        disabled={mutating || editingName.trim().length === 0}
      >
        保存
      </button>
      <button
        type="button"
        class="bm-btn bm-btn-compact"
        data-testid={`bookmark-edit-cancel-${entry.id}`}
        onclick={onCancelEdit}
      >
        取消
      </button>
    </form>
  {:else}
    <div class="bookmark-row">
      <button
        type="button"
        class={[
          'bookmark-open-btn',
          openStatus.isOpen && 'bookmark-open-btn-active',
        ]}
        data-testid={`bookmark-open-${entry.id}`}
        disabled={openingPath === entry.worktreePath}
        onclick={() => onOpen(entry.worktreePath)}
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
            <path d="M3.5 2.5h9v11l-4.5-2.8-4.5 2.8z" />
          </svg>
        </span>
        <span class="bookmark-main">
          <span class="bookmark-title-line">
            <span class="bookmark-name">{entry.name}</span>
            {#if openStatus.isOpen}
              <span
                class="bm-badge bm-badge-open"
                data-testid={`bookmark-open-badge-${entry.id}`}
                title={openStatus.windowLabel
                  ? `已在窗口 ${openStatus.windowLabel} 打开，点击聚焦原窗`
                  : '已在窗口中打开，点击聚焦原窗'}
              >
                已打开 · 聚焦窗口
              </span>
            {/if}
            {#if branchLabel}
              <span
                class="bm-badge bm-badge-branch"
                data-testid={`bookmark-branch-${entry.id}`}
              >
                {branchLabel}
              </span>
            {:else}
              <span
                class="bm-badge bm-badge-warning"
                data-testid={`bookmark-unavailable-${entry.id}`}
              >
                仓库不可访问
              </span>
            {/if}
            {#if entry.summary?.dirty}
              <span
                class="bm-badge bm-badge-dirty"
                data-testid={`bookmark-dirty-${entry.id}`}
                title="存在未提交的工作区或暂存区变更"
              >
                未提交变更
              </span>
            {/if}
          </span>

          <span class="bookmark-meta-line">
            <span class="bookmark-path" title={entry.worktreePath}>
              {entry.worktreePath}
            </span>
            {#if entry.summary}
              <span class="bookmark-summary-strip" aria-label={delta.ariaLabel}>
                {#if delta.ahead > 0}
                  <span
                    class="delta-ahead"
                    data-testid={`bookmark-ahead-${entry.id}`}
                  >
                    ↑{delta.ahead}
                  </span>
                {/if}
                {#if delta.behind > 0}
                  <span
                    class="delta-behind"
                    data-testid={`bookmark-behind-${entry.id}`}
                  >
                    ↓{delta.behind}
                  </span>
                {/if}
                {#if delta.diverged}
                  <span
                    class="bm-badge bm-badge-diverged"
                    data-testid={`bookmark-diverged-${entry.id}`}
                  >
                    分叉
                  </span>
                {/if}
                <span
                  class="fetch-time"
                  data-testid={`bookmark-fetch-time-${entry.id}`}
                >
                  {fetchLabel}
                </span>
              </span>
            {/if}
          </span>
        </span>
      </button>

      <div
        class="bookmark-actions"
        role="group"
        aria-label={`书签 ${entry.name} 操作`}
      >
        <button
          type="button"
          class="bm-btn bm-btn-compact"
          data-testid={`bookmark-refresh-${entry.id}`}
          title="刷新该仓库的分支、差值与脏状态"
          disabled={refreshingSummaries}
          onclick={() => onRefresh(entry.id)}
        >
          刷新
        </button>
        <button
          type="button"
          class="bm-btn bm-btn-compact"
          data-testid={`bookmark-pin-${entry.id}`}
          title="将此书签置顶"
          disabled={mutating}
          onclick={() => onPin(entry.id)}
        >
          置顶
        </button>
        <button
          type="button"
          class="bm-btn bm-btn-compact"
          data-testid={`bookmark-edit-${entry.id}`}
          title="重命名或移动所属文件夹"
          disabled={mutating}
          onclick={() => onStartEdit(entry)}
        >
          编辑
        </button>
        <button
          type="button"
          class="bm-btn bm-btn-danger bm-btn-compact"
          data-testid={`bookmark-remove-${entry.id}`}
          title="从书签列表移除（不删除磁盘文件）"
          disabled={mutating}
          onclick={() => onRemove(entry.id)}
        >
          移除
        </button>
      </div>
    </div>
  {/if}
</li>

<style>
  .bookmark-item {
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
  }

  .bookmark-row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding-inline-end: var(--space-2);
  }

  .bookmark-open-btn {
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

  .bookmark-open-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .bookmark-open-btn:focus-visible {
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

  .bookmark-summary-strip {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
    font-size: var(--font-size-xs);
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

  .bm-badge-branch {
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    color: var(--text-secondary);
    font-family: var(--font-mono);
  }

  .bm-badge-dirty {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .bm-badge-warning {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .bm-badge-diverged {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .delta-ahead {
    font-family: var(--font-mono);
    color: var(--diff-add-text);
    font-weight: 600;
  }

  .delta-behind {
    font-family: var(--font-mono);
    color: var(--diff-del-text);
    font-weight: 600;
  }

  .fetch-time {
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }

  .bookmark-actions {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .inline-edit-form {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-2);
  }

  .bm-input,
  .bm-select {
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

  .bm-input:focus,
  .bm-select:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .inline-edit-form .bm-input,
  .inline-edit-form .bm-select {
    flex: 1;
    min-width: 8rem;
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

  .bm-btn-danger {
    color: var(--status-error-text);
    border-color: var(--border-subtle);
  }

  .bm-btn-danger:hover:not(:disabled) {
    background: var(--status-error-bg);
    border-color: var(--status-error-text);
  }

  .bm-btn-compact {
    padding: var(--space-half) var(--space-2);
  }
</style>
