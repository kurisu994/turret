<script module lang="ts">
  export {
    createStashViewController,
  } from './stash-controller';
  export {
    evaluateStashPreviewSourceOptions,
    formatStashDisplayMessage,
    formatStashFileStatusShort,
    formatStashSourceLabel,
    formatStashTimestamp,
    formatStashTruncatedReasons,
    getStashFileRowKey,
    parseStashDiffPreviewLines,
    resolveStashFileSource,
    validateStashSaveMessageInput,
    type ParsedStashDiffLine,
    type StashSaveFormValidation,
  } from './stash-model';
  export type {
    StashDetailActionHandlers,
    StashDetailFetcher,
    StashListFetcher,
    StashViewController,
    StashViewControllerOptions,
    StashViewState,
  } from './stash-types';
</script>

<script lang="ts">
  // Stash 列表面板（12B.4）：展示 selector、message、branchName、时间、文件数、独有暂存/未跟踪标记，
  // 完整覆盖加载态、空态、错误态、刷新与键盘上下导航。
  import type { CommandError, StashEntry } from '$lib/ipc';
  import type { FocusStore } from '$stores/focus.svelte';
  import {
    formatStashDisplayMessage,
    formatStashTimestamp,
  } from './stash-model';

  interface StashListProps {
    repoId: string | null;
    entries: readonly StashEntry[];
    selectedStashOid: string | null;
    loading?: boolean;
    error?: CommandError | null;
    isWriteBlocked?: boolean;
    writeBlockedReason?: string | null;
    focus?: FocusStore;
    onSelectStash: (entry: StashEntry) => void;
    onRefresh: () => void;
    onOpenSaveDialog?: () => void;
  }

  let {
    repoId,
    entries,
    selectedStashOid,
    loading = false,
    error = null,
    isWriteBlocked = false,
    writeBlockedReason = null,
    focus = undefined,
    onSelectStash,
    onRefresh,
    onOpenSaveDialog = undefined,
  }: StashListProps = $props();

  const normalizedSelectedOid = $derived<string | null>(
    selectedStashOid !== null ? selectedStashOid.toLowerCase() : null,
  );

  function handleListKeyDown(event: KeyboardEvent): void {
    if (entries.length === 0) {
      return;
    }
    const currentIdx = entries.findIndex(
      (item) => item.stashOid.toLowerCase() === normalizedSelectedOid,
    );
    let nextIdx = -1;
    if (event.key === 'ArrowDown') {
      nextIdx = currentIdx < 0 ? 0 : Math.min(entries.length - 1, currentIdx + 1);
    } else if (event.key === 'ArrowUp') {
      nextIdx = currentIdx <= 0 ? 0 : currentIdx - 1;
    } else if (event.key === 'Home') {
      nextIdx = 0;
    } else if (event.key === 'End') {
      nextIdx = entries.length - 1;
    }
    if (nextIdx >= 0 && nextIdx < entries.length) {
      event.preventDefault();
      onSelectStash(entries[nextIdx]);
    }
  }
</script>

<section
  class="stash-list-root"
  data-testid="stash-list-root"
  data-focus-scope="stash_list"
  data-repo-id={repoId ?? ''}
  data-entry-count={entries.length}
  aria-label="Stash 列表"
  onfocusin={() => focus?.setScope('stash_list', { isTextInputFocused: false })}
>
  <header class="stash-list-toolbar" data-testid="stash-list-toolbar">
    <div class="stash-toolbar-heading">
      <h2 class="stash-toolbar-title">Stashes</h2>
      <span class="stash-count-pill" data-testid="stash-list-count">
        {entries.length}
      </span>
    </div>

    <div class="stash-toolbar-actions">
      {#if onOpenSaveDialog !== undefined}
        <button
          type="button"
          class="stash-toolbar-btn stash-toolbar-btn-primary"
          data-testid="stash-list-save-btn"
          disabled={repoId === null || isWriteBlocked}
          aria-disabled={repoId === null || isWriteBlocked ? 'true' : undefined}
          title={repoId === null
            ? '请先打开本地仓库'
            : isWriteBlocked
              ? (writeBlockedReason ?? '当前写入口已锁定，请稍候或先刷新恢复')
              : '将当前工作区改动保存为新 Stash'}
          onclick={onOpenSaveDialog}
        >
          保存 Stash…
        </button>
      {/if}
      <button
        type="button"
        class="stash-toolbar-btn"
        data-testid="stash-list-refresh-btn"
        disabled={repoId === null || loading}
        aria-busy={loading ? 'true' : undefined}
        title="刷新 Stash 列表"
        onclick={onRefresh}
      >
        {loading ? '刷新中…' : '刷新'}
      </button>
    </div>
  </header>

  {#if error !== null}
    <div
      class="stash-list-error"
      role="alert"
      data-testid="stash-list-error"
      data-error-code={error.code}
    >
      <span class="stash-list-error-text">
        加载 Stash 列表失败 [{error.code}]：{error.message}
      </span>
      <button
        type="button"
        class="stash-toolbar-btn"
        data-testid="stash-list-retry-btn"
        onclick={onRefresh}
      >
        重试
      </button>
    </div>
  {/if}

  <div class="stash-list-body">
    {#if repoId === null}
      <div class="stash-state-panel" data-testid="stash-list-no-repo">
        <p class="stash-state-title">未打开仓库</p>
        <p class="stash-state-desc">打开本地 Git 仓库后即可浏览和管理 Stash 条目。</p>
      </div>
    {:else if loading && entries.length === 0}
      <div
        class="stash-state-panel"
        role="status"
        aria-live="polite"
        data-testid="stash-list-loading"
      >
        <p class="stash-state-title">正在加载 Stash 列表…</p>
      </div>
    {:else if entries.length === 0}
      <div class="stash-state-panel" data-testid="stash-list-empty">
        <p class="stash-state-title">当前仓库暂无 Stash</p>
        <p class="stash-state-desc">
          可通过上方「保存 Stash…」或工具栏 Stash 按钮临时贮藏当前工作区改动。
        </p>
      </div>
    {:else}
      <div
        class="stash-listbox"
        role="listbox"
        tabindex="0"
        aria-label="Stash 条目列表"
        data-testid="stash-listbox"
        onkeydown={handleListKeyDown}
      >
        {#each entries as entry (entry.stashOid)}
          {@const selected = entry.stashOid.toLowerCase() === normalizedSelectedOid}
          <button
            type="button"
            role="option"
            aria-selected={selected}
            class={['stash-row', selected && 'stash-row-selected']}
            data-testid="stash-list-row"
            data-stash-oid={entry.stashOid}
            data-stash-selector={entry.refName}
            data-has-index-changes={entry.hasIndexChanges ? 'true' : 'false'}
            data-has-untracked={entry.hasUntracked ? 'true' : 'false'}
            onclick={() => onSelectStash(entry)}
          >
            <div class="stash-row-top">
              <code class="stash-selector" data-testid="stash-row-selector">
                {entry.refName}
              </code>
              {#if entry.branchName}
                <span class="stash-branch-pill" data-testid="stash-row-branch">
                  {entry.branchName}
                </span>
              {/if}
              {#if entry.hasIndexChanges}
                <span
                  class="stash-flag-pill stash-flag-index"
                  data-testid="stash-row-index-badge"
                  title="该 Stash 包含第二父独有暂存改动，详情区可切换 IndexOnly 预览"
                >
                  含独有暂存
                </span>
              {/if}
              {#if entry.hasUntracked}
                <span
                  class="stash-flag-pill stash-flag-untracked"
                  data-testid="stash-row-untracked-badge"
                  title="该 Stash 包含未跟踪文件"
                >
                  含未跟踪
                </span>
              {/if}
            </div>

            <div class="stash-row-message" data-testid="stash-row-message" title={formatStashDisplayMessage(entry)}>
              {formatStashDisplayMessage(entry)}
            </div>

            <div class="stash-row-meta">
              <span class="stash-meta-files" data-testid="stash-row-file-count">
                {entry.fileCount} 个文件
              </span>
              <span aria-hidden="true">·</span>
              <time class="stash-meta-time" data-testid="stash-row-time">
                {formatStashTimestamp(entry.timestampMs)}
              </time>
            </div>
          </button>
        {/each}
      </div>
    {/if}
  </div>
</section>

<style>
  .stash-list-root {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    min-width: 0;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    user-select: none;
    -webkit-user-select: none;
  }

  .stash-list-toolbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--wc-toolbar-pad-y) var(--wc-toolbar-pad-x);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .stash-toolbar-heading {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1-5);
    min-width: 0;
  }

  .stash-toolbar-title {
    margin: 0;
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .stash-count-pill {
    padding: 0 var(--space-1-5);
    border-radius: var(--radius-pill);
    background: var(--bg-segment);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-variant-numeric: tabular-nums;
  }

  .stash-toolbar-actions {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .stash-toolbar-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .stash-toolbar-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .stash-toolbar-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .stash-toolbar-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .stash-toolbar-btn-primary {
    border-color: var(--accent-primary);
    color: var(--accent-primary);
    font-weight: 600;
  }

  .stash-list-error {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1-5) var(--space-2);
    background: var(--branch-notice-error-bg);
    border-bottom: var(--space-hairline) solid var(--branch-notice-error-border);
    color: var(--branch-notice-error-text);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .stash-list-error-text {
    flex: 1;
    min-width: 0;
    word-break: break-word;
  }

  .stash-list-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
  }

  .stash-state-panel {
    display: flex;
    flex-direction: column;
    align-items: center;
    justify-content: center;
    gap: var(--space-1);
    padding: var(--space-4);
    text-align: center;
    color: var(--text-muted);
    flex: 1;
  }

  .stash-state-title {
    margin: 0;
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .stash-state-desc {
    margin: 0;
    font-size: var(--font-size-xs);
    max-width: 280px;
    line-height: var(--line-height-base);
  }

  .stash-listbox {
    display: flex;
    flex-direction: column;
    outline: none;
  }

  .stash-listbox:focus-visible {
    box-shadow: inset var(--focus-ring);
  }

  .stash-row {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    width: 100%;
    padding: var(--space-2) var(--space-3);
    border: none;
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    color: var(--text-primary);
    text-align: left;
    cursor: pointer;
    box-sizing: border-box;
  }

  .stash-row:hover {
    background: var(--bg-surface-hover);
  }

  .stash-row-selected,
  .stash-row-selected:hover {
    background: var(--bg-selected);
  }

  .stash-row-top {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .stash-selector {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--details-sha-bg);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .stash-branch-pill {
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--status-success-bg);
    color: var(--status-success-text);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .stash-flag-pill {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .stash-flag-index {
    background: var(--details-hint-pill-bg);
    color: var(--details-hint-pill-text);
  }

  .stash-flag-untracked {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .stash-row-message {
    font-size: var(--font-size-sm);
    font-weight: 500;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .stash-row-meta {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    font-variant-numeric: tabular-nums;
  }

  .stash-meta-time {
    font-family: var(--font-mono);
  }
</style>
