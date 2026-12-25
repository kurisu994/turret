<script lang="ts">
  // 书签分组树与未分组列表主区子组件：承载行内编辑状态与文件夹/书签列表编排
  import type { BookmarkEntry, BookmarkFolder } from '$lib/ipc_m11';
  import BookmarkFolderGroup from './BookmarkFolderGroup.svelte';
  import BookmarkRow from './BookmarkRow.svelte';
  import type {
    BookmarksGroupedView,
    RepoOpenWindowStatus,
  } from './Bookmarks.types';

  interface BookmarkTreeSectionProps {
    groupedView: BookmarksGroupedView;
    sortedFolders: readonly BookmarkFolder[];
    openingPath: string | null;
    refreshingSummaries: boolean;
    mutating: boolean;
    getBookmarkOpenStatus: (entry: BookmarkEntry) => RepoOpenWindowStatus;
    onToggleFolderCollapsed: (folderId: string) => void;
    onRenameFolder: (folderId: string, name: string) => Promise<boolean>;
    onRemoveFolder: (folderId: string) => void;
    onOpenRepo: (worktreePath: string) => void;
    onRefreshBookmark: (bookmarkId: string) => void;
    onPinBookmark: (bookmarkId: string) => void;
    onUpdateBookmark: (input: {
      bookmarkId: string;
      name: string;
      folderId: string | null;
    }) => Promise<boolean>;
    onRemoveBookmark: (bookmarkId: string) => void;
  }

  let {
    groupedView,
    sortedFolders,
    openingPath,
    refreshingSummaries,
    mutating,
    getBookmarkOpenStatus,
    onToggleFolderCollapsed,
    onRenameFolder,
    onRemoveFolder,
    onOpenRepo,
    onRefreshBookmark,
    onPinBookmark,
    onUpdateBookmark,
    onRemoveBookmark,
  }: BookmarkTreeSectionProps = $props();

  // 行内编辑文件夹状态
  let editingFolderId = $state<string | null>(null);
  let editingFolderName = $state<string>('');

  // 行内编辑书签状态（重命名 + 移动文件夹）
  let editingBookmarkId = $state<string | null>(null);
  let editingBookmarkName = $state<string>('');
  let editingBookmarkFolderId = $state<string>('');

  function startEditFolder(folder: BookmarkFolder): void {
    editingFolderId = folder.id;
    editingFolderName = folder.name;
  }

  function cancelEditFolder(): void {
    editingFolderId = null;
    editingFolderName = '';
  }

  async function handleSaveFolderRename(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (editingFolderId === null) {
      return;
    }
    const ok = await onRenameFolder(editingFolderId, editingFolderName);
    if (ok) {
      cancelEditFolder();
    }
  }

  function startEditBookmark(entry: BookmarkEntry): void {
    editingBookmarkId = entry.id;
    editingBookmarkName = entry.name;
    editingBookmarkFolderId = entry.folderId ?? '';
  }

  function cancelEditBookmark(): void {
    editingBookmarkId = null;
    editingBookmarkName = '';
    editingBookmarkFolderId = '';
  }

  async function handleSaveBookmarkEdit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (editingBookmarkId === null) {
      return;
    }
    const ok = await onUpdateBookmark({
      bookmarkId: editingBookmarkId,
      name: editingBookmarkName,
      folderId:
        editingBookmarkFolderId.length > 0 ? editingBookmarkFolderId : null,
    });
    if (ok) {
      cancelEditBookmark();
    }
  }
</script>

<section
  class="bookmarks-section"
  data-testid="bookmarks-folders-section"
  aria-label="书签与文件夹分组"
>
  <div class="section-heading">书签列表</div>

  {#if groupedView.folders.length === 0 && groupedView.ungrouped.length === 0}
    <p class="empty-hint" data-testid="bookmarks-empty-state">
      暂无匹配的仓库书签；可点击上方「添加已有仓库」「Init 新仓库」或「Clone 仓库」开始管理。
    </p>
  {:else}
    {#each groupedView.folders as group (group.folder.id)}
      <BookmarkFolderGroup
        {group}
        {sortedFolders}
        isEditingFolder={editingFolderId === group.folder.id}
        {editingFolderName}
        {editingBookmarkId}
        {editingBookmarkName}
        {editingBookmarkFolderId}
        {openingPath}
        {refreshingSummaries}
        {mutating}
        {getBookmarkOpenStatus}
        onToggleCollapsed={onToggleFolderCollapsed}
        onStartEditFolder={startEditFolder}
        onCancelEditFolder={cancelEditFolder}
        onEditingFolderNameChange={(value) => {
          editingFolderName = value;
        }}
        onSaveFolderRename={handleSaveFolderRename}
        onRemoveFolder={onRemoveFolder}
        {onOpenRepo}
        {onRefreshBookmark}
        {onPinBookmark}
        onStartEditBookmark={startEditBookmark}
        onCancelEditBookmark={cancelEditBookmark}
        onEditingBookmarkNameChange={(value) => {
          editingBookmarkName = value;
        }}
        onEditingBookmarkFolderIdChange={(value) => {
          editingBookmarkFolderId = value;
        }}
        onSaveBookmarkEdit={handleSaveBookmarkEdit}
        {onRemoveBookmark}
      />
    {/each}

    {#if groupedView.ungrouped.length > 0}
      <div class="ungrouped-block" data-testid="bookmarks-ungrouped-section">
        {#if groupedView.folders.length > 0}
          <div class="sub-heading">未分组书签</div>
        {/if}
        <ul class="bookmark-list" data-testid="bookmarks-ungrouped-list">
          {#each groupedView.ungrouped as entry (entry.id)}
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
              onStartEdit={startEditBookmark}
              onCancelEdit={cancelEditBookmark}
              onEditingNameChange={(value) => {
                editingBookmarkName = value;
              }}
              onEditingFolderIdChange={(value) => {
                editingBookmarkFolderId = value;
              }}
              onSaveEdit={handleSaveBookmarkEdit}
              onRemove={onRemoveBookmark}
            />
          {/each}
        </ul>
      </div>
    {/if}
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

  .sub-heading {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
    margin-bottom: var(--space-1);
  }

  .bookmark-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .empty-hint {
    margin: 0;
    padding: var(--space-2);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
