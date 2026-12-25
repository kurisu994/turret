<script lang="ts">
  // 提交变更文件清单：保留原列表 DOM、状态徽标、统计与键盘列表接线
  import type { CommitDetailResponse, CommitFileEntry } from '$lib/ipc_m11';
  import {
    formatCommitDiffStats,
    getCommitFileStatusBadge,
  } from './commit-details-format';

  let {
    activeDetail,
    activeSelectedFilePath,
    handleFileListKeyDown,
    handleSelectFile,
  }: {
    activeDetail: CommitDetailResponse;
    activeSelectedFilePath: string | null;
    handleFileListKeyDown: (event: KeyboardEvent) => void;
    handleSelectFile: (file: CommitFileEntry) => void;
  } = $props();
</script>

<section class="commit-files-pane" aria-label="提交变更文件清单">
  <div class="pane-title-bar" data-testid="commit-files-header">
    <span class="pane-title">变更文件</span>
    <span class="pane-count" data-testid="commit-files-count">
      {activeDetail.files.length} 个文件
    </span>
  </div>

  {#if activeDetail.files.length === 0}
    <div class="empty-files" data-testid="commit-files-empty">
      相对当前所选父节点无文件变更。
    </div>
  {:else}
    <div
      class="commit-files-list"
      role="listbox"
      tabindex="0"
      aria-label="提交变更文件列表"
      data-testid="commit-files-list"
      onkeydown={handleFileListKeyDown}
    >
      {#each activeDetail.files as file (file.repoPath)}
        {@const badge = getCommitFileStatusBadge(file.status)}
        {@const isFileSelected = activeSelectedFilePath === file.repoPath}
        <button
          type="button"
          class={['commit-file-row', isFileSelected && 'commit-file-row-selected']}
          role="option"
          aria-selected={isFileSelected}
          data-testid="commit-file-row"
          data-repo-path={file.repoPath}
          data-file-status={file.status}
          onclick={() => handleSelectFile(file)}
        >
          <span
            class={[
              'file-status-badge',
              badge.tone === 'added' && 'status-tone-added',
              badge.tone === 'modified' && 'status-tone-modified',
              badge.tone === 'deleted' && 'status-tone-deleted',
              badge.tone === 'conflicted' && 'status-tone-conflicted',
              badge.tone === 'renamed' && 'status-tone-renamed',
              badge.tone === 'untracked' && 'status-tone-untracked',
              badge.tone === 'neutral' && 'status-tone-neutral',
            ]}
            title={badge.label}
          >
            {badge.code}
          </span>
          <span class="file-path-text" title={file.oldPath ? `${file.oldPath} -> ${file.displayPath}` : file.displayPath}>
            {#if file.oldPath !== null && file.oldPath.length > 0}
              <span class="file-old-path">{file.oldPath} → </span>
            {/if}
            {file.displayPath}
          </span>
          <span class="file-stats" data-testid="commit-file-stats">
            {formatCommitDiffStats(file)}
          </span>
        </button>
      {/each}
    </div>
  {/if}
</section>

<style>
  .commit-files-pane {
    display: flex;
    flex-direction: column;
    max-height: 36%;
    min-height: 0;
    border-bottom: var(--space-hairline) solid var(--border-strong);
    background: var(--bg-panel);
    flex-shrink: 0;
  }

  .pane-title-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .pane-title {
    font-weight: 600;
    color: var(--text-secondary);
  }

  .pane-count {
    font-family: var(--font-mono);
    color: var(--text-muted);
  }

  .empty-files {
    padding: var(--space-2) var(--space-3);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }

  .commit-files-list {
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    min-height: 0;
    overscroll-behavior: none;
  }

  .commit-files-list:focus-visible {
    outline: none;
    box-shadow: inset var(--focus-ring);
  }

  .commit-file-row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    width: 100%;
    padding: var(--space-1) var(--space-3);
    border: none;
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    text-align: left;
    cursor: pointer;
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

  .file-stats {
    font-family: var(--font-mono);
    color: var(--text-muted);
    white-space: nowrap;
    flex-shrink: 0;
  }
</style>
