<script lang="ts">
  // 提交文件差异区：保留原 DiffViewer 接线、加载/错误状态 DOM 与 scoped 样式
  import type { Snippet } from 'svelte';
  import type { CommandError, DiffChunkSlice, DiffResponse } from '$lib/ipc';
  import type { ImagePreviewResolver } from './commit-details-types';
  import type {
    DiffViewMode,
    DiffViewerController,
    DiffViewerSplitSlotContext,
    ImagePreviewReleaser,
    ImagePreviewSourceInput,
  } from './commit-details-types';
  import type { ShikiThemeMode } from '../diff-viewer/shiki.worker';
  import type { CommitDetailsController } from './commit-details-types';
  import DiffViewer from '../diff-viewer/DiffViewer.svelte';

  let {
    isDiffLoading,
    activeDiff,
    diffError,
    activeController,
    diffViewerBridge,
    activeViewMode,
    activeIgnoreWhitespace,
    theme,
    handleViewModeChange,
    handleIgnoreWhitespaceChange,
    handleExpandChunk,
    handleRetryDiff,
    resolvePreview,
    coordinatedReleasePreview,
    previewSources,
    imageSlot,
    metadataSlot,
    binarySlot,
    splitSlot,
  }: {
    isDiffLoading: boolean;
    activeDiff: DiffResponse | null;
    diffError: CommandError | null;
    activeController: CommitDetailsController | null;
    diffViewerBridge: DiffViewerController | undefined;
    activeViewMode: DiffViewMode;
    activeIgnoreWhitespace: boolean;
    theme: ShikiThemeMode;
    handleViewModeChange: (nextMode: DiffViewMode) => void;
    handleIgnoreWhitespaceChange: (nextValue: boolean) => void;
    handleExpandChunk: (slice: DiffChunkSlice) => Promise<void>;
    handleRetryDiff: () => void;
    resolvePreview: ImagePreviewResolver | undefined;
    coordinatedReleasePreview: ImagePreviewReleaser;
    previewSources: Readonly<Record<string, ImagePreviewSourceInput>> | undefined;
    imageSlot: Snippet<[DiffResponse]> | undefined;
    metadataSlot: Snippet<[DiffResponse]> | undefined;
    binarySlot: Snippet<[DiffResponse]> | undefined;
    splitSlot: Snippet<[DiffViewerSplitSlotContext]> | undefined;
  } = $props();
</script>

<section class="commit-diff-pane" data-testid="commit-diff-pane" aria-label="提交文件差异">
  {#if isDiffLoading && activeDiff === null}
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
  {:else}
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
    overflow: hidden;
  }

  .state-panel {
    padding: var(--space-3);
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
  }

  .state-panel-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .state-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    margin-bottom: var(--space-1);
  }

  .state-desc {
    margin: 0;
    font-size: var(--font-size-xs);
    word-break: break-word;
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
