<script lang="ts">
  // 书签页折叠操作表单子组件：承接「添加已有仓库」「Init 新仓库」「新建文件夹」三个面板表单
  import { untrack } from 'svelte';
  import type { BookmarkFolder } from '$lib/ipc_m11';
  import type { BookmarksInitRepoInput } from './Bookmarks.types';

  interface BookmarksActionFormsProps {
    activePanel: 'none' | 'add' | 'init' | 'folder';
    idPrefix: string;
    sortedFolders: readonly BookmarkFolder[];
    mutating: boolean;
    initializing: boolean;
    onAddBookmark: (input: {
      name?: string;
      worktreePath: string;
      folderId?: string | null;
    }) => Promise<boolean>;
    onInitRepo: (input: BookmarksInitRepoInput) => Promise<boolean>;
    onCreateFolder: (name: string, parentId: string | null) => Promise<boolean>;
    onBrowseAddPath?: (currentPath: string) => Promise<string | null>;
    onBrowseInitPath?: (currentPath: string) => Promise<string | null>;
    onClosePanel: () => void;
  }

  let {
    activePanel,
    idPrefix,
    sortedFolders,
    mutating,
    initializing,
    onAddBookmark,
    onInitRepo,
    onCreateFolder,
    onBrowseAddPath = undefined,
    onBrowseInitPath = undefined,
    onClosePanel,
  }: BookmarksActionFormsProps = $props();

  let browsingAddPath = $state<boolean>(false);
  let browsingInitPath = $state<boolean>(false);

  // 添加已有仓库表单状态
  let addPath = $state<string>('');
  let addName = $state<string>('');
  let addFolderId = $state<string>('');

  // Init 新仓库表单状态
  let initPath = $state<string>('');
  let initDefaultBranch = $state<string>('main');
  let initBookmarkName = $state<string>('');
  let initFolderId = $state<string>('');
  let initAddToBookmarks = $state<boolean>(true);
  let initOpenAfter = $state<boolean>(true);

  // 新建文件夹表单状态
  let newFolderName = $state<string>('');
  let newFolderParentId = $state<string>('');

  const addPathInputId = $derived(`${idPrefix}-add-path`);
  const addNameInputId = $derived(`${idPrefix}-add-name`);
  const addFolderSelectId = $derived(`${idPrefix}-add-folder`);
  const initPathInputId = $derived(`${idPrefix}-init-path`);
  const initBranchInputId = $derived(`${idPrefix}-init-branch`);
  const initNameInputId = $derived(`${idPrefix}-init-name`);
  const initFolderSelectId = $derived(`${idPrefix}-init-folder`);
  const initAddBookmarkId = $derived(`${idPrefix}-init-add-bookmark`);
  const initOpenAfterId = $derived(`${idPrefix}-init-open-after`);
  const newFolderNameInputId = $derived(`${idPrefix}-new-folder-name`);
  const newFolderParentSelectId = $derived(`${idPrefix}-new-folder-parent`);

  function clearAddForm(): void {
    addPath = '';
    addName = '';
    addFolderId = '';
  }

  // 切离「添加已有仓库」面板时清空其未提交草稿，避免旧分组或路径残留
  let prevPanel: 'none' | 'add' | 'init' | 'folder' = untrack(() => activePanel);
  $effect(() => {
    const current = activePanel;
    if (prevPanel === 'add' && current !== 'add') {
      untrack(() => {
        clearAddForm();
      });
    }
    prevPanel = current;
  });

  function handleCancelPanel(): void {
    clearAddForm();
    onClosePanel();
  }

  async function handleBrowseAddPathClick(): Promise<void> {
    if (!onBrowseAddPath || mutating || browsingAddPath) {
      return;
    }
    browsingAddPath = true;
    try {
      const selected = await onBrowseAddPath(addPath);
      if (selected !== null) {
        addPath = selected;
      }
    } finally {
      browsingAddPath = false;
    }
  }

  async function handleBrowseInitPathClick(): Promise<void> {
    if (!onBrowseInitPath || initializing || browsingInitPath) {
      return;
    }
    browsingInitPath = true;
    try {
      const selected = await onBrowseInitPath(initPath);
      if (selected !== null) {
        initPath = selected;
      }
    } finally {
      browsingInitPath = false;
    }
  }

  async function handleAddBookmarkSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const ok = await onAddBookmark({
      name: addName,
      worktreePath: addPath,
      folderId: addFolderId.length > 0 ? addFolderId : null,
    });
    if (ok) {
      clearAddForm();
      onClosePanel();
    }
  }

  async function handleInitRepoSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const ok = await onInitRepo({
      targetPath: initPath,
      defaultBranch:
        initDefaultBranch.trim().length > 0 ? initDefaultBranch.trim() : null,
      bookmarkName:
        initBookmarkName.trim().length > 0 ? initBookmarkName.trim() : null,
      folderId: initFolderId.length > 0 ? initFolderId : null,
      addToBookmarks: initAddToBookmarks,
      openAfterInit: initOpenAfter,
    });
    if (ok) {
      initPath = '';
      initBookmarkName = '';
      onClosePanel();
    }
  }

  async function handleCreateFolderSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const ok = await onCreateFolder(
      newFolderName,
      newFolderParentId.length > 0 ? newFolderParentId : null,
    );
    if (ok) {
      newFolderName = '';
      newFolderParentId = '';
      onClosePanel();
    }
  }
</script>

{#if activePanel === 'add'}
  <form
    class="bm-panel-form"
    data-testid="bookmarks-add-form"
    onsubmit={handleAddBookmarkSubmit}
  >
    <div class="form-title">添加已有本地 Git 仓库</div>
    <div class="form-grid">
      <div class="form-field">
        <label class="form-label" for={addPathInputId}>本地仓库路径</label>
        <div class="path-input-row">
          <input
            id={addPathInputId}
            type="text"
            class="bm-input bm-input-mono"
            data-testid="bookmarks-add-path-input"
            placeholder="/path/to/local/repo"
            value={addPath}
            disabled={mutating}
            oninput={(event) => {
              addPath = event.currentTarget.value;
            }}
          />
          {#if onBrowseAddPath}
            <button
              type="button"
              class="bm-btn bm-btn-browse"
              data-testid="bookmarks-add-browse-btn"
              title="通过系统文件夹选择器选择已有本地 Git 仓库目录"
              disabled={mutating || browsingAddPath}
              onclick={() => void handleBrowseAddPathClick()}
            >
              {browsingAddPath ? '选择中…' : '浏览…'}
            </button>
          {/if}
        </div>
      </div>
      <div class="form-field">
        <label class="form-label" for={addNameInputId}>显示别名（可选）</label>
        <input
          id={addNameInputId}
          type="text"
          class="bm-input"
          data-testid="bookmarks-add-name-input"
          placeholder="留空时自动取目录名"
          value={addName}
          disabled={mutating}
          oninput={(event) => {
            addName = event.currentTarget.value;
          }}
        />
      </div>
      <div class="form-field">
        <label class="form-label" for={addFolderSelectId}>归属文件夹</label>
        <select
          id={addFolderSelectId}
          class="bm-select"
          data-testid="bookmarks-add-folder-select"
          value={addFolderId}
          disabled={mutating}
          onchange={(event) => {
            addFolderId = event.currentTarget.value;
          }}
        >
          <option value="">未分组</option>
          {#each sortedFolders as folder (folder.id)}
            <option value={folder.id}>{folder.name}</option>
          {/each}
        </select>
      </div>
    </div>
    <div class="form-footer">
      <button type="button" class="bm-btn" onclick={handleCancelPanel}>
        取消
      </button>
      <button
        type="submit"
        class="bm-btn bm-btn-primary"
        data-testid="bookmarks-add-submit"
        disabled={mutating || addPath.trim().length === 0}
      >
        {mutating ? '校验并添加中…' : '确认添加'}
      </button>
    </div>
  </form>
{:else if activePanel === 'init'}
  <form
    class="bm-panel-form"
    data-testid="bookmarks-init-form"
    onsubmit={handleInitRepoSubmit}
  >
    <div class="form-title">初始化新的本地 Git 仓库 (git init)</div>
    <div class="form-grid">
      <div class="form-field">
        <label class="form-label" for={initPathInputId}>目标目录路径</label>
        <div class="path-input-row">
          <input
            id={initPathInputId}
            type="text"
            class="bm-input bm-input-mono"
            data-testid="bookmarks-init-path-input"
            placeholder="/path/to/new-repo"
            value={initPath}
            disabled={initializing}
            oninput={(event) => {
              initPath = event.currentTarget.value;
            }}
          />
          {#if onBrowseInitPath}
            <button
              type="button"
              class="bm-btn bm-btn-browse"
              data-testid="bookmarks-init-browse-btn"
              title="通过系统文件夹选择器选择或新建初始化目录"
              disabled={initializing || browsingInitPath}
              onclick={() => void handleBrowseInitPathClick()}
            >
              {browsingInitPath ? '选择中…' : '浏览…'}
            </button>
          {/if}
        </div>
      </div>
      <div class="form-field">
        <label class="form-label" for={initBranchInputId}>默认分支名（可选）</label>
        <input
          id={initBranchInputId}
          type="text"
          class="bm-input bm-input-mono"
          data-testid="bookmarks-init-branch-input"
          placeholder="main"
          value={initDefaultBranch}
          disabled={initializing}
          oninput={(event) => {
            initDefaultBranch = event.currentTarget.value;
          }}
        />
      </div>
      <div class="form-field">
        <label class="form-label" for={initNameInputId}>书签名称（可选）</label>
        <input
          id={initNameInputId}
          type="text"
          class="bm-input"
          data-testid="bookmarks-init-name-input"
          placeholder="留空时自动取目录名"
          value={initBookmarkName}
          disabled={initializing}
          oninput={(event) => {
            initBookmarkName = event.currentTarget.value;
          }}
        />
      </div>
      <div class="form-field">
        <label class="form-label" for={initFolderSelectId}>归属文件夹</label>
        <select
          id={initFolderSelectId}
          class="bm-select"
          data-testid="bookmarks-init-folder-select"
          value={initFolderId}
          disabled={initializing || !initAddToBookmarks}
          onchange={(event) => {
            initFolderId = event.currentTarget.value;
          }}
        >
          <option value="">未分组</option>
          {#each sortedFolders as folder (folder.id)}
            <option value={folder.id}>{folder.name}</option>
          {/each}
        </select>
      </div>
    </div>

    <div class="form-checks">
      <label class="check-label" for={initAddBookmarkId}>
        <input
          id={initAddBookmarkId}
          type="checkbox"
          data-testid="bookmarks-init-add-bookmark-checkbox"
          checked={initAddToBookmarks}
          disabled={initializing}
          onchange={(event) => {
            initAddToBookmarks = event.currentTarget.checked;
          }}
        />
        <span>初始化成功后登记到书签</span>
      </label>
      <label class="check-label" for={initOpenAfterId}>
        <input
          id={initOpenAfterId}
          type="checkbox"
          data-testid="bookmarks-init-open-after-checkbox"
          checked={initOpenAfter}
          disabled={initializing}
          onchange={(event) => {
            initOpenAfter = event.currentTarget.checked;
          }}
        />
        <span>初始化成功后立即打开仓库窗口</span>
      </label>
    </div>

    <div class="form-footer">
      <button type="button" class="bm-btn" onclick={handleCancelPanel}>
        取消
      </button>
      <button
        type="submit"
        class="bm-btn bm-btn-primary"
        data-testid="bookmarks-init-submit"
        disabled={initializing || initPath.trim().length === 0}
      >
        {initializing ? '初始化中…' : '初始化仓库'}
      </button>
    </div>
  </form>
{:else if activePanel === 'folder'}
  <form
    class="bm-panel-form"
    data-testid="bookmarks-folder-form"
    onsubmit={handleCreateFolderSubmit}
  >
    <div class="form-title">新建书签文件夹</div>
    <div class="form-grid">
      <div class="form-field">
        <label class="form-label" for={newFolderNameInputId}>文件夹名称</label>
        <input
          id={newFolderNameInputId}
          type="text"
          class="bm-input"
          data-testid="bookmarks-folder-name-input"
          placeholder="例如：工作项目 / 开源仓库"
          value={newFolderName}
          disabled={mutating}
          oninput={(event) => {
            newFolderName = event.currentTarget.value;
          }}
        />
      </div>
      <div class="form-field">
        <label class="form-label" for={newFolderParentSelectId}>父文件夹（可选）</label>
        <select
          id={newFolderParentSelectId}
          class="bm-select"
          data-testid="bookmarks-folder-parent-select"
          value={newFolderParentId}
          disabled={mutating}
          onchange={(event) => {
            newFolderParentId = event.currentTarget.value;
          }}
        >
          <option value="">顶层分组</option>
          {#each sortedFolders as folder (folder.id)}
            <option value={folder.id}>{folder.name}</option>
          {/each}
        </select>
      </div>
    </div>
    <div class="form-footer">
      <button type="button" class="bm-btn" onclick={handleCancelPanel}>
        取消
      </button>
      <button
        type="submit"
        class="bm-btn bm-btn-primary"
        data-testid="bookmarks-folder-submit"
        disabled={mutating || newFolderName.trim().length === 0}
      >
        创建文件夹
      </button>
    </div>
  </form>
{/if}

<style>
  .bm-panel-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-3);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
  }

  .form-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .form-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(14rem, 1fr));
    gap: var(--space-2);
  }

  .form-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .path-input-row {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .path-input-row .bm-input {
    flex: 1;
    min-width: 0;
  }

  .bm-btn-browse {
    flex-shrink: 0;
  }

  .form-label {
    font-size: var(--font-size-xs);
    font-weight: 500;
    color: var(--text-secondary);
  }

  .form-checks {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-3);
  }

  .check-label {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    cursor: pointer;
  }

  .form-footer {
    display: flex;
    justify-content: flex-end;
    gap: var(--space-2);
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

  .bm-input-mono {
    font-family: var(--font-mono);
  }

  .bm-input:focus,
  .bm-select:focus {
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
</style>
