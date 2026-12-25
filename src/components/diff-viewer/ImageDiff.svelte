<script module lang="ts">
  // 纯逻辑已按职责拆分至同级 .ts 模块，此处保留原具名导出与模块作用域绑定
  import * as __mod_imagePreviewModel from './imagePreviewModel';
  import type {
    ImagePreviewRequestContext,
    ImagePreviewPayloadMetadata,
    ResolvePreviewResult,
    ImagePreviewResolvedSource,
    ImagePreviewSourceInput,
    ImagePreviewResolver,
    ImagePreviewReleaser,
    SvgSecurityValidationResult,
    ImagePreviewAuditResult,
    ImageDeltaSummary,
    ImageDiffProps,
    ImagePreviewSideStatus,
    ImagePreviewStaleDropReason,
    ImagePreviewSideState,
    ImagePreviewSessionContext,
    ImagePreviewSessionState,
    ImagePreviewSessionManagerOptions,
    ImagePreviewSessionManager,
    ImageMixedHeaderMeta,
  } from './imagePreviewModel';
  import * as __mod_imagePreviewEncoding from './imagePreviewEncoding';
  import * as __mod_imagePreviewAudit from './imagePreviewAudit';
  import * as __mod_imagePreviewSessionSupport from './imagePreviewSessionSupport';
  import * as __mod_imagePreviewSession from './imagePreviewSession';
  export const SUPPORTED_IMAGE_FORMATS = __mod_imagePreviewModel.SUPPORTED_IMAGE_FORMATS;
  export const formatImageByteDelta = __mod_imagePreviewModel.formatImageByteDelta;
  export const computeImageDeltaSummary = __mod_imagePreviewModel.computeImageDeltaSummary;
  export const defaultReleaseImagePreview = __mod_imagePreviewModel.defaultReleaseImagePreview;
  export const isSupportedImageFormat = __mod_imagePreviewEncoding.isSupportedImageFormat;
  export const sanitizeOrValidateSvgPayload = __mod_imagePreviewAudit.sanitizeOrValidateSvgPayload;
  export const auditImagePreviewPayload = __mod_imagePreviewAudit.auditImagePreviewPayload;
  export const isSafeImagePreviewSource = __mod_imagePreviewAudit.isSafeImagePreviewSource;
  const formatSideMetaLine = __mod_imagePreviewSessionSupport.formatSideMetaLine;
  const buildImageMixedHeaderMeta = __mod_imagePreviewSessionSupport.buildImageMixedHeaderMeta;
  const evaluateSideSynchronously = __mod_imagePreviewSessionSupport.evaluateSideSynchronously;
  const isSessionAlignedWithDiff = __mod_imagePreviewSessionSupport.isSessionAlignedWithDiff;
  export const createImagePreviewSessionManager = __mod_imagePreviewSession.createImagePreviewSessionManager;
  export type {
    ImagePreviewRequestContext,
    ImagePreviewPayloadMetadata,
    ResolvePreviewResult,
    ImagePreviewResolvedSource,
    ImagePreviewSourceInput,
    ImagePreviewResolver,
    ImagePreviewReleaser,
    SvgSecurityValidationResult,
    ImagePreviewAuditResult,
    ImageDeltaSummary,
    ImageDiffProps,
    ImagePreviewSideStatus,
    ImagePreviewStaleDropReason,
    ImagePreviewSideState,
    ImagePreviewSessionContext,
    ImagePreviewSessionState,
    ImagePreviewSessionManagerOptions,
    ImagePreviewSessionManager,
  };
</script>

<script lang="ts">
  // 图片差异并排对比视图组件：仅用安全 <img> 展示六类图片，严格拦截脚本/外链并管理预览句柄生命周期
  import { untrack } from 'svelte';

  let {
    diff,
    resolvePreview,
    releasePreview,
    previewSources,
  }: ImageDiffProps = $props();

  let managerState = $state<ImagePreviewSessionState | null>(null);
  let activeManager = $state.raw<ImagePreviewSessionManager | null>(null);
  let localImageErrors = $state<{ old: string | null; new: string | null }>({
    old: null,
    new: null,
  });

  const deltaSummary = $derived<ImageDeltaSummary>(computeImageDeltaSummary(diff.imageDiff));
  const mixedMeta = $derived<ImageMixedHeaderMeta>(buildImageMixedHeaderMeta(diff));

  const syncOldSide = $derived<ImagePreviewSideState>(
    evaluateSideSynchronously('old', diff.imageDiff?.oldSide ?? null, diff, previewSources),
  );
  const syncNewSide = $derived<ImagePreviewSideState>(
    evaluateSideSynchronously('new', diff.imageDiff?.newSide ?? null, diff, previewSources),
  );

  // 客户端挂载时创建预览会话管理器并在卸载时自动释放全部 previewHandle 与 Object URL
  $effect(() => {
    const currentResolver = resolvePreview;
    const currentReleaser = releasePreview;

    const manager = createImagePreviewSessionManager({
      resolvePreview: currentResolver,
      releasePreview: currentReleaser,
    });
    activeManager = manager;

    const unsubscribe = manager.subscribe((nextState) => {
      untrack(() => {
        managerState = nextState;
      });
    });

    untrack(() => {
      managerState = manager.getState();
    });

    return () => {
      unsubscribe();
      untrack(() => {
        if (activeManager === manager) {
          activeManager = null;
        }
      });
      void manager.dispose();
    };
  });

  // 同步当前 diff 与 previewSources 至会话管理器：文件/基准/版本变更时自动释放旧句柄并拦截迟到响应
  $effect(() => {
    const currentManager = activeManager;
    const currentDiff = diff;
    const currentSources = previewSources;
    // 显式追踪完整身份字段变化，确保任一版本、路径、基准或句柄变更均即时触发重同步
    const _repoId = currentDiff.repoId;
    const _repoPath = currentDiff.repoPath;
    const _basis = currentDiff.basis;
    const _stateVersion = currentDiff.stateVersion;
    const _indexVersion = currentDiff.indexVersion;
    const _sourceFingerprint = currentDiff.sourceFingerprint;
    const _contentText = currentDiff.contentText;
    const _oldFp = currentDiff.imageDiff?.oldSide?.fingerprint ?? null;
    const _oldHandle = currentDiff.imageDiff?.oldSide?.previewHandle ?? null;
    const _oldFormat = currentDiff.imageDiff?.oldSide?.format ?? null;
    const _newFp = currentDiff.imageDiff?.newSide?.fingerprint ?? null;
    const _newHandle = currentDiff.imageDiff?.newSide?.previewHandle ?? null;
    const _newFormat = currentDiff.imageDiff?.newSide?.format ?? null;

    void _repoId;
    void _repoPath;
    void _basis;
    void _stateVersion;
    void _indexVersion;
    void _sourceFingerprint;
    void _contentText;
    void _oldFp;
    void _oldHandle;
    void _oldFormat;
    void _newFp;
    void _newHandle;
    void _newFormat;

    untrack(() => {
      localImageErrors = { old: null, new: null };
      if (currentManager !== null) {
        void currentManager.sync(currentDiff, currentSources);
      }
    });
  });

  const effectiveOldSide = $derived.by<ImagePreviewSideState>(() => {
    const base =
      managerState !== null && isSessionAlignedWithDiff(managerState, diff)
        ? managerState.oldSide
        : syncOldSide;
    if (localImageErrors.old !== null && base.status === 'ready') {
      return {
        ...base,
        status: 'error',
        src: null,
        errorMessage: localImageErrors.old,
      };
    }
    return base;
  });

  const effectiveNewSide = $derived.by<ImagePreviewSideState>(() => {
    const base =
      managerState !== null && isSessionAlignedWithDiff(managerState, diff)
        ? managerState.newSide
        : syncNewSide;
    if (localImageErrors.new !== null && base.status === 'ready') {
      return {
        ...base,
        status: 'error',
        src: null,
        errorMessage: localImageErrors.new,
      };
    }
    return base;
  });

  const changeKindLabel = $derived.by<string>(() => {
    switch (deltaSummary.changeKind) {
      case 'added':
        return '新增图片 (Added)';
      case 'deleted':
        return '已删除图片 (Deleted)';
      case 'modified':
        return '图片变更 (Modified)';
      case 'empty':
        return '无图片数据';
    }
  });

  function handleSideImageError(side: 'old' | 'new', previewHandle: string | null): void {
    const errorMsg = '图片加载失败或文件已损坏，已切换为受控错误提示。';
    if (activeManager !== null) {
      activeManager.markImageLoadError(side, previewHandle, errorMsg);
    } else {
      localImageErrors = {
        ...localImageErrors,
        [side]: errorMsg,
      };
    }
  }
</script>

<section
  class="image-diff-viewer"
  data-testid="image-diff-viewer"
  data-basis={diff.basis}
  data-change-kind={deltaSummary.changeKind}
  aria-label="图片差异并排对比视图"
>
  <!-- 顶部变化摘要条：变更状态、尺寸变化、字节体积增减与混合改动元信息徽标 -->
  <header class="image-diff-header" data-testid="image-diff-delta-summary">
    <div class="image-summary-primary">
      <span
        class={[
          'change-kind-badge',
          deltaSummary.changeKind === 'added' && 'change-kind-added',
          deltaSummary.changeKind === 'deleted' && 'change-kind-deleted',
          deltaSummary.changeKind === 'modified' && 'change-kind-modified',
        ]}
        data-testid="image-diff-change-badge"
      >
        {changeKindLabel}
      </span>
      <span class="basis-pill" data-testid="image-diff-basis-badge">{diff.basis}</span>
      <span class="delta-metric" data-testid="image-diff-dimension-delta">
        尺寸：{deltaSummary.dimensionChangeText}
      </span>
      <span class="delta-metric" data-testid="image-diff-byte-delta">
        体积：{deltaSummary.byteDeltaText}
      </span>
    </div>

    {#if mixedMeta.hasRename || mixedMeta.hasModeChange}
      <div class="mixed-meta-row" data-testid="image-diff-mixed-meta">
        {#if mixedMeta.renameText !== null}
          <span class="mixed-meta-badge mixed-meta-rename" data-testid="image-diff-meta-rename">
            重命名：{mixedMeta.renameText}
          </span>
        {/if}
        {#if mixedMeta.modeChangeText !== null}
          <span class="mixed-meta-badge mixed-meta-mode" data-testid="image-diff-meta-mode">
            权限变更：{mixedMeta.modeChangeText}
          </span>
        {/if}
      </div>
    {/if}
  </header>

  <!-- 左右双栏并排对比面板 -->
  <div class="image-diff-panels">
    <!-- 旧版本面板 -->
    <article
      class="image-side-panel"
      data-testid="image-diff-old-panel"
      data-side="old"
      data-side-status={effectiveOldSide.status}
      aria-label="旧版本图片对比面板"
    >
      <header class="side-panel-header">
        <div class="side-title-row">
          <strong class="side-title">旧版本 (Old)</strong>
          {#if deltaSummary.changeKind === 'deleted'}
            <span class="side-state-tag side-state-deleted">Deleted</span>
          {:else if deltaSummary.changeKind === 'added'}
            <span class="side-state-tag side-state-missing">缺侧</span>
          {/if}
        </div>
        <span class="side-meta-text" data-testid="image-diff-old-meta">
          {#if effectiveOldSide.metadata !== null}
            {formatSideMetaLine(effectiveOldSide.metadata)}
          {:else}
            旧版本不存在（Added）
          {/if}
        </span>
      </header>

      <div class="side-stage">
        {#if effectiveOldSide.status === 'missing'}
          <div class="side-notice side-notice-missing" data-testid="image-diff-missing-old">
            <strong class="notice-title">新增图片（Added）</strong>
            <p class="notice-desc">当前对比基准下旧版本不存在，不伪造旧侧图片内容。</p>
          </div>
        {:else if effectiveOldSide.status === 'blocked'}
          <div
            class="side-notice side-notice-blocked"
            data-testid="image-diff-security-blocked-old"
            role="alert"
          >
            <strong class="notice-title">已拦截不安全图片预览</strong>
            <p class="notice-desc">
              {effectiveOldSide.errorMessage ?? '该图片包含受禁脚本或外部资源引用，已阻止渲染。'}
            </p>
          </div>
        {:else if effectiveOldSide.status === 'error'}
          <div
            class="side-notice side-notice-error"
            data-testid="image-diff-side-error-old"
            role="alert"
          >
            <strong class="notice-title">旧版本预览不可用</strong>
            <p class="notice-desc">
              {effectiveOldSide.errorMessage ?? '图片已损坏或超出预览上限，已安全禁用预览。'}
            </p>
          </div>
        {:else if effectiveOldSide.status === 'loading'}
          <div
            class="side-notice side-notice-loading"
            data-testid="image-diff-loading-old"
            role="status"
            aria-live="polite"
          >
            正在安全加载旧版本图片预览...
          </div>
        {:else if effectiveOldSide.status === 'ready' && effectiveOldSide.src !== null}
          <div class="preview-frame">
            <img
              class="preview-image"
              data-testid="image-diff-img-old"
              src={effectiveOldSide.src}
              alt={`旧版本图片预览：${diff.displayPath}`}
              decoding="async"
              referrerpolicy="no-referrer"
              onerror={() => handleSideImageError('old', effectiveOldSide.previewHandle)}
            />
          </div>
        {:else}
          <div class="side-notice side-notice-idle" data-testid="image-diff-placeholder-old">
            已识别旧版本图片元数据，等待安全预览句柄加载。
          </div>
        {/if}
      </div>
    </article>

    <!-- 新版本面板 -->
    <article
      class="image-side-panel"
      data-testid="image-diff-new-panel"
      data-side="new"
      data-side-status={effectiveNewSide.status}
      aria-label="新版本图片对比面板"
    >
      <header class="side-panel-header">
        <div class="side-title-row">
          <strong class="side-title">新版本 (New)</strong>
          {#if deltaSummary.changeKind === 'added'}
            <span class="side-state-tag side-state-added">Added</span>
          {:else if deltaSummary.changeKind === 'deleted'}
            <span class="side-state-tag side-state-missing">缺侧</span>
          {/if}
        </div>
        <span class="side-meta-text" data-testid="image-diff-new-meta">
          {#if effectiveNewSide.metadata !== null}
            {formatSideMetaLine(effectiveNewSide.metadata)}
          {:else}
            新版本不存在（Deleted）
          {/if}
        </span>
      </header>

      <div class="side-stage">
        {#if effectiveNewSide.status === 'missing'}
          <div class="side-notice side-notice-missing" data-testid="image-diff-missing-new">
            <strong class="notice-title">已删除图片（Deleted）</strong>
            <p class="notice-desc">当前对比基准下新版本不存在，不伪造新侧图片内容。</p>
          </div>
        {:else if effectiveNewSide.status === 'blocked'}
          <div
            class="side-notice side-notice-blocked"
            data-testid="image-diff-security-blocked-new"
            role="alert"
          >
            <strong class="notice-title">已拦截不安全图片预览</strong>
            <p class="notice-desc">
              {effectiveNewSide.errorMessage ?? '该图片包含受禁脚本或外部资源引用，已阻止渲染。'}
            </p>
          </div>
        {:else if effectiveNewSide.status === 'error'}
          <div
            class="side-notice side-notice-error"
            data-testid="image-diff-side-error-new"
            role="alert"
          >
            <strong class="notice-title">新版本预览不可用</strong>
            <p class="notice-desc">
              {effectiveNewSide.errorMessage ?? '图片已损坏或超出预览上限，已安全禁用预览。'}
            </p>
          </div>
        {:else if effectiveNewSide.status === 'loading'}
          <div
            class="side-notice side-notice-loading"
            data-testid="image-diff-loading-new"
            role="status"
            aria-live="polite"
          >
            正在安全加载新版本图片预览...
          </div>
        {:else if effectiveNewSide.status === 'ready' && effectiveNewSide.src !== null}
          <div class="preview-frame">
            <img
              class="preview-image"
              data-testid="image-diff-img-new"
              src={effectiveNewSide.src}
              alt={`新版本图片预览：${diff.displayPath}`}
              decoding="async"
              referrerpolicy="no-referrer"
              onerror={() => handleSideImageError('new', effectiveNewSide.previewHandle)}
            />
          </div>
        {:else}
          <div class="side-notice side-notice-idle" data-testid="image-diff-placeholder-new">
            已识别新版本图片元数据，等待安全预览句柄加载。
          </div>
        {/if}
      </div>
    </article>
  </div>
</section>

<style>
  .image-diff-viewer {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    min-width: 0;
    overflow: auto;
    padding: var(--space-3);
    gap: var(--space-3);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
  }

  .image-diff-header {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .image-summary-primary,
  .mixed-meta-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }

  .change-kind-badge,
  .basis-pill,
  .side-state-tag {
    display: inline-flex;
    align-items: center;
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .change-kind-added,
  .side-state-added {
    background: var(--diff-add-bg);
    color: var(--diff-add-text);
    border-color: var(--border-strong);
  }

  .change-kind-deleted,
  .side-state-deleted {
    background: var(--diff-del-bg);
    color: var(--diff-del-text);
    border-color: var(--border-strong);
  }

  .change-kind-modified {
    background: var(--bg-selected);
    color: var(--text-primary);
    border-color: var(--accent-primary);
  }

  .side-state-missing {
    background: var(--bg-surface-hover);
    color: var(--text-muted);
  }

  .delta-metric {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
  }

  .mixed-meta-badge {
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .mixed-meta-rename {
    background: var(--bg-selected);
    color: var(--text-primary);
  }

  .mixed-meta-mode {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .image-diff-panels {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(100%, var(--image-preview-min-height)), 1fr));
    gap: var(--space-3);
    flex: 1;
    min-height: 0;
  }

  .image-side-panel {
    display: flex;
    flex-direction: column;
    min-width: 0;
    min-height: 0;
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    overflow: hidden;
  }

  .side-panel-header {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-toolbar);
    flex-shrink: 0;
  }

  .side-title-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .side-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .side-meta-text {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    word-break: break-word;
    user-select: text;
    -webkit-user-select: text;
  }

  .side-stage {
    display: flex;
    flex: 1;
    align-items: center;
    justify-content: center;
    min-height: var(--image-preview-min-height);
    padding: var(--space-3);
    background-color: var(--image-checker-a);
    background-image:
      linear-gradient(45deg, var(--image-checker-b) 25%, transparent 25%),
      linear-gradient(-45deg, var(--image-checker-b) 25%, transparent 25%),
      linear-gradient(45deg, transparent 75%, var(--image-checker-b) 75%),
      linear-gradient(-45deg, transparent 75%, var(--image-checker-b) 75%);
    background-size: var(--image-checker-size) var(--image-checker-size);
    background-position:
      0 0,
      0 calc(var(--image-checker-size) / 2),
      calc(var(--image-checker-size) / 2) calc(var(--image-checker-size) / -2),
      calc(var(--image-checker-size) / -2) 0;
  }

  .preview-frame {
    display: flex;
    align-items: center;
    justify-content: center;
    width: 100%;
    height: 100%;
    min-width: 0;
    min-height: 0;
  }

  .preview-image {
    display: block;
    max-width: 100%;
    max-height: var(--image-preview-max-height);
    object-fit: contain;
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: transparent;
  }

  .side-notice {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    width: 100%;
    padding: var(--space-3);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
  }

  .side-notice-missing,
  .side-notice-idle,
  .side-notice-loading {
    background: var(--bg-surface);
    color: var(--text-secondary);
  }

  .side-notice-blocked {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--border-strong);
  }

  .side-notice-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-color: var(--border-strong);
  }

  .notice-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .notice-desc {
    margin: 0;
    font-size: var(--font-size-xs);
    word-break: break-word;
  }
</style>
