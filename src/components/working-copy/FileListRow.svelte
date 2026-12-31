<script lang="ts">
  // Working Copy 文件列表单行组件：渲染树形目录行与文件行（含三态复选框、双状态列、重命名路径与冲突编辑器入口）
  import type { FileStatusEntry } from '$lib/ipc';
  import type {
    FileListViewMode,
    FileListVisibleDirRow,
    FileListVisibleFileRow,
    FileListVisibleRow,
  } from './fileListModel';
  import {
    getCheckboxActionLabel,
    getCheckboxAriaChecked,
    type RenderedFileListRow,
  } from './fileListViewModel';

  interface FileListRowProps {
    /** 当前待渲染的目录行或文件行视图模型 */
    row: RenderedFileListRow;
    /** 当前文件列表视图模式（tree / flat） */
    activeViewMode: FileListViewMode;
    /** 当前行是否为键盘 roving tabindex 聚焦目标 */
    isFocused: boolean;
    /** 是否配置了外部编辑器回调（用于决定是否渲染冲突行编辑器按钮） */
    showOpenInEditor: boolean;
    /** 外部编辑器按钮当前是否允许点击 */
    canOpenInEditor: boolean;
    /** 当前正在外部编辑器中打开的目标文件路径（用于展示加载态与防重入） */
    pendingEditorPath?: string | null;
    /** 点击目录行回调 */
    onSelectDir: (row: FileListVisibleDirRow) => void;
    /** 点击目录三态复选框触发目录级暂存/取消暂存回调 */
    onToggleDirStage?: (row: FileListVisibleDirRow) => void;
    /** 点击文件行回调 */
    onSelectFile: (row: FileListVisibleFileRow) => void;
    /** 点击三态复选框触发单文件暂存/撤暂存回调 */
    onToggleFileStage: (entry: FileStatusEntry) => void;
    /** 点击冲突文件外部编辑器按钮回调 */
    onOpenConflictInEditor: (repoPath: string) => void;
    /** 行级键盘事件回调 */
    onRowKeyDown: (event: KeyboardEvent, row: FileListVisibleRow) => void;
    /** 行获得焦点时同步 focusedRowId 回调 */
    onRowFocus: (rowId: string) => void;
    /** 文件行右键上下文菜单回调（拦截浏览器默认右键菜单并弹出自定义菜单） */
    onFileContextMenu?: (row: FileListVisibleFileRow, event: MouseEvent) => void;
  }

  let {
    row,
    activeViewMode,
    isFocused,
    showOpenInEditor,
    canOpenInEditor,
    pendingEditorPath = null,
    onSelectDir,
    onToggleDirStage,
    onSelectFile,
    onToggleFileStage,
    onOpenConflictInEditor,
    onRowKeyDown,
    onRowFocus,
    onFileContextMenu,
  }: FileListRowProps = $props();
</script>

{#if row.kind === 'dir'}
  <div
    class={[
      'file-row',
      'dir-row',
      isFocused && 'file-row-focused',
      row.rowPending && 'file-row-pending',
    ]}
    style={`--row-depth: ${row.depth}`}
    role="treeitem"
    aria-level={row.depth + 1}
    aria-expanded={row.expanded}
    aria-selected={false}
    tabindex={isFocused ? 0 : -1}
    data-testid="file-list-dir-row"
    data-row-id={row.id}
    data-dir-path={row.dirPath}
    data-checkbox-state={row.checkboxState}
    data-staged-count={row.stagedCount}
    data-file-count={row.fileCount}
    onclick={() => onSelectDir(row)}
    onkeydown={(event) => onRowKeyDown(event, row)}
    onfocus={() => onRowFocus(row.id)}
  >
    <span class="checkbox-slot">
      <button
        type="button"
        class={[
          'tri-checkbox',
          row.checkboxState === 'checked' && 'tri-checkbox-checked',
          row.checkboxState === 'indeterminate' && 'tri-checkbox-indeterminate',
        ]}
        role="checkbox"
        aria-checked={getCheckboxAriaChecked(row.checkboxState)}
        aria-label={row.checkboxActionLabel}
        tabindex={-1}
        disabled={!row.toggleEligibility.allowed || !onToggleDirStage}
        aria-disabled={!row.toggleEligibility.allowed || !onToggleDirStage ? 'true' : undefined}
        title={row.checkboxDisabledReason ?? row.checkboxActionLabel}
        data-testid="file-list-dir-checkbox"
        data-dir-path={row.dirPath}
        data-checkbox-state={row.checkboxState}
        data-indeterminate={row.checkboxState === 'indeterminate' ? 'true' : 'false'}
        onclick={(event) => {
          event.stopPropagation();
          onToggleDirStage?.(row);
        }}
        onkeydown={(event) => {
          if (event.key === ' ' || event.code === 'Space' || event.key === 'Enter') {
            event.stopPropagation();
          }
        }}
      >
        {#if row.rowPending}
          <span class="checkbox-pending-dot" aria-hidden="true"></span>
        {:else if row.checkboxState === 'checked'}
          <svg width="10" height="10" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M2.2 6.2l2.5 2.5 5.1-5.4" />
          </svg>
        {:else if row.checkboxState === 'indeterminate'}
          <svg width="10" height="10" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M2.5 6h7" />
          </svg>
        {/if}
      </button>
    </span>
    <span class="dir-chevron" aria-hidden="true">
      <svg class={['chevron-icon', row.expanded && 'chevron-icon-expanded']} width="12" height="12" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round">
        <path d="M6 4l4 4-4 4" />
      </svg>
    </span>
    <span class="dir-icon" aria-hidden="true">
      <svg width="13" height="13" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round">
        <path d="M2.5 4.5h4l1.2 1.5h5.8v6.5h-11z" />
      </svg>
    </span>
    <span class="dir-name" title={row.dirPath}>{row.name}</span>
    <span
      class={['dir-meta', row.stagedCount > 0 && 'dir-meta-staged']}
      data-testid="file-list-dir-counts"
      title={`目录内已暂存 ${row.stagedCount} / 共 ${row.fileCount} 个变更文件`}
    >
      {row.stagedCount}/{row.fileCount}
    </span>
    {#if row.conflictCount > 0}
      <span class="conflict-tag">冲突 {row.conflictCount}</span>
    {/if}
  </div>
{:else}
  <div
    class={[
      'file-row',
      row.isSelected && 'file-row-selected',
      row.conflicted && 'file-row-conflicted',
      row.rowPending && 'file-row-pending',
    ]}
    style={`--row-depth: ${row.depth}`}
    role="treeitem"
    aria-level={row.depth + 1}
    aria-selected={row.isSelected}
    tabindex={isFocused ? 0 : -1}
    data-testid="file-list-file-row"
    data-row-id={row.id}
    data-repo-path={row.repoPath}
    data-checkbox-state={row.checkboxState}
    data-index-status={row.entry.indexStatus}
    data-worktree-status={row.entry.worktreeStatus}
    data-conflicted={row.conflicted ? 'true' : 'false'}
    data-pending={row.rowPending ? 'true' : 'false'}
    onclick={() => onSelectFile(row)}
    oncontextmenu={(event) => {
      event.preventDefault();
      onFileContextMenu?.(row, event);
    }}
    onkeydown={(event) => onRowKeyDown(event, row)}
    onfocus={() => onRowFocus(row.id)}
  >
    <span class="checkbox-slot">
      <button
        type="button"
        class={[
          'tri-checkbox',
          row.checkboxState === 'checked' && 'tri-checkbox-checked',
          row.checkboxState === 'indeterminate' && 'tri-checkbox-indeterminate',
        ]}
        role="checkbox"
        aria-checked={getCheckboxAriaChecked(row.checkboxState)}
        aria-label={getCheckboxActionLabel(row.entry)}
        tabindex={-1}
        disabled={!row.toggleEligibility.allowed}
        aria-disabled={!row.toggleEligibility.allowed ? 'true' : undefined}
        title={row.checkboxDisabledReason ?? getCheckboxActionLabel(row.entry)}
        data-testid="file-list-checkbox"
        data-checkbox-path={row.repoPath}
        data-checkbox-state={row.checkboxState}
        data-indeterminate={row.checkboxState === 'indeterminate' ? 'true' : 'false'}
        onclick={(event) => {
          event.stopPropagation();
          onToggleFileStage(row.entry);
        }}
        onkeydown={(event) => {
          if (event.key === ' ' || event.code === 'Space') {
            event.stopPropagation();
          }
        }}
      >
        {#if row.rowPending}
          <span class="checkbox-pending-dot" aria-hidden="true"></span>
        {:else if row.checkboxState === 'checked'}
          <svg width="10" height="10" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M2.2 6.2l2.5 2.5 5.1-5.4" />
          </svg>
        {:else if row.checkboxState === 'indeterminate'}
          <svg width="10" height="10" viewBox="0 0 12 12" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M2.5 6h7" />
          </svg>
        {/if}
      </button>
    </span>

    <span
      class={[
        'status-cell',
        row.indexBadge.tone === 'neutral' && 'status-tone-neutral',
        row.indexBadge.tone === 'added' && 'status-tone-added',
        row.indexBadge.tone === 'modified' && 'status-tone-modified',
        row.indexBadge.tone === 'deleted' && 'status-tone-deleted',
        row.indexBadge.tone === 'renamed' && 'status-tone-renamed',
        row.indexBadge.tone === 'untracked' && 'status-tone-untracked',
        row.indexBadge.tone === 'conflicted' && 'status-tone-conflicted',
      ]}
      data-testid="file-status-index"
      data-status-tone={row.indexBadge.tone}
      title={`暂存区 (Index): ${row.indexBadge.label}`}
    >
      {row.indexBadge.code}
    </span>
    <span
      class={[
        'status-cell',
        row.worktreeBadge.tone === 'neutral' && 'status-tone-neutral',
        row.worktreeBadge.tone === 'added' && 'status-tone-added',
        row.worktreeBadge.tone === 'modified' && 'status-tone-modified',
        row.worktreeBadge.tone === 'deleted' && 'status-tone-deleted',
        row.worktreeBadge.tone === 'renamed' && 'status-tone-renamed',
        row.worktreeBadge.tone === 'untracked' && 'status-tone-untracked',
        row.worktreeBadge.tone === 'conflicted' && 'status-tone-conflicted',
      ]}
      data-testid="file-status-worktree"
      data-status-tone={row.worktreeBadge.tone}
      title={`工作区 (Worktree): ${row.worktreeBadge.label}`}
    >
      {row.worktreeBadge.code}
    </span>

    <span class="path-cell" title={row.displayLabel.fullDisplay}>
      {#if row.displayLabel.renameFrom !== null}
        <span class="rename-from" data-testid="file-rename-from">
          {row.displayLabel.renameFrom}
        </span>
        <span class="rename-arrow" aria-hidden="true">-&gt;</span>
        <span class="file-name">
          {activeViewMode === 'flat' ? row.displayPath : row.name}
        </span>
      {:else if activeViewMode === 'flat'}
        {#if row.displayLabel.directory.length > 0}
          <span class="flat-dir-prefix">{row.displayLabel.directory}/</span>
        {/if}
        <span class="file-name">{row.displayLabel.primary}</span>
      {:else}
        <span class="file-name">{row.name}</span>
      {/if}
    </span>

    {#if row.conflicted}
      <span class="conflict-tag" data-testid="file-conflict-badge">冲突</span>
      {#if showOpenInEditor}
        <button
          type="button"
          class="tool-btn row-editor-btn"
          tabindex={-1}
          disabled={!canOpenInEditor || row.rowPending}
          aria-disabled={!canOpenInEditor || row.rowPending ? 'true' : undefined}
          data-testid="file-list-open-editor"
          data-editor-path={row.repoPath}
          title={
            pendingEditorPath === row.repoPath
              ? `正在外部编辑器中打开 ${row.repoPath}...`
              : !canOpenInEditor || row.rowPending
                ? '当前正在执行操作，请稍候'
                : `在外部编辑器中打开 ${row.repoPath}`
          }
          onclick={(event) => {
            event.stopPropagation();
            onOpenConflictInEditor(row.repoPath);
          }}
          onkeydown={(event) => {
            if (event.key === ' ' || event.code === 'Space' || event.key === 'Enter') {
              event.stopPropagation();
            }
          }}
        >
          {#if pendingEditorPath === row.repoPath}
            打开中...
          {:else}
            编辑器
          {/if}
        </button>
      {/if}
    {/if}
  </div>
{/if}

<style>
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

  .file-row {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-height: var(--wc-row-min-height);
    min-width: 0;
    padding-block: var(--wc-row-pad-y);
    padding-inline-start: calc(var(--wc-toolbar-pad-x) - var(--space-1) + var(--row-depth, 0) * var(--wc-row-indent-step));
    padding-inline-end: var(--space-2);
    border-radius: var(--radius-sm);
    cursor: pointer;
    outline: none;
  }

  .file-row:hover {
    background: var(--bg-surface-hover);
  }

  .file-row:focus-visible,
  .file-row-focused {
    box-shadow: var(--focus-ring);
  }

  .file-row-selected {
    background: var(--bg-selected);
    font-weight: 500;
  }

  .file-row-selected:hover {
    background: var(--bg-selected);
  }

  .file-row-conflicted {
    background: var(--wc-conflict-row-bg);
    box-shadow: inset var(--sidebar-indicator-width) 0 0 var(--wc-conflict-row-border);
  }

  .file-row-pending {
    opacity: 0.7;
  }

  .dir-row {
    color: var(--text-secondary);
  }

  .dir-chevron,
  .dir-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .chevron-icon {
    transition: transform 120ms ease;
  }

  .chevron-icon-expanded {
    transform: rotate(90deg);
  }

  .dir-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
  }

  .dir-meta {
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .dir-meta-staged {
    background: var(--wc-staged-bg);
    color: var(--wc-staged-text);
  }

  .checkbox-slot {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--wc-checkbox-col-width);
    flex-shrink: 0;
  }

  .tri-checkbox {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--wc-checkbox-size);
    height: var(--wc-checkbox-size);
    padding: 0;
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--accent-contrast);
    cursor: pointer;
    flex-shrink: 0;
  }

  .tri-checkbox:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .tri-checkbox:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  .tri-checkbox-checked {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
  }

  .tri-checkbox-indeterminate {
    background: var(--wc-partial-border);
    border-color: var(--wc-partial-border);
  }

  .checkbox-pending-dot {
    width: var(--space-1);
    height: var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--text-muted);
  }

  .status-cell {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: var(--wc-status-col-width);
    border-radius: var(--radius-sm);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    flex-shrink: 0;
  }

  .status-tone-neutral {
    color: var(--text-muted);
  }

  .status-tone-added {
    background: var(--diff-add-bg);
    color: var(--diff-add-text);
  }

  .status-tone-modified {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .status-tone-deleted {
    background: var(--diff-del-bg);
    color: var(--diff-del-text);
  }

  .status-tone-renamed {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .status-tone-untracked {
    background: var(--bg-surface);
    color: var(--text-secondary);
  }

  .status-tone-conflicted {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .path-cell {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: var(--space-half);
    overflow: hidden;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .flat-dir-prefix,
  .rename-from,
  .rename-arrow {
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .rename-arrow {
    flex-shrink: 0;
  }

  .file-name {
    overflow: hidden;
    text-overflow: ellipsis;
    color: var(--text-primary);
  }

  .conflict-tag {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
    font-weight: 600;
    flex-shrink: 0;
  }

  .row-editor-btn {
    flex-shrink: 0;
  }
</style>
