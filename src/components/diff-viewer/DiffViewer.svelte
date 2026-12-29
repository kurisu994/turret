<script module lang="ts">
  // 纯逻辑已按职责拆分至同级 .ts 模块，此处保留原具名导出与模块作用域绑定
  import * as __mod_diffViewerModel from './diffViewerModel';
  import type {
    DiffViewMode,
    DiffFetcher,
    DiffSelectionTarget,
    DiffResponseValidationFailureReason,
    DiffResponseValidationResult,
    ExpectedDiffResponseContext,
    DiffViewerSplitSlotContext,
    DiffHeaderMetaSummary,
    DiffViewerState,
    DiffViewerControllerOptions,
    DiffViewerController,
  } from './diffViewerModel';
  import * as __mod_diffViewerController from './diffViewerController';
  import * as __mod_diffBasisModel from './diffBasisModel';
  import type {
    DiffBasisAvailability,
    DiffBasisDescriptor,
    EmptyDiffBasisGuidance,
  } from './diffBasisModel';
  import type { DiffBasis, DiffChunkSlice, DiffResponse } from '$lib/ipc';
  import type { ImagePreviewReleaser } from './imagePreviewModel';
  import {
    DEFAULT_DIFF_OVERSCAN,
    DEFAULT_DIFF_ROW_HEIGHT,
    DEFAULT_DIFF_VIEWPORT_HEIGHT,
    type DiffScrollAnchor,
  } from './unifiedDiffFormat';
  export const extractDiffPreviewHandles = __mod_diffViewerModel.extractDiffPreviewHandles;
  const defaultDiffReleasePreview = __mod_diffViewerModel.defaultDiffReleasePreview;
  export const isPureMetadataDiff = __mod_diffViewerModel.isPureMetadataDiff;
  export const isCompoundPureMetadataDiff = __mod_diffViewerModel.isCompoundPureMetadataDiff;
  export const defaultDiffFetcher = __mod_diffViewerModel.defaultDiffFetcher;
  export const validateDiffResponse = __mod_diffViewerModel.validateDiffResponse;
  export const describeGitFileMode = __mod_diffViewerModel.describeGitFileMode;
  export const getDiffKindLabel = __mod_diffViewerModel.getDiffKindLabel;
  export const buildDiffHeaderMeta = __mod_diffViewerModel.buildDiffHeaderMeta;
  export const formatImageSideSummary = __mod_diffViewerModel.formatImageSideSummary;
  export const evaluateDiffBasisAvailability = __mod_diffBasisModel.evaluateDiffBasisAvailability;
  export const describeDiffBasis = __mod_diffBasisModel.describeDiffBasis;
  export const buildEmptyDiffBasisGuidance = __mod_diffBasisModel.buildEmptyDiffBasisGuidance;
  export const createDiffViewerController = __mod_diffViewerController.createDiffViewerController;
  export type {
    DiffBasisAvailability,
    DiffBasisDescriptor,
    EmptyDiffBasisGuidance,
    DiffViewMode,
    DiffFetcher,
    DiffSelectionTarget,
    DiffResponseValidationFailureReason,
    DiffResponseValidationResult,
    ExpectedDiffResponseContext,
    DiffViewerSplitSlotContext,
    DiffHeaderMetaSummary,
    DiffViewerState,
    DiffViewerControllerOptions,
    DiffViewerController,
  };
</script>

<script lang="ts">
  // Diff 检视器主组件：控制器生命周期、受控/非受控状态同步、图片句柄清理与展示子组件组装
  import { untrack } from 'svelte';
  import { createControlledPreviewHandleCoordinator } from './diffPreviewHandles';
  import {
    computeControlledImageHandlesKey,
    createDiffViewerPropSyncState,
    resolveEffectiveDiffBasis,
    resolveEffectiveIgnoreWhitespace,
    resolveEffectiveViewMode,
    syncDiffViewerTargetAndOptions,
    syncDiffViewerViewMode,
    type DiffViewerProps,
  } from './diffViewerPropSync';
  import DiffViewerToolbar from './DiffViewerToolbar.svelte';
  import DiffViewerBody from './DiffViewerBody.svelte';

  let {
    controller,
    target,
    fileStatus = null,
    diff,
    initialBasis,
    initialIgnoreWhitespace,
    initialViewMode,
    basis,
    ignoreWhitespace,
    viewMode,
    theme = 'light',
    fetcher,
    shikiClient,
    viewportHeight = DEFAULT_DIFF_VIEWPORT_HEIGHT,
    rowHeight = DEFAULT_DIFF_ROW_HEIGHT,
    overscan = DEFAULT_DIFF_OVERSCAN,
    initialScrollTop = 0,
    onBasisChange,
    onIgnoreWhitespaceChange,
    onViewModeChange,
    onExpandChunk,
    resolvePreview,
    releasePreview,
    previewSources,
    imageSlot,
    metadataSlot,
    binarySlot,
    splitSlot,
  }: DiffViewerProps = $props();

  let ownedController = $state<DiffViewerController | null>(null);
  let controllerVersion = $state<number>(0);

  // 无控制器纯展示模式下的本地非受控状态覆盖，避免旧 prop 阻止用户切回
  let localBasisOverride = $state<DiffBasis | null>(null);
  let localIgnoreWhitespaceOverride = $state<boolean | null>(null);
  let localViewModeOverride = $state<DiffViewMode | null>(null);

  // Unified ↔ Split 切换期间保留的逻辑滚动锚点（绑定当前 Diff 身份，切文件/切基准/换指纹自动失效）
  let savedScrollAnchor = $state<DiffScrollAnchor | null>(null);
  let savedScrollAnchorIdentity = $state<string>('');

  const propSyncState = createDiffViewerPropSyncState();

  // 严格受控模式判定：外部同时提供值与更新回调时，由外部状态作为唯一权威源
  const isBasisControlled = $derived<boolean>(
    basis !== undefined && onBasisChange !== undefined,
  );
  const isIgnoreWhitespaceControlled = $derived<boolean>(
    ignoreWhitespace !== undefined && onIgnoreWhitespaceChange !== undefined,
  );
  const isViewModeControlled = $derived<boolean>(
    viewMode !== undefined && onViewModeChange !== undefined,
  );

  // 仅由“是否需要自建控制器”及外部依赖实例决定生命周期，避免切文件/切基准/切视图/切主题销毁重建 Worker
  const shouldOwnController = $derived<boolean>(
    controller === undefined && target !== undefined,
  );

  // 浏览器运行时按需自建内部控制器（外部已传 controller 或纯受控 diff 展示时不额外创建）
  $effect(() => {
    if (!shouldOwnController) {
      ownedController = null;
      return;
    }
    const currentFetcher = fetcher;
    const currentShikiClient = shikiClient;
    const initialOptions = untrack(() => ({
      fetcher: currentFetcher,
      shikiClient: currentShikiClient,
      releasePreview: (previewHandle: string, ctx?: { repoId?: string }) => {
        const currentReleaser = untrack(() => releasePreview);
        return (currentReleaser ?? defaultDiffReleasePreview)(previewHandle, ctx);
      },
      initialBasis: basis ?? initialBasis ?? 'Unstaged',
      initialIgnoreWhitespace: ignoreWhitespace ?? initialIgnoreWhitespace ?? false,
      initialViewMode: viewMode ?? initialViewMode ?? 'unified',
      initialTheme: theme,
    }));
    const created = createDiffViewerController(initialOptions);
    ownedController = created;
    return () => {
      created.dispose();
      if (ownedController === created) {
        ownedController = null;
      }
    };
  });

  const activeController = $derived<DiffViewerController | null>(
    controller ?? ownedController,
  );

  // 订阅控制器状态变更并确保卸载时解绑；使用 untrack 隔离 controllerVersion 读写防无限响应式循环（P0-01）
  $effect(() => {
    const current = activeController;
    if (current === null) {
      return;
    }
    const unsub = current.subscribe(() => {
      untrack(() => {
        controllerVersion += 1;
      });
    });
    untrack(() => {
      controllerVersion += 1;
    });
    return () => {
      unsub();
    };
  });

  // 联合同步外部 target / basis / ignoreWhitespace 到控制器，全程以 untrack 隔离控制器调用（P0-01 & P1-12）
  $effect(() => {
    const current = activeController;
    const nextTarget = target;
    const targetRepoId = nextTarget?.repoId;
    const targetRepoPath = nextTarget?.repoPath;
    const targetDisplayPath = nextTarget?.displayPath;
    const targetStateVersion = nextTarget?.stateVersion;
    const targetIndexVersion = nextTarget?.indexVersion;
    const nextBasisProp = basis;
    const nextIgnoreWhitespaceProp = ignoreWhitespace;
    const basisControlled = isBasisControlled;
    const iwControlled = isIgnoreWhitespaceControlled;

    void targetRepoId;
    void targetRepoPath;
    void targetDisplayPath;
    void targetStateVersion;
    void targetIndexVersion;

    untrack(() => {
      syncDiffViewerTargetAndOptions({
        syncState: propSyncState,
        current,
        ownedController,
        nextTarget,
        nextBasisProp,
        nextIgnoreWhitespaceProp,
        basisControlled,
        iwControlled,
        onSetLocalBasis: (value) => {
          localBasisOverride = value;
        },
        onSetLocalIgnoreWhitespace: (value) => {
          localIgnoreWhitespaceOverride = value;
        },
      });
    });
  });

  // 同步外部 viewMode prop（严格受控或外部值真正变化时才驱动切换）
  $effect(() => {
    const current = activeController;
    const nextViewModeProp = viewMode;
    const vmControlled = isViewModeControlled;

    untrack(() => {
      syncDiffViewerViewMode({
        syncState: propSyncState,
        current,
        nextViewModeProp,
        vmControlled,
        onSetLocalViewMode: (value) => {
          localViewModeOverride = value;
        },
      });
    });
  });

  // 同步高亮主题到控制器（untrack 隔离订阅回调）
  $effect(() => {
    const current = activeController;
    const nextTheme = theme;
    if (current === null) {
      return;
    }
    untrack(() => {
      void current.setTheme(nextTheme);
    });
  });

  const controllerState = $derived.by<DiffViewerState | null>(() => {
    void controllerVersion;
    return activeController !== null ? activeController.getState() : null;
  });

  const activeDiff = $derived<DiffResponse | null>(
    diff !== undefined ? diff : (controllerState?.activeDiff ?? null),
  );

  const activeDiffIdentity = $derived<string>(
    activeDiff === null
      ? ''
      : `${activeDiff.repoId}|${activeDiff.commitOid ?? ''}|${activeDiff.parentOid ?? ''}|${activeDiff.repoPath}|${activeDiff.basis}|${activeDiff.ignoreWhitespace ? 'iw1' : 'iw0'}|${activeDiff.sourceFingerprint}`,
  );

  // 仅在同一份 Diff 身份内复用滚动锚点，切换文件、基准、忽略空白或提交节点时立即清空
  const activeScrollAnchor = $derived<DiffScrollAnchor | null>(
    activeDiffIdentity.length > 0 && savedScrollAnchorIdentity === activeDiffIdentity
      ? savedScrollAnchor
      : null,
  );

  $effect(() => {
    const nextIdentity = activeDiffIdentity;
    untrack(() => {
      if (savedScrollAnchorIdentity !== '' && savedScrollAnchorIdentity !== nextIdentity) {
        savedScrollAnchor = null;
        savedScrollAnchorIdentity = '';
      }
    });
  });

  // 独立保留原始逻辑锚点：仅在收到子视图确认的真实用户滚动事件时更新，程序化夹紧回声不会进入此处
  function handleScrollAnchorChange(nextAnchor: DiffScrollAnchor | null): void {
    const identity = activeDiffIdentity;
    if (identity.length === 0) {
      savedScrollAnchor = null;
      savedScrollAnchorIdentity = '';
      return;
    }
    if (nextAnchor === null) {
      return;
    }
    savedScrollAnchor = nextAnchor;
    savedScrollAnchorIdentity = identity;
  }

  // 受控 diff 模式（无控制器）下用于与内置 ImageDiff 去重协调单次释放的句柄协调器
  const controlledPreviewHandles = createControlledPreviewHandleCoordinator(() =>
    untrack(() => releasePreview),
  );

  // 透传给内置 ImageDiff 的统一去重释放器：与当前控制器共享同一已释放句柄集合，杜绝重复释放
  const coordinatedImageReleasePreview: ImagePreviewReleaser = (
    previewHandle: string,
    ctx?: { repoId?: string },
  ): Promise<void> => {
    const ctrl = untrack(() => activeController);
    if (ctrl !== null) {
      return ctrl.releasePreviewHandle(previewHandle, ctx);
    }
    return controlledPreviewHandles.releaseOnce(previewHandle, ctx);
  };

  // 当使用外部自定义 imageSlot 渲染图片 Diff 时，将当前已交付视图的句柄标记为已移交，避免与外部 ImageDiff 重复释放
  $effect(() => {
    const ctrl = activeController;
    const currentDiff = activeDiff;
    const hasCustomImageSlot = imageSlot !== undefined;
    if (ctrl !== null && hasCustomImageSlot && currentDiff !== null && currentDiff.kind === 'Image') {
      untrack(() => {
        ctrl.markPreviewHandlesHandedOff(currentDiff);
      });
    }
  });

  // 受控 diff 展示且无自定义 imageSlot 时，按句柄身份键追踪，避免对象浅拷贝误释放，在句柄切换或卸载时释放旧句柄
  const controlledImageHandlesKey = $derived<string>(
    computeControlledImageHandlesKey({
      hasController: activeController !== null,
      hasCustomImageSlot: imageSlot !== undefined,
      diff,
    }),
  );

  $effect(() => {
    const key = controlledImageHandlesKey;
    if (key.length === 0) {
      return;
    }
    const repoId = untrack(() => diff?.repoId);
    return () => {
      controlledPreviewHandles.releaseOnKeyCleanup({
        prevKey: key,
        nextKey: untrack(() => controlledImageHandlesKey),
        repoId,
        handedToCustomSlot: untrack(() => imageSlot !== undefined),
      });
    };
  });

  const activeBasis = $derived<DiffBasis>(
    resolveEffectiveDiffBasis({
      isControlled: isBasisControlled,
      basis,
      initialBasis,
      hasController: activeController !== null,
      controllerState,
      localBasisOverride,
      activeDiff,
    }),
  );

  const activeIgnoreWhitespace = $derived<boolean>(
    resolveEffectiveIgnoreWhitespace({
      isControlled: isIgnoreWhitespaceControlled,
      ignoreWhitespace,
      initialIgnoreWhitespace,
      hasController: activeController !== null,
      controllerState,
      localIgnoreWhitespaceOverride,
      activeDiff,
    }),
  );

  const activeViewMode = $derived<DiffViewMode>(
    resolveEffectiveViewMode({
      isControlled: isViewModeControlled,
      viewMode,
      initialViewMode,
      hasController: activeController !== null,
      controllerState,
      localViewModeOverride,
    }),
  );

  const isLoading = $derived<boolean>(controllerState?.loading ?? false);
  const activeError = $derived(controllerState?.error ?? null);

  const headerMeta = $derived<DiffHeaderMetaSummary | null>(
    activeDiff !== null ? buildDiffHeaderMeta(activeDiff) : null,
  );

  const fallbackPathTitle = $derived<string | null>(
    target?.displayPath ??
      target?.repoPath ??
      controllerState?.target?.displayPath ??
      controllerState?.target?.repoPath ??
      null,
  );

  const isBasisSwitchable = $derived<boolean>(activeBasis !== 'Commit');

  const basisAvailability = $derived<DiffBasisAvailability>(
    evaluateDiffBasisAvailability(fileStatus),
  );

  const handleChunkExpand = async (slice: DiffChunkSlice): Promise<void> => {
    if (onExpandChunk) {
      await onExpandChunk(slice);
      return;
    }
    if (activeController !== null) {
      await activeController.expandChunk(slice);
    }
  };

  const splitSlotContext = $derived.by<DiffViewerSplitSlotContext | null>(() => {
    if (activeDiff === null) {
      return null;
    }
    return {
      diff: activeDiff,
      highlightedLines: controllerState?.highlightedLines ?? new Map(),
      expandedChunks: controllerState?.expandedChunks ?? new Map(),
      expandingChunkKeys: controllerState?.expandingChunkKeys ?? new Set(),
      chunkErrors: controllerState?.chunkErrors ?? new Map(),
      onExpandChunk: handleChunkExpand,
      ignoreWhitespace: activeIgnoreWhitespace,
      highlightLanguage: controllerState?.highlightLanguage ?? '',
      highlightPending: controllerState?.highlightPending ?? false,
      scrollAnchor: activeScrollAnchor,
      onScrollAnchorChange: handleScrollAnchorChange,
      viewportHeight,
      rowHeight,
      overscan,
      initialScrollTop,
      basisAvailability,
      onSwitchBasis: isBasisSwitchable ? selectBasis : undefined,
    };
  });

  function selectBasis(nextBasis: DiffBasis): void {
    if (activeBasis === nextBasis) {
      return;
    }
    onBasisChange?.(nextBasis);
    // 严格受控模式下仅触发外部回调，避免擅自修改 controller 导致显示与请求分裂
    if (isBasisControlled) {
      return;
    }
    if (activeController !== null) {
      void activeController.setBasis(nextBasis);
    } else {
      localBasisOverride = nextBasis;
    }
  }

  function toggleIgnoreWhitespace(): void {
    const nextValue = !activeIgnoreWhitespace;
    onIgnoreWhitespaceChange?.(nextValue);
    if (isIgnoreWhitespaceControlled) {
      return;
    }
    if (activeController !== null) {
      void activeController.setIgnoreWhitespace(nextValue);
    } else {
      localIgnoreWhitespaceOverride = nextValue;
    }
  }

  function selectViewMode(nextMode: DiffViewMode): void {
    if (activeViewMode === nextMode) {
      return;
    }
    onViewModeChange?.(nextMode);
    if (isViewModeControlled) {
      return;
    }
    if (activeController !== null) {
      activeController.setViewMode(nextMode);
    } else {
      localViewModeOverride = nextMode;
    }
  }

  function retryLoad(): void {
    if (activeController !== null) {
      void activeController.loadDiff();
    }
  }
</script>

<section
  class="diff-viewer-root"
  data-focus-scope="diff_viewer"
  data-testid="diff-viewer-root"
  data-basis={activeBasis}
  data-view-mode={activeViewMode}
  data-ignore-whitespace={activeIgnoreWhitespace ? 'true' : 'false'}
  data-diff-kind={activeDiff?.kind ?? 'none'}
  aria-label="文件 Diff 检视器"
>
  <DiffViewerToolbar
    {headerMeta}
    {activeDiff}
    highlightLanguage={controllerState?.highlightLanguage ?? ''}
    {fallbackPathTitle}
    {activeBasis}
    {isBasisSwitchable}
    {basisAvailability}
    {activeViewMode}
    {activeIgnoreWhitespace}
    onSelectBasis={selectBasis}
    onSelectViewMode={selectViewMode}
    onToggleIgnoreWhitespace={toggleIgnoreWhitespace}
  />

  <DiffViewerBody
    {isLoading}
    {activeBasis}
    {isBasisSwitchable}
    {basisAvailability}
    {activeError}
    hasController={activeController !== null}
    {activeDiff}
    {activeViewMode}
    {activeIgnoreWhitespace}
    {controllerState}
    {splitSlotContext}
    {resolvePreview}
    {coordinatedImageReleasePreview}
    {previewSources}
    {imageSlot}
    {metadataSlot}
    {binarySlot}
    {splitSlot}
    {viewportHeight}
    {rowHeight}
    {overscan}
    {initialScrollTop}
    scrollAnchor={activeScrollAnchor}
    onScrollAnchorChange={handleScrollAnchorChange}
    onRetryLoad={retryLoad}
    onSelectBasis={selectBasis}
    onSelectViewMode={selectViewMode}
    onExpandChunk={handleChunkExpand}
  />
</section>

<style>
  .diff-viewer-root {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    min-width: 0;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: none;
    -webkit-user-select: none;
  }
</style>
