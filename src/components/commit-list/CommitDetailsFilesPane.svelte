<script lang="ts">
  // 提交变更文件清单：清晰展示状态徽标、路径/重命名、增删统计、特殊类型提示与按需展开/收起交互
  import type { DiffResponse } from '$lib/ipc';
  import type { CommitDetailResponse, CommitFileEntry } from '$lib/ipc_m11';
  import {
    formatCommitDiffStats,
    getCommitFileStatusBadge,
  } from './commit-details-format';
  import {
    resolveCommitFileKindHint,
    resolveCommitFileListKeyAction,
  } from './commit-details-view-model';

  let {
    activeDetail,
    activeDiff = null,
    activeSelectedFilePath,
    isSelectedFileExpanded = true,
    handleFileListKeyDown,
    handleSelectFile,
    handleToggleSelectedFileExpand = () => {},
  }: {
    activeDetail: CommitDetailResponse;
    activeDiff?: DiffResponse | null;
    activeSelectedFilePath: string | null;
    isSelectedFileExpanded?: boolean;
    handleFileListKeyDown: (event: KeyboardEvent) => void;
    handleSelectFile: (file: CommitFileEntry) => void;
    handleToggleSelectedFileExpand?: () => void;
  } = $props();

  let listEl: HTMLDivElement | null = null;

  /** 将焦点统一保持在 listbox 容器上，避免子选项抢夺焦点导致 Tab 序列膨胀或焦点与选中行分裂 */
  function focusFilesListbox(): void {
    if (listEl === null || typeof listEl.focus !== 'function') {
      return;
    }
    const activeEl = typeof document !== 'undefined' ? document.activeElement : null;
    if (activeEl !== listEl) {
      try {
        listEl.focus({ preventScroll: true });
      } catch {
        listEl.focus();
      }
    }
  }

  /** 将指定路径对应的选项行滚动至最近可见视口（兼容无 scrollIntoView 的测试宿主） */
  function scrollOptionIntoView(repoPath: string): void {
    if (listEl === null) {
      return;
    }
    const targetIndex = activeDetail.files.findIndex(
      (file) => file.repoPath === repoPath,
    );
    if (targetIndex < 0) {
      return;
    }
    const optionEl = listEl.querySelector(`#commit-file-option-${targetIndex}`);
    optionEl?.scrollIntoView?.({ block: 'nearest' });
  }

  function handleOptionMouseDown(event: MouseEvent): void {
    event.preventDefault();
    focusFilesListbox();
  }

  function handleOptionClick(file: CommitFileEntry): void {
    focusFilesListbox();
    handleSelectFile(file);
  }

  function onListKeyDown(event: KeyboardEvent): void {
    const action = resolveCommitFileListKeyAction(
      activeDetail.files,
      activeSelectedFilePath,
      event,
    );
    handleFileListKeyDown(event);
    if (action.type === 'none') {
      return;
    }
    focusFilesListbox();
    if (action.type === 'select') {
      scrollOptionIntoView(action.file.repoPath);
    }
  }

  const activeDescendantId = $derived.by<string | undefined>(() => {
    if (activeSelectedFilePath === null) {
      return undefined;
    }
    const index = activeDetail.files.findIndex(
      (file) => file.repoPath === activeSelectedFilePath,
    );
    return index >= 0 ? `commit-file-option-${index}` : undefined;
  });

  const fileRows = $derived(
    activeDetail.files.map((file, index) => {
      const isSelected = activeSelectedFilePath === file.repoPath;
      return {
        file,
        index,
        badge: getCommitFileStatusBadge(file.status),
        isSelected,
        isExpanded: isSelected && isSelectedFileExpanded,
        kindHint: resolveCommitFileKindHint(file, isSelected ? activeDiff : null),
        hasNumericStats: file.additions !== null || file.deletions !== null,
      };
    }),
  );
</script>

<section class="commit-files-pane" aria-label="提交变更文件清单">
  <div class="pane-title-bar" data-testid="commit-files-header">
    <div class="pane-title-group">
      <span class="pane-title">变更文件</span>
      <span class="pane-count" data-testid="commit-files-count">
        {activeDetail.files.length} 个文件
      </span>
    </div>

    {#if activeDetail.files.length > 0 && activeSelectedFilePath !== null}
      <button
        type="button"
        class="pane-toggle-btn"
        data-testid="commit-files-toggle-diff-btn"
        aria-expanded={isSelectedFileExpanded}
        aria-controls="commit-diff-pane"
        onclick={handleToggleSelectedFileExpand}
      >
        {isSelectedFileExpanded ? '收起差异' : '展开差异'}
      </button>
    {/if}
  </div>

  {#if activeDetail.files.length === 0}
    <div class="empty-files" data-testid="commit-files-empty">
      相对当前所选父节点无文件变更。
    </div>
  {:else}
    <div
      {@attach (node) => {
        listEl = node;
        return () => {
          if (listEl === node) {
            listEl = null;
          }
        };
      }}
      class="commit-files-list"
      role="listbox"
      tabindex="0"
      aria-label="提交变更文件列表"
      aria-activedescendant={activeDescendantId}
      data-testid="commit-files-list"
      onkeydown={onListKeyDown}
    >
      {#each fileRows as row (row.file.repoPath)}
        <button
          id={`commit-file-option-${row.index}`}
          type="button"
          tabindex="-1"
          class={[
            'commit-file-row',
            row.isSelected && 'commit-file-row-selected',
            row.isExpanded && 'commit-file-row-expanded',
          ]}
          role="option"
          aria-selected={row.isSelected}
          aria-label={`${row.badge.label} ${row.file.displayPath}（${row.isExpanded ? '已展开差异' : '已收起差异'}）`}
          data-testid="commit-file-row"
          data-repo-path={row.file.repoPath}
          data-file-status={row.file.status}
          data-file-expanded={row.isExpanded ? 'true' : 'false'}
          data-file-kind-hint={row.kindHint?.kind ?? ''}
          onmousedown={handleOptionMouseDown}
          onclick={() => handleOptionClick(row.file)}
        >
          <span
            class={['file-expand-chevron', row.isExpanded && 'file-expand-chevron-open']}
            data-testid="commit-file-expand-indicator"
            aria-hidden="true"
          >
            <svg
              class="chevron-icon"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.6"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <path d="M6 3.75 10.25 8 6 12.25" />
            </svg>
          </span>

          <span
            class={[
              'file-status-badge',
              row.badge.tone === 'added' && 'status-tone-added',
              row.badge.tone === 'modified' && 'status-tone-modified',
              row.badge.tone === 'deleted' && 'status-tone-deleted',
              row.badge.tone === 'conflicted' && 'status-tone-conflicted',
              row.badge.tone === 'renamed' && 'status-tone-renamed',
              row.badge.tone === 'untracked' && 'status-tone-untracked',
              row.badge.tone === 'neutral' && 'status-tone-neutral',
            ]}
            title={row.badge.label}
          >
            {row.badge.code}
          </span>

          <span
            class="file-path-text"
            title={row.file.oldPath ? `${row.file.oldPath} → ${row.file.displayPath}` : row.file.displayPath}
          >
            {#if row.file.oldPath !== null && row.file.oldPath.length > 0}
              <span class="file-old-path">{row.file.oldPath} → </span>
            {/if}
            {row.file.displayPath}
          </span>

          {#if row.kindHint !== null}
            <span
              class="file-kind-hint"
              data-testid="commit-file-kind-hint"
              data-kind={row.kindHint.kind}
            >
              {row.kindHint.label}
            </span>
          {/if}

          {#if row.hasNumericStats}
            <span class="file-stats" data-testid="commit-file-stats">
              <span class="stat-add">+{row.file.additions ?? 0}</span>
              <span class="stat-del">-{row.file.deletions ?? 0}</span>
            </span>
          {:else if row.kindHint === null}
            <span class="file-stats" data-testid="commit-file-stats">
              {formatCommitDiffStats(row.file)}
            </span>
          {/if}
        </button>
      {/each}
    </div>
  {/if}
</section>

<style>
  .commit-files-pane {
    display: flex;
    flex-direction: column;
    max-height: var(--details-files-max-height);
    min-height: 0;
    min-width: 0;
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    flex-shrink: 0;
  }

  .pane-title-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1) var(--space-2);
    padding: var(--space-1) var(--details-pad-x);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--details-divider-color);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
    min-width: 0;
  }

  .pane-title-group {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }

  .pane-title {
    font-weight: 600;
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .pane-count {
    font-family: var(--font-mono);
    color: var(--text-muted);
    white-space: nowrap;
  }

  .pane-toggle-btn {
    padding: var(--space-half) var(--space-1-5);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .pane-toggle-btn:hover {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .pane-toggle-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .empty-files {
    padding: var(--space-2) var(--details-pad-x);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }

  .commit-files-list {
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    overflow-x: hidden;
    min-height: 0;
    min-width: 0;
    overscroll-behavior: none;
  }

  .commit-files-list:focus-visible {
    outline: none;
    box-shadow: inset var(--focus-ring);
  }

  .commit-file-row {
    display: flex;
    align-items: center;
    gap: var(--space-1-5);
    width: 100%;
    min-height: var(--details-file-row-min-height);
    min-width: 0;
    padding: var(--space-1) var(--details-pad-x);
    border: none;
    border-bottom: var(--space-hairline) solid var(--details-divider-color);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    text-align: left;
    cursor: pointer;
    box-sizing: border-box;
  }

  .commit-file-row:hover {
    background: var(--bg-surface-hover);
  }

  .commit-file-row:focus-visible {
    outline: none;
    box-shadow: inset var(--focus-ring);
  }

  .commit-file-row-selected,
  .commit-file-row-selected:hover {
    background: var(--bg-selected);
  }

  .file-expand-chevron {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    color: var(--text-muted);
    flex-shrink: 0;
    transition: transform 0.12s ease;
  }

  .file-expand-chevron-open {
    color: var(--text-primary);
    transform: rotate(90deg);
  }

  .chevron-icon {
    width: var(--details-icon-size);
    height: var(--details-icon-size);
  }

  .file-status-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 2ch;
    border-radius: var(--radius-sm);
    font-family: var(--font-mono);
    font-weight: 700;
    flex-shrink: 0;
  }

  .status-tone-added {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .status-tone-modified {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .status-tone-deleted,
  .status-tone-conflicted {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .status-tone-renamed,
  .status-tone-untracked,
  .status-tone-neutral {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
  }

  .file-path-text {
    font-family: var(--font-mono);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    flex: 1;
    min-width: 0;
  }

  .file-old-path {
    color: var(--text-muted);
  }

  .file-kind-hint {
    padding: 0 var(--space-1-5);
    border-radius: var(--radius-pill);
    background: var(--details-hint-pill-bg);
    color: var(--details-hint-pill-text);
    font-size: var(--font-size-xs);
    font-weight: 500;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .file-stats {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    font-family: var(--font-mono);
    color: var(--text-muted);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .stat-add {
    color: var(--diff-add-text);
  }

  .stat-del {
    color: var(--diff-del-text);
  }
</style>
