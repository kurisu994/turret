<script lang="ts">
  // 提交文件差异区：支持文件按需收起/展开、大 Diff 摘要保护按需展开以及完整 DiffViewer（文本分片/图片/纯权限/重命名/二进制）
  import type { Snippet } from 'svelte';
  import type { CommandError, DiffChunkSlice, DiffResponse } from '$lib/ipc';
  import type { CommitFileEntry } from '$lib/ipc_m11';
  import type { LargeDiffSummaryEvaluation } from '../diff-viewer/diffViewerModel';
  import type {
    CommitDetailsController,
    DiffViewMode,
    DiffViewerController,
    DiffViewerSplitSlotContext,
    ImagePreviewReleaser,
    ImagePreviewResolver,
    ImagePreviewSourceInput,
  } from './commit-details-types';
  import type { ShikiThemeMode } from '../diff-viewer/shiki.worker';
  import DiffViewer from '../diff-viewer/DiffViewer.svelte';

  let {
    selectedFile = null,
    isSelectedFileExpanded = true,
    isDiffLoading,
    activeDiff,
    diffError,
    largeDiffSummary,
    isLargeDiffRevealed = false,
    isExpandingNextChunk = false,
    activeController,
    diffViewerBridge,
    activeViewMode,
    activeIgnoreWhitespace,
    theme,
    handleViewModeChange,
    handleIgnoreWhitespaceChange,
    handleExpandChunk,
    handleRetryDiff,
    onExpandSelectedFile = () => {},
    onRevealLargeDiff = () => {},
    onCollapseLargeDiff = () => {},
    resolvePreview,
    coordinatedReleasePreview,
    previewSources,
    imageSlot,
    metadataSlot,
    binarySlot,
    splitSlot,
  }: {
    selectedFile?: CommitFileEntry | null;
    isSelectedFileExpanded?: boolean;
    isDiffLoading: boolean;
    activeDiff: DiffResponse | null;
    diffError: CommandError | null;
    largeDiffSummary: LargeDiffSummaryEvaluation;
    isLargeDiffRevealed?: boolean;
    isExpandingNextChunk?: boolean;
    activeController: CommitDetailsController | null;
    diffViewerBridge: DiffViewerController | undefined;
    activeViewMode: DiffViewMode;
    activeIgnoreWhitespace: boolean;
    theme: ShikiThemeMode;
    handleViewModeChange: (nextMode: DiffViewMode) => void;
    handleIgnoreWhitespaceChange: (nextValue: boolean) => void;
    handleExpandChunk: (slice: DiffChunkSlice) => Promise<void>;
    handleRetryDiff: () => void;
    onExpandSelectedFile?: () => void;
    onRevealLargeDiff?: () => void;
    onCollapseLargeDiff?: () => void;
    resolvePreview: ImagePreviewResolver | undefined;
    coordinatedReleasePreview: ImagePreviewReleaser;
    previewSources: Readonly<Record<string, ImagePreviewSourceInput>> | undefined;
    imageSlot: Snippet<[DiffResponse]> | undefined;
    metadataSlot: Snippet<[DiffResponse]> | undefined;
    binarySlot: Snippet<[DiffResponse]> | undefined;
    splitSlot: Snippet<[DiffViewerSplitSlotContext]> | undefined;
  } = $props();

  const shouldFoldLargePreview = $derived(
    largeDiffSummary.isLarge &&
      largeDiffSummary.mode === 'folded_preview' &&
      !isLargeDiffRevealed,
  );
</script>

<section
  id="commit-diff-pane"
  class="commit-diff-pane"
  data-testid="commit-diff-pane"
  aria-label="提交文件差异"
>
  {#if selectedFile !== null && !isSelectedFileExpanded}
    <div
      class="collapsed-file-card"
      data-testid="commit-diff-collapsed"
      data-repo-path={selectedFile.repoPath}
    >
      <div class="collapsed-file-info">
        <strong class="collapsed-file-title">已收起文件差异</strong>
        <span class="collapsed-file-path">
          {#if selectedFile.oldPath !== null && selectedFile.oldPath.length > 0}
            {selectedFile.oldPath} → {selectedFile.displayPath}
          {:else}
            {selectedFile.displayPath}
          {/if}
        </span>
      </div>
      <button
        type="button"
        class="primary-action-btn"
        data-testid="commit-file-expand-diff-btn"
        onclick={onExpandSelectedFile}
      >
        展开查看差异
      </button>
    </div>
  {:else if isDiffLoading && activeDiff === null}
    <div
      class="state-panel"
      data-testid="commit-diff-loading"
      role="status"
      aria-live="polite"
    >
      正在加载提交文件 Diff...
    </div>
  {:else if diffError !== null}
    <div
      class="state-panel state-panel-error"
      data-testid="commit-diff-error"
      data-error-code={diffError.code}
      role="alert"
    >
      <div class="state-header">
        <strong>无法加载文件 Diff [{diffError.code}]</strong>
        {#if activeController !== null}
          <button
            type="button"
            class="action-btn"
            data-testid="commit-diff-retry-btn"
            onclick={handleRetryDiff}
          >
            重试
          </button>
        {/if}
      </div>
      <p class="state-desc">{diffError.message}</p>
    </div>
  {:else if shouldFoldLargePreview && activeDiff !== null}
    <article
      class="large-diff-summary-card"
      data-testid="commit-large-diff-summary"
      data-large-diff-mode="folded_preview"
      data-repo-path={activeDiff.repoPath}
      aria-label="大文件差异保护摘要"
    >
      <div class="large-diff-header">
        <div class="large-diff-title-group">
          <strong class="large-diff-title">大文件差异已折叠保护</strong>
          <span class="large-diff-metrics" data-testid="commit-large-diff-metrics">
            {largeDiffSummary.metricsText}
          </span>
        </div>
        <button
          type="button"
          class="primary-action-btn"
          data-testid="commit-large-diff-expand-btn"
          onclick={onRevealLargeDiff}
        >
          展开查看差异
        </button>
      </div>

      <p class="large-diff-path">{activeDiff.displayPath || activeDiff.repoPath}</p>
      <p class="large-diff-hint">{largeDiffSummary.protectionHint}</p>

      {#if largeDiffSummary.reasons.length > 0}
        <ul class="large-diff-reasons" data-testid="commit-large-diff-reasons">
          {#each largeDiffSummary.reasons as reason (reason)}
            <li class="large-diff-reason-pill">{reason}</li>
          {/each}
        </ul>
      {/if}
    </article>
  {:else}
    {#if largeDiffSummary.isLarge && largeDiffSummary.mode === 'chunked_summary' && activeDiff !== null}
      <div
        class="large-diff-bar"
        data-testid="commit-large-diff-summary"
        data-large-diff-mode="chunked_summary"
        data-repo-path={activeDiff.repoPath}
      >
        <div class="large-diff-bar-copy">
          <strong class="large-diff-bar-title">大文件分片按需展开保护</strong>
          <span class="large-diff-metrics" data-testid="commit-large-diff-metrics">
            {largeDiffSummary.metricsText}
          </span>
          <span class="large-diff-bar-hint">{largeDiffSummary.protectionHint}</span>
        </div>

        {#if largeDiffSummary.nextUnloadedSlice !== null}
          <button
            type="button"
            class="primary-action-btn"
            data-testid="commit-large-diff-expand-btn"
            disabled={isExpandingNextChunk}
            aria-busy={isExpandingNextChunk ? 'true' : undefined}
            onclick={() => {
              if (largeDiffSummary.nextUnloadedSlice !== null) {
                void handleExpandChunk(largeDiffSummary.nextUnloadedSlice);
              }
            }}
          >
            {#if isExpandingNextChunk}
              正在展开分片...
            {:else if largeDiffSummary.loadedChunks === 0}
              展开首个分片
            {:else}
              展开下一分片
            {/if}
          </button>
        {/if}
      </div>
    {:else if largeDiffSummary.isLarge && largeDiffSummary.mode === 'folded_preview' && isLargeDiffRevealed}
      <div class="large-diff-bar large-diff-bar-revealed" data-testid="commit-large-diff-revealed-bar">
        <span class="large-diff-metrics" data-testid="commit-large-diff-metrics">
          已按需展开大文件差异 · {largeDiffSummary.metricsText}
        </span>
        <button
          type="button"
          class="action-btn"
          data-testid="commit-large-diff-collapse-btn"
          onclick={onCollapseLargeDiff}
        >
          收起差异
        </button>
      </div>
    {/if}

    <DiffViewer
      controller={diffViewerBridge}
      diff={activeDiff}
      basis="Commit"
      viewMode={activeViewMode}
      ignoreWhitespace={activeIgnoreWhitespace}
      {theme}
      onViewModeChange={handleViewModeChange}
      onIgnoreWhitespaceChange={handleIgnoreWhitespaceChange}
      onExpandChunk={handleExpandChunk}
      {resolvePreview}
      releasePreview={coordinatedReleasePreview}
      {previewSources}
      {imageSlot}
      {metadataSlot}
      {binarySlot}
      {splitSlot}
    />
  {/if}
</section>

<style>
  .commit-diff-pane {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }

  .collapsed-file-card {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    margin: var(--space-3);
    padding: var(--details-pad-y) var(--details-pad-x);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--details-divider-color);
    min-width: 0;
  }

  .collapsed-file-info {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
    flex: 1;
  }

  .collapsed-file-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .collapsed-file-path {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    overflow-wrap: anywhere;
  }

  .large-diff-summary-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    margin: var(--space-3);
    padding: var(--details-pad-y) var(--details-pad-x);
    border-radius: var(--radius-md);
    border: var(--space-hairline) solid var(--details-large-diff-border);
    background: var(--details-large-diff-bg);
    color: var(--text-primary);
    min-width: 0;
  }

  .large-diff-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    min-width: 0;
  }

  .large-diff-title-group {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--space-1-5) var(--space-2);
    min-width: 0;
  }

  .large-diff-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--details-large-diff-accent);
  }

  .large-diff-metrics {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    overflow-wrap: anywhere;
  }

  .large-diff-path {
    margin: 0;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    overflow-wrap: anywhere;
  }

  .large-diff-hint {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .large-diff-reasons {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
    list-style: none;
    margin: 0;
    padding: 0;
  }

  .large-diff-reason-pill {
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
  }

  .large-diff-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1-5) var(--space-2);
    padding: var(--space-1-5) var(--details-pad-x);
    background: var(--details-large-diff-bg);
    border-bottom: var(--space-hairline) solid var(--details-large-diff-border);
    flex-shrink: 0;
    min-width: 0;
  }

  .large-diff-bar-revealed {
    background: var(--bg-surface);
    border-bottom-color: var(--details-divider-color);
  }

  .large-diff-bar-copy {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--space-half) var(--space-2);
    min-width: 0;
    flex: 1;
  }

  .large-diff-bar-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--details-large-diff-accent);
    white-space: nowrap;
  }

  .large-diff-bar-hint {
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    overflow-wrap: anywhere;
  }

  .state-panel {
    padding: var(--space-3) var(--details-pad-x);
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
  }

  .state-panel-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .state-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    margin-bottom: var(--space-1);
  }

  .state-desc {
    margin: 0;
    font-size: var(--font-size-xs);
    overflow-wrap: anywhere;
    word-break: break-word;
  }

  .primary-action-btn {
    padding: var(--space-1) var(--space-2);
    border: none;
    border-radius: var(--radius-sm);
    background: var(--accent-primary);
    color: var(--accent-contrast);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .primary-action-btn:hover:not(:disabled) {
    opacity: 0.92;
  }

  .primary-action-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .primary-action-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  .action-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .action-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .action-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }
</style>
