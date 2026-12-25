<script lang="ts">
  // 单个书签文件夹分组视图：包含折叠头部、行内重命名表单、操作按钮与子书签列表
  import type { BookmarkEntry, BookmarkFolder } from '$lib/ipc_m11';
  import BookmarkRow from './BookmarkRow.svelte';
  import type {
    BookmarkFolderTreeGroup,
    RepoOpenWindowStatus,
  } from './Bookmarks.types';

  interface BookmarkFolderGroupProps {
    group: BookmarkFolderTreeGroup;
    sortedFolders: readonly BookmarkFolder[];
    isEditingFolder: boolean;
    editingFolderName: string;
    editingBookmarkId: string | null;
    editingBookmarkName: string;
    editingBookmarkFolderId: string;
    openingPath: string | null;
    refreshingSummaries: boolean;
    mutating: boolean;
    getBookmarkOpenStatus: (entry: BookmarkEntry) => RepoOpenWindowStatus;
    onToggleCollapsed: (folderId: string) => void;
    onStartEditFolder: (folder: BookmarkFolder) => void;
    onCancelEditFolder: () => void;
    onEditingFolderNameChange: (value: string) => void;
    onSaveFolderRename: (event: SubmitEvent) => void;
    onRemoveFolder: (folderId: string) => void;
    onOpenRepo: (worktreePath: string) => void;
    onRefreshBookmark: (bookmarkId: string) => void;
    onPinBookmark: (bookmarkId: string) => void;
    onStartEditBookmark: (entry: BookmarkEntry) => void;
    onCancelEditBookmark: () => void;
    onEditingBookmarkNameChange: (value: string) => void;
    onEditingBookmarkFolderIdChange: (value: string) => void;
    onSaveBookmarkEdit: (event: SubmitEvent) => void;
    onRemoveBookmark: (bookmarkId: string) => void;
  }

  let {
    group,
    sortedFolders,
    isEditingFolder,
    editingFolderName,
    editingBookmarkId,
    editingBookmarkName,
    editingBookmarkFolderId,
    openingPath,
    refreshingSummaries,
    mutating,
    getBookmarkOpenStatus,
    onToggleCollapsed,
    onStartEditFolder,
    onCancelEditFolder,
    onEditingFolderNameChange,
    onSaveFolderRename,
    onRemoveFolder,
    onOpenRepo,
    onRefreshBookmark,
    onPinBookmark,
    onStartEditBookmark,
    onCancelEditBookmark,
    onEditingBookmarkNameChange,
    onEditingBookmarkFolderIdChange,
    onSaveBookmarkEdit,
    onRemoveBookmark,
  }: BookmarkFolderGroupProps = $props();
</script>

<div
  class="folder-group"
  style={`--folder-depth: ${group.depth}`}
  data-testid={`bookmark-folder-${group.folder.id}`}
  data-folder-id={group.folder.id}
  data-collapsed={group.collapsed ? 'true' : 'false'}
>
  {#if isEditingFolder}
    <form
      class="inline-edit-form"
      data-testid={`bookmark-folder-rename-form-${group.folder.id}`}
      onsubmit={onSaveFolderRename}
    >
      <input
        type="text"
        class="bm-input"
        aria-label="重命名书签文件夹"
        data-testid={`bookmark-folder-rename-input-${group.folder.id}`}
        value={editingFolderName}
        oninput={(event) => onEditingFolderNameChange(event.currentTarget.value)}
      />
      <button
        type="submit"
        class="bm-btn bm-btn-primary bm-btn-compact"
        data-testid={`bookmark-folder-rename-save-${group.folder.id}`}
        disabled={mutating || editingFolderName.trim().length === 0}
      >
        保存
      </button>
      <button
        type="button"
        class="bm-btn bm-btn-compact"
        onclick={onCancelEditFolder}
      >
        取消
      </button>
    </form>
  {:else}
    <div class="folder-header">
      <button
        type="button"
        class="folder-toggle-btn"
        aria-expanded={!group.collapsed}
        data-testid={`bookmark-folder-toggle-${group.folder.id}`}
        onclick={() => onToggleCollapsed(group.folder.id)}
      >
        <svg
          class={['chevron-icon', !group.collapsed && 'chevron-icon-expanded']}
          width="12"
          height="12"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.6"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M6 4l4 4-4 4" />
        </svg>
        <svg
          class="folder-icon"
          width="13"
          height="13"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.4"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M2.5 4.5h4l1.2 1.5h5.8v6.5h-11z" />
        </svg>
        <span class="folder-name">{group.folder.name}</span>
        <span class="folder-count">{group.totalBookmarkCount}</span>
      </button>

      <div
        class="folder-actions"
        role="group"
        aria-label={`文件夹 ${group.folder.name} 操作`}
      >
        <button
          type="button"
          class="bm-btn bm-btn-compact"
          data-testid={`bookmark-folder-rename-${group.folder.id}`}
          disabled={mutating}
          onclick={() => onStartEditFolder(group.folder)}
        >
          重命名
        </button>
        <button
          type="button"
          class="bm-btn bm-btn-danger bm-btn-compact"
          data-testid={`bookmark-folder-remove-${group.folder.id}`}
          disabled={mutating}
          onclick={() => onRemoveFolder(group.folder.id)}
        >
          删除
        </button>
      </div>
    </div>
  {/if}

  {#if !group.collapsed}
    {#if group.bookmarks.length > 0}
      <ul
        class="bookmark-list"
        data-testid={`bookmark-folder-list-${group.folder.id}`}
      >
        {#each group.bookmarks as entry (entry.id)}
          <BookmarkRow
            {entry}
            openStatus={getBookmarkOpenStatus(entry)}
            {sortedFolders}
            isEditing={editingBookmarkId === entry.id}
            editingName={editingBookmarkName}
            editingFolderId={editingBookmarkFolderId}
            {openingPath}
            {refreshingSummaries}
            {mutating}
            onOpen={onOpenRepo}
            onRefresh={onRefreshBookmark}
            onPin={onPinBookmark}
            onStartEdit={onStartEditBookmark}
            onCancelEdit={onCancelEditBookmark}
            onEditingNameChange={onEditingBookmarkNameChange}
            onEditingFolderIdChange={onEditingBookmarkFolderIdChange}
            onSaveEdit={onSaveBookmarkEdit}
            onRemove={onRemoveBookmark}
          />
        {/each}
      </ul>
    {:else}
      <p class="folder-empty-hint">该文件夹内暂无直接书签</p>
    {/if}
  {/if}
</div>

<style>
  .folder-group {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding-inline-start: calc(var(--folder-depth, 0) * var(--space-3));
  }

  .folder-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .folder-toggle-btn {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    flex: 1;
    min-width: 0;
    padding: 0;
    border: none;
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 600;
    text-align: left;
    cursor: pointer;
  }

  .folder-toggle-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
    border-radius: var(--radius-sm);
  }

  .chevron-icon {
    flex-shrink: 0;
    color: var(--text-muted);
    transition: transform 0.12s ease;
  }

  .chevron-icon-expanded {
    transform: rotate(90deg);
  }

  .folder-icon {
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .folder-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .folder-count {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .folder-actions {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .bookmark-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .inline-edit-form {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-2);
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

  .inline-edit-form .bm-input {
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

  .folder-empty-hint {
    margin: 0;
    padding: var(--space-2);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
