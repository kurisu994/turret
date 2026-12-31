<script module lang="ts">
  import type { Component } from 'svelte';
  import type { SplitDiffProps } from './SplitDiff.svelte';

  // 模块级缓存已动态加载的默认 SplitDiff 组件，避免同一会话内再次切换视图产生二次异步等待
  let cachedSplitDiff: Component<SplitDiffProps> | null = null;
</script>

<script lang="ts">
  // Diff 检视器主内容区子组件：按加载/错误/空态与 DiffKind 分发渲染、懒加载媒体/元数据/Split 视图及预留 Snippet 槽
  import { onDestroy, type Snippet } from 'svelte';
  import type {
    CommandError,
    DiffBasis,
    DiffChunkSlice,
    DiffResponse,
    HunkAction,
  } from '$lib/ipc';
  import type { HunkHeaderTarget } from './hunkActionsModel';
  import type {
    ImagePreviewReleaser,
    ImagePreviewResolver,
    ImagePreviewSourceInput,
  } from './imagePreviewModel';
  import type { ImageDiffProps } from './ImageDiff.svelte';
  import type { MetadataDiffProps } from './MetadataDiff.svelte';
  import UnifiedDiff from './UnifiedDiff.svelte';
  import { formatByteSize, type DiffScrollAnchor } from './unifiedDiffFormat';
  import {
    describeGitFileMode,
    formatImageSideSummary,
    isCompoundPureMetadataDiff,
    isPureMetadataDiff,
  } from './diffViewerModel';
  import type {
    DiffViewMode,
    DiffViewerSplitSlotContext,
    DiffViewerState,
  } from './diffViewerModel';
  import type { DiffBasisAvailability } from './diffBasisModel';

  interface DiffViewerBodyProps {
    isLoading: boolean;
    activeBasis: DiffBasis;
    isBasisSwitchable?: boolean;
    basisAvailability?: DiffBasisAvailability;
    activeError: CommandError | null;
    hasController: boolean;
    activeDiff: DiffResponse | null;
    activeViewMode: DiffViewMode;
    activeIgnoreWhitespace: boolean;
    controllerState: DiffViewerState | null;
    splitSlotContext: DiffViewerSplitSlotContext | null;
    resolvePreview: ImagePreviewResolver | undefined;
    coordinatedImageReleasePreview: ImagePreviewReleaser;
    previewSources: Readonly<Record<string, ImagePreviewSourceInput>> | undefined;
    imageSlot: Snippet<[DiffResponse]> | undefined;
    metadataSlot: Snippet<[DiffResponse]> | undefined;
    binarySlot: Snippet<[DiffResponse]> | undefined;
    splitSlot: Snippet<[DiffViewerSplitSlotContext]> | undefined;
    viewportHeight: number;
    rowHeight: number;
    overscan: number;
    initialScrollTop: number;
    scrollAnchor?: DiffScrollAnchor | null;
    onScrollAnchorChange?: (anchor: DiffScrollAnchor | null) => void;
    onRetryLoad: () => void;
    onSelectBasis?: (nextBasis: DiffBasis) => void;
    onSelectViewMode: (nextMode: DiffViewMode) => void;
    onExpandChunk: (slice: DiffChunkSlice) => Promise<void>;
    hunkActionsEnabled?: boolean;
    hunkActionBusy?: boolean;
    pendingHunkKey?: string | null;
    hunkAllowedActions?: readonly HunkAction[];
    hunkUntrackedDiscardHint?: string | null;
    hunkDisabledReason?: string | null;
    hunkIdentityKey?: string;
    onRequestHunkAction?: (target: HunkHeaderTarget, action: HunkAction) => void;
  }

  let {
    isLoading,
    activeBasis,
    isBasisSwitchable = activeBasis !== 'Commit',
    basisAvailability,
    activeError,
    hasController,
    activeDiff,
    activeViewMode,
    activeIgnoreWhitespace,
    controllerState,
    splitSlotContext,
    resolvePreview,
    coordinatedImageReleasePreview,
    previewSources,
    imageSlot,
    metadataSlot,
    binarySlot,
    splitSlot,
    viewportHeight,
    rowHeight,
    overscan,
    initialScrollTop,
    scrollAnchor = null,
    onScrollAnchorChange,
    onRetryLoad,
    onSelectBasis,
    onSelectViewMode,
    onExpandChunk,
    hunkActionsEnabled = false,
    hunkActionBusy = false,
    pendingHunkKey = null,
    hunkAllowedActions = undefined,
    hunkUntrackedDiscardHint = null,
    hunkDisabledReason = null,
    hunkIdentityKey = undefined,
    onRequestHunkAction,
  }: DiffViewerBodyProps = $props();

  // 浏览器运行时按需懒加载默认 ImageDiff / MetadataDiff / SplitDiff（SSR 阶段保持回退卡片确保 10E.1 兼容）
  let LoadedImageDiff = $state<Component<ImageDiffProps> | null>(null);
  let LoadedMetadataDiff = $state<Component<MetadataDiffProps> | null>(null);
  let LoadedSplitDiff = $state<Component<SplitDiffProps> | null>(cachedSplitDiff);
  let imageDiffLoading = false;
  let metadataDiffLoading = false;
  let splitDiffLoading = false;
  let componentAlive = true;

  onDestroy(() => {
    componentAlive = false;
  });

  $effect(() => {
    const currentDiff = activeDiff;
    const kind = currentDiff?.kind ?? null;
    const isPureMeta = currentDiff !== null && isPureMetadataDiff(currentDiff);
    const hasImageSlot = imageSlot !== undefined;
    const hasMetadataSlot = metadataSlot !== undefined;
    const hasSplitSlot = splitSlot !== undefined;
    const isSplitTextView =
      activeViewMode === 'split' &&
      currentDiff !== null &&
      kind !== 'Image' &&
      kind !== 'Binary' &&
      !isPureMeta;

    if (kind === 'Image' && !hasImageSlot && LoadedImageDiff === null && !imageDiffLoading) {
      imageDiffLoading = true;
      void import('./ImageDiff.svelte')
        .then((mod) => {
          if (componentAlive) {
            LoadedImageDiff = mod.default;
          }
        })
        .catch(() => {
          // 动态加载失败时保留回退卡片展示，不中断视图渲染
        })
        .finally(() => {
          imageDiffLoading = false;
        });
    }

    if (isPureMeta && !hasMetadataSlot && LoadedMetadataDiff === null && !metadataDiffLoading) {
      metadataDiffLoading = true;
      void import('./MetadataDiff.svelte')
        .then((mod) => {
          if (componentAlive) {
            LoadedMetadataDiff = mod.default;
          }
        })
        .catch(() => {
          // 动态加载失败时保留回退卡片展示，不中断视图渲染
        })
        .finally(() => {
          metadataDiffLoading = false;
        });
    }

    if (isSplitTextView && !hasSplitSlot && LoadedSplitDiff === null && !splitDiffLoading) {
      splitDiffLoading = true;
      void import('./SplitDiff.svelte')
        .then((mod) => {
          cachedSplitDiff = mod.default;
          if (componentAlive) {
            LoadedSplitDiff = mod.default;
          }
        })
        .catch(() => {
          // 动态加载失败或受限宿主下保留回退卡片展示，不中断视图渲染
        })
        .finally(() => {
          splitDiffLoading = false;
        });
    }
  });
</script>

<!-- 主内容区：按加载/错误/空态与 DiffKind 分发至对应视图或预留渲染槽 -->
<div class="diff-viewer-body" data-testid="diff-viewer-body">
  {#if isLoading && activeDiff === null}
    <div class="state-card" data-testid="diff-viewer-loading" role="status" aria-live="polite">
      正在加载 {activeBasis} Diff...
    </div>
  {:else if activeError !== null}
    <div
      class="state-card state-card-error"
      data-testid="diff-viewer-error"
      data-error-code={activeError.code}
      role="alert"
    >
      <div class="state-card-header">
        <strong>无法读取 Diff [{activeError.code}]</strong>
        {#if hasController}
          <button
            type="button"
            class="card-action-btn"
            data-testid="diff-retry-button"
            onclick={onRetryLoad}
          >
            重试
          </button>
        {/if}
      </div>
      <p class="state-card-desc">{activeError.message}</p>
    </div>
  {:else if activeDiff === null}
    <div class="state-card state-card-empty" data-testid="diff-viewer-empty">
      请从左侧文件列表选择变更文件以查看差异。
    </div>
  {:else if activeDiff.kind === 'Image'}
    {#if imageSlot}
      <div class="slot-host" data-testid="diff-slot-image">
        {@render imageSlot(activeDiff)}
      </div>
    {:else if LoadedImageDiff !== null}
      <div class="slot-host" data-testid="diff-fallback-image" aria-label="图片变更摘要">
        <LoadedImageDiff
          diff={activeDiff}
          {resolvePreview}
          releasePreview={coordinatedImageReleasePreview}
          {previewSources}
        />
      </div>
    {:else}
      <article class="fallback-card" data-testid="diff-fallback-image" aria-label="图片变更摘要">
        <h3 class="fallback-title">图片差异预览槽（Image）</h3>
        <p class="fallback-desc">
          当前文件为图片资源（{activeDiff.displayPath}），完整新旧可视化对比将由图片对比视图提供。
        </p>
        <dl class="meta-kv-list">
          <dt>旧版本</dt>
          <dd data-testid="diff-image-old-summary">
            {formatImageSideSummary(activeDiff.imageDiff?.oldSide ?? null)}
          </dd>
          <dt>新版本</dt>
          <dd data-testid="diff-image-new-summary">
            {formatImageSideSummary(activeDiff.imageDiff?.newSide ?? null)}
          </dd>
          <dt>对比基准</dt>
          <dd>{activeDiff.basis}</dd>
        </dl>
      </article>
    {/if}
  {:else if isPureMetadataDiff(activeDiff)}
    {#if metadataSlot}
      <div class="slot-host slot-host-metadata" data-testid="diff-slot-metadata">
        {@render metadataSlot(activeDiff)}
      </div>
    {:else if LoadedMetadataDiff !== null}
      <div
        class="slot-host slot-host-metadata"
        data-testid="diff-fallback-metadata"
        data-metadata-kind={activeDiff.kind}
        data-metadata-compound={isCompoundPureMetadataDiff(activeDiff) ? 'true' : 'false'}
        aria-label="文件元数据变更卡片"
      >
        <LoadedMetadataDiff diff={activeDiff} />
      </div>
    {:else}
      <div class="slot-host slot-host-metadata">
        <article
          class="fallback-card"
          data-testid="diff-fallback-metadata"
          data-metadata-kind={activeDiff.kind}
          data-metadata-compound={isCompoundPureMetadataDiff(activeDiff) ? 'true' : 'false'}
          aria-label="文件元数据变更卡片"
        >
          <h3 class="fallback-title">
            {#if isCompoundPureMetadataDiff(activeDiff)}
              纯文件重命名与权限变更（无内容差异）
            {:else if activeDiff.kind === 'ModeOnly'}
              文件权限变更（ModeOnly）
            {:else}
              纯文件重命名（RenameOnly）
            {/if}
          </h3>
          <p class="fallback-desc">
            {#if isCompoundPureMetadataDiff(activeDiff)}
              文件内容 100% 相同，仅文件路径重命名且 Git 文件模式同步变更，不生成虚假文本 Hunk。
            {:else if activeDiff.kind === 'ModeOnly'}
              文件内容未发生变化，仅 Git 文件模式发生变更，不生成虚假文本 Hunk。
            {:else}
              文件内容 100% 相同，仅文件路径发生重命名，不生成虚假文本 Hunk。
            {/if}
          </p>
          <dl class="meta-kv-list">
            {#if activeDiff.oldPath !== null || activeDiff.newPath !== null}
              <dt>路径变更</dt>
              <dd
                class="diff-content"
                data-testid="diff-metadata-path-change"
                data-allow-contextmenu="true"
              >
                {activeDiff.oldPath ?? '(无)'} → {activeDiff.newPath ?? '(无)'}
              </dd>
            {/if}
            {#if activeDiff.oldMode !== null || activeDiff.newMode !== null}
              <dt>模式变更</dt>
              <dd
                class="diff-content"
                data-testid="diff-metadata-mode-change"
                data-allow-contextmenu="true"
              >
                {describeGitFileMode(activeDiff.oldMode)} → {describeGitFileMode(activeDiff.newMode)}
              </dd>
            {/if}
            <dt>对比基准</dt>
            <dd>{activeDiff.basis}</dd>
          </dl>
        </article>
      </div>
    {/if}
  {:else if activeDiff.kind === 'Binary'}
    {#if binarySlot}
      <div class="slot-host" data-testid="diff-slot-binary">
        {@render binarySlot(activeDiff)}
      </div>
    {:else}
      <article class="fallback-card" data-testid="diff-fallback-binary" aria-label="二进制文件差异摘要">
        <h3 class="fallback-title">二进制文件变更（Binary）</h3>
        <p class="fallback-desc" data-testid="diff-binary-summary-text">
          {activeDiff.contentText ?? '该文件为二进制内容，已省略原始文本 Diff。'}
        </p>
        <dl class="meta-kv-list">
          <dt>文件体积</dt>
          <dd>{formatByteSize(activeDiff.totalBytes)}</dd>
          {#if activeDiff.oldMode !== null || activeDiff.newMode !== null}
            <dt>文件模式</dt>
            <dd>
              {describeGitFileMode(activeDiff.oldMode)} → {describeGitFileMode(activeDiff.newMode)}
            </dd>
          {/if}
          <dt>对比基准</dt>
          <dd>{activeDiff.basis}</dd>
        </dl>
      </article>
    {/if}
  {:else if activeViewMode === 'split'}
    {#if splitSlot && splitSlotContext !== null}
      <div class="slot-host" data-testid="diff-slot-split">
        {@render splitSlot(splitSlotContext)}
      </div>
    {:else if LoadedSplitDiff !== null}
      <div class="slot-host" data-testid="diff-default-split">
        <LoadedSplitDiff
          diff={activeDiff}
          highlightedLines={controllerState?.highlightedLines}
          expandedChunks={controllerState?.expandedChunks}
          expandingChunkKeys={controllerState?.expandingChunkKeys}
          chunkErrors={controllerState?.chunkErrors}
          {onExpandChunk}
          {basisAvailability}
          onSwitchBasis={isBasisSwitchable ? onSelectBasis : undefined}
          {viewportHeight}
          {rowHeight}
          {overscan}
          {initialScrollTop}
          {scrollAnchor}
          {onScrollAnchorChange}
          highlightPending={controllerState?.highlightPending ?? false}
          highlightLanguage={controllerState?.highlightLanguage}
          ignoreWhitespace={activeIgnoreWhitespace}
          {hunkActionsEnabled}
          {hunkActionBusy}
          {pendingHunkKey}
          {hunkAllowedActions}
          {hunkUntrackedDiscardHint}
          {hunkDisabledReason}
          {hunkIdentityKey}
          {onRequestHunkAction}
        />
      </div>
    {:else}
      <article class="fallback-card" data-testid="diff-fallback-split" aria-label="Split Diff 预留视图">
        <h3 class="fallback-title">Split 左右对齐视图槽</h3>
        <p class="fallback-desc">
          当前 Split 视图尚未就绪或加载失败，可先切回 Unified 视图查看完整文本差异。
        </p>
        <div class="fallback-actions">
          <button
            type="button"
            class="card-action-btn"
            data-testid="diff-fallback-switch-unified"
            onclick={() => onSelectViewMode('unified')}
          >
            切回 Unified 视图
          </button>
        </div>
      </article>
    {/if}
  {:else}
    <UnifiedDiff
      diff={activeDiff}
      highlightedLines={controllerState?.highlightedLines}
      expandedChunks={controllerState?.expandedChunks}
      expandingChunkKeys={controllerState?.expandingChunkKeys}
      chunkErrors={controllerState?.chunkErrors}
      {onExpandChunk}
      {basisAvailability}
      onSwitchBasis={isBasisSwitchable ? onSelectBasis : undefined}
      {viewportHeight}
      {rowHeight}
      {overscan}
      {initialScrollTop}
      {scrollAnchor}
      {onScrollAnchorChange}
      highlightPending={controllerState?.highlightPending ?? false}
      highlightLanguage={controllerState?.highlightLanguage}
      ignoreWhitespace={activeIgnoreWhitespace}
      {hunkActionsEnabled}
      {hunkActionBusy}
      {pendingHunkKey}
      {hunkAllowedActions}
      {hunkUntrackedDiscardHint}
      {hunkDisabledReason}
      {hunkIdentityKey}
      {onRequestHunkAction}
    />
  {/if}
</div>

<style>
  .diff-viewer-body {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }

  .slot-host {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }

  .slot-host-metadata {
    overflow-y: auto;
    overflow-x: hidden;
    overscroll-behavior: contain;
  }

  .state-card,
  .fallback-card {
    margin: var(--space-3);
    padding: var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    color: var(--text-primary);
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    min-width: 0;
    overflow-y: auto;
    overflow-x: hidden;
  }

  .state-card-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-color: var(--border-strong);
  }

  .state-card-empty {
    color: var(--text-muted);
  }

  .state-card-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .state-card-desc,
  .fallback-desc {
    margin: 0;
    font-size: var(--font-size-sm);
    color: var(--text-secondary);
  }

  .state-card-error .state-card-desc {
    color: var(--status-error-text);
  }

  .fallback-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .fallback-actions {
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }

  .card-action-btn {
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .card-action-btn:hover {
    background: var(--bg-surface-hover);
  }

  .card-action-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .meta-kv-list {
    display: grid;
    grid-template-columns: minmax(0, var(--meta-label-width)) minmax(0, 1fr);
    gap: var(--space-1) var(--space-3);
    margin: 0;
    min-width: 0;
    font-size: var(--font-size-sm);
  }

  .meta-kv-list dt {
    color: var(--text-muted);
    font-weight: 500;
    min-width: 0;
  }

  .meta-kv-list dd {
    margin: 0;
    min-width: 0;
    font-family: var(--font-mono);
    color: var(--text-primary);
    overflow-wrap: anywhere;
    word-break: break-word;
    user-select: text;
    -webkit-user-select: text;
  }
</style>
