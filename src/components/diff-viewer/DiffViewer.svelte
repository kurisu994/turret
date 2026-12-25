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
  import type { DiffBasis, DiffChunkSlice, DiffResponse } from '$lib/ipc';
  import type { ImagePreviewReleaser } from './imagePreviewModel';
  import type { ShikiHighlightClient, ShikiThemeMode } from './shiki.worker';
  import {
    DEFAULT_DIFF_OVERSCAN,
    DEFAULT_DIFF_ROW_HEIGHT,
    DEFAULT_DIFF_VIEWPORT_HEIGHT,
    formatByteSize,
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
  export const createDiffViewerController = __mod_diffViewerController.createDiffViewerController;
  export type {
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
  // Diff 检视器主组件：双基准切换、Ignore Whitespace、严格竞态保护、按 DiffKind 分发渲染与媒体/元数据/Split 预留槽
  import { onDestroy, untrack, type Component, type Snippet } from 'svelte';
  import type {
    ImageDiffProps,
    ImagePreviewResolver,
    ImagePreviewSourceInput,
  } from './ImageDiff.svelte';
  import type { MetadataDiffProps } from './MetadataDiff.svelte';
  import UnifiedDiff from './UnifiedDiff.svelte';

  interface DiffViewerProps {
    /** 可注入外部控制器实例（单测或父级共享状态） */
    controller?: DiffViewerController;
    /** 当前选中目标文件与快照版本，变化时自动拉取并作废旧请求 */
    target?: DiffSelectionTarget | null;
    /** 受控直传 DiffResponse（用于 SSR 或纯展示模式） */
    diff?: DiffResponse | null;
    /** 非受控初始对比基准（默认 Unstaged；受控模式请配合 basis + onBasisChange） */
    initialBasis?: DiffBasis;
    /** 非受控初始 Ignore Whitespace 状态（默认 false；受控模式请配合 ignoreWhitespace + onIgnoreWhitespaceChange） */
    initialIgnoreWhitespace?: boolean;
    /** 非受控初始 Diff 视图模式（默认 unified；受控模式请配合 viewMode + onViewModeChange） */
    initialViewMode?: DiffViewMode;
    /** 受控对比基准（同时传入 onBasisChange 时为严格受控；未传回调时作初始值并仅在 prop 变化时同步） */
    basis?: DiffBasis;
    /** 受控 Ignore Whitespace 状态（同时传入 onIgnoreWhitespaceChange 时为严格受控） */
    ignoreWhitespace?: boolean;
    /** 受控 Diff 视图模式（同时传入 onViewModeChange 时为严格受控） */
    viewMode?: DiffViewMode;
    /** 高亮明暗主题模式 */
    theme?: ShikiThemeMode;
    /** 自定义 Diff 请求执行器 */
    fetcher?: DiffFetcher;
    /** 自定义 Shiki 高亮客户端 */
    shikiClient?: ShikiHighlightClient;
    /** 虚拟滚动视口高度 */
    viewportHeight?: number;
    /** 虚拟滚动单行高度 */
    rowHeight?: number;
    /** 虚拟滚动上下缓冲区行数 */
    overscan?: number;
    /** 初始滚动偏移 */
    initialScrollTop?: number;
    /** 基准切换通知回调 */
    onBasisChange?: (basis: DiffBasis) => void;
    /** Ignore Whitespace 切换通知回调 */
    onIgnoreWhitespaceChange?: (ignoreWhitespace: boolean) => void;
    /** Unified / Split 模式切换回调 */
    onViewModeChange?: (viewMode: DiffViewMode) => void;
    /** 自定义按块展开回调（缺省走控制器 expandChunk） */
    onExpandChunk?: (slice: DiffChunkSlice) => void | Promise<void>;
    /** 透传给内置 ImageDiff 的异步二进制预览解析器 */
    resolvePreview?: ImagePreviewResolver;
    /** 释放不再使用的图片预览句柄（同时用于 DiffViewer 迟到/被拒收/卸载清理与透传 ImageDiff） */
    releasePreview?: ImagePreviewReleaser;
    /** 可选透传给内置 ImageDiff 的同步预览来源（仍强制经字节审计，严禁裸 blob: URL） */
    previewSources?: Readonly<Record<string, ImagePreviewSourceInput>>;
    /** 预留给 10F.2 ImageDiff.svelte 的 Svelte 5 Snippet 渲染槽 */
    imageSlot?: Snippet<[DiffResponse]>;
    /** 预留给 10F.2 MetadataDiff.svelte（ModeOnly / RenameOnly / 复合纯元数据）的 Svelte 5 Snippet 渲染槽 */
    metadataSlot?: Snippet<[DiffResponse]>;
    /** 预留给自定义 Binary 摘要渲染的 Svelte 5 Snippet 渲染槽 */
    binarySlot?: Snippet<[DiffResponse]>;
    /** 预留给 12A.3 SplitDiff.svelte 的 Svelte 5 Snippet 渲染槽 */
    splitSlot?: Snippet<[DiffViewerSplitSlotContext]>;
  }

  let {
    controller,
    target,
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

  // 非受控但传入单向 prop 时记录上次已同步值，仅在外部 prop 真正变化时覆盖内部状态（P1-12）
  let lastSyncedController: DiffViewerController | null = null;
  let lastAppliedBasisProp: DiffBasis | undefined = undefined;
  let lastAppliedIgnoreWhitespaceProp: boolean | undefined = undefined;
  let lastAppliedViewModeProp: DiffViewMode | undefined = undefined;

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
      const controllerChanged = current !== lastSyncedController;
      if (controllerChanged) {
        lastSyncedController = current;
        if (current !== null && current === ownedController) {
          // 自建控制器构造时已采纳当前 prop 作为初值，避免冗余覆盖
          lastAppliedBasisProp = nextBasisProp;
          lastAppliedIgnoreWhitespaceProp = nextIgnoreWhitespaceProp;
        } else {
          lastAppliedBasisProp = undefined;
          lastAppliedIgnoreWhitespaceProp = undefined;
        }
      }

      const shouldSyncBasis =
        nextBasisProp !== undefined &&
        (basisControlled || nextBasisProp !== lastAppliedBasisProp);
      const shouldSyncIw =
        nextIgnoreWhitespaceProp !== undefined &&
        (iwControlled || nextIgnoreWhitespaceProp !== lastAppliedIgnoreWhitespaceProp);

      if (shouldSyncBasis) {
        lastAppliedBasisProp = nextBasisProp;
      }
      if (shouldSyncIw) {
        lastAppliedIgnoreWhitespaceProp = nextIgnoreWhitespaceProp;
      }

      if (current === null) {
        if (shouldSyncBasis && !basisControlled) {
          localBasisOverride = nextBasisProp;
        }
        if (shouldSyncIw && !iwControlled) {
          localIgnoreWhitespaceOverride = nextIgnoreWhitespaceProp;
        }
        return;
      }

      if (nextTarget !== undefined) {
        void current.setTarget(nextTarget, {
          basis: shouldSyncBasis ? nextBasisProp : undefined,
          ignoreWhitespace: shouldSyncIw ? nextIgnoreWhitespaceProp : undefined,
        });
        return;
      }

      if (shouldSyncBasis) {
        void current.setBasis(nextBasisProp);
      }
      if (shouldSyncIw) {
        void current.setIgnoreWhitespace(nextIgnoreWhitespaceProp);
      }
    });
  });

  // 同步外部 viewMode prop（严格受控或外部值真正变化时才驱动切换）
  $effect(() => {
    const current = activeController;
    const nextViewModeProp = viewMode;
    const vmControlled = isViewModeControlled;

    untrack(() => {
      const shouldSyncViewMode =
        nextViewModeProp !== undefined &&
        (vmControlled || nextViewModeProp !== lastAppliedViewModeProp);
      if (!shouldSyncViewMode) {
        return;
      }
      lastAppliedViewModeProp = nextViewModeProp;

      if (current === null) {
        if (!vmControlled) {
          localViewModeOverride = nextViewModeProp;
        }
        return;
      }
      current.setViewMode(nextViewModeProp);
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

  // 受控 diff 模式（无控制器）下用于与内置 ImageDiff 去重协调单次释放的句柄集合
  const controlledReleasedHandles = new Set<string>();

  async function releaseControlledHandleOnce(
    previewHandle: string,
    ctx?: { repoId?: string },
  ): Promise<void> {
    if (typeof previewHandle !== 'string') {
      return;
    }
    const normalized = previewHandle.trim();
    if (normalized.length === 0 || controlledReleasedHandles.has(normalized)) {
      return;
    }
    controlledReleasedHandles.add(normalized);
    const currentReleaser = untrack(() => releasePreview);
    await (currentReleaser ?? defaultDiffReleasePreview)(normalized, ctx);
  }

  // 透传给内置 ImageDiff 的统一去重释放器：与当前控制器共享同一已释放句柄集合，杜绝重复释放
  const coordinatedImageReleasePreview: ImagePreviewReleaser = (
    previewHandle: string,
    ctx?: { repoId?: string },
  ): Promise<void> => {
    const ctrl = untrack(() => activeController);
    if (ctrl !== null) {
      return ctrl.releasePreviewHandle(previewHandle, ctx);
    }
    return releaseControlledHandleOnce(previewHandle, ctx);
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
  const controlledImageHandlesKey = $derived.by<string>(() => {
    if (
      activeController !== null ||
      imageSlot !== undefined ||
      diff === undefined ||
      diff === null ||
      diff.kind !== 'Image'
    ) {
      return '';
    }
    return extractDiffPreviewHandles(diff).join('|');
  });

  $effect(() => {
    const key = controlledImageHandlesKey;
    if (key.length === 0) {
      return;
    }
    const handles = key.split('|').filter((h) => h.length > 0);
    const repoId = untrack(() => diff?.repoId);
    return () => {
      const nextKey = untrack(() => controlledImageHandlesKey);
      const handedToCustomSlot = untrack(() => imageSlot !== undefined);
      if (handedToCustomSlot) {
        return;
      }
      // nextKey === key 仅发生在组件卸载时（释放全部）；nextKey !== key 为句柄切换（仅释放不再保留的旧句柄）
      const keepSet =
        nextKey === key
          ? new Set<string>()
          : new Set<string>(nextKey.split('|').filter((h) => h.length > 0));
      for (const handle of handles) {
        if (!keepSet.has(handle)) {
          void releaseControlledHandleOnce(handle, repoId !== undefined ? { repoId } : undefined);
        }
      }
    };
  });

  // 浏览器运行时按需懒加载默认 ImageDiff / MetadataDiff（SSR 阶段保持回退卡片确保 10E.1 兼容）
  let LoadedImageDiff = $state<Component<ImageDiffProps> | null>(null);
  let LoadedMetadataDiff = $state<Component<MetadataDiffProps> | null>(null);
  let imageDiffLoading = false;
  let metadataDiffLoading = false;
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
  });

  // 基准、忽略空白与视图模式统一共享单一权威状态来源，确保标题/按钮选中态与实际请求参数完全一致（P1-12）
  const activeBasis = $derived<DiffBasis>(
    isBasisControlled
      ? (basis ?? 'Unstaged')
      : activeController !== null
        ? (controllerState?.basis ?? basis ?? initialBasis ?? activeDiff?.basis ?? 'Unstaged')
        : (localBasisOverride ?? basis ?? initialBasis ?? activeDiff?.basis ?? 'Unstaged'),
  );

  const activeIgnoreWhitespace = $derived<boolean>(
    isIgnoreWhitespaceControlled
      ? (ignoreWhitespace ?? false)
      : activeController !== null
        ? (controllerState?.ignoreWhitespace ??
            ignoreWhitespace ??
            initialIgnoreWhitespace ??
            activeDiff?.ignoreWhitespace ??
            false)
        : (localIgnoreWhitespaceOverride ??
            ignoreWhitespace ??
            initialIgnoreWhitespace ??
            activeDiff?.ignoreWhitespace ??
            false),
  );

  const activeViewMode = $derived<DiffViewMode>(
    isViewModeControlled
      ? (viewMode ?? 'unified')
      : activeController !== null
        ? (controllerState?.viewMode ?? viewMode ?? initialViewMode ?? 'unified')
        : (localViewModeOverride ?? viewMode ?? initialViewMode ?? 'unified'),
  );

  const isLoading = $derived<boolean>(controllerState?.loading ?? false);
  const activeError = $derived(controllerState?.error ?? null);

  const headerMeta = $derived<DiffHeaderMetaSummary | null>(
    activeDiff !== null ? buildDiffHeaderMeta(activeDiff) : null,
  );

  const fallbackPathTitle = $derived<string | null>(
    target?.displayPath ?? target?.repoPath ?? controllerState?.target?.displayPath ?? controllerState?.target?.repoPath ?? null,
  );

  const isBasisSwitchable = $derived<boolean>(activeBasis !== 'Commit');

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
  <!-- 顶部 Diff 工具条：文件标题、元信息、双基准切换、视图模式与忽略空白开关 -->
  <header class="diff-toolbar" data-testid="diff-viewer-toolbar">
    <div class="diff-file-identity">
      {#if headerMeta !== null}
        <div class="file-title-row">
          <strong class="file-title" data-testid="diff-file-title">{headerMeta.title}</strong>
          <span class="kind-badge" data-testid="diff-kind-badge">{headerMeta.kindLabel}</span>
          {#if activeDiff !== null && activeDiff.kind === 'Text' && controllerState?.highlightLanguage}
            <span class="lang-badge" data-testid="diff-lang-badge">
              {controllerState.highlightLanguage}
            </span>
          {/if}
        </div>
        <div class="file-meta-row">
          <span class="file-path" data-testid="diff-file-path">{headerMeta.displayPath}</span>
          {#if headerMeta.renameText !== null}
            <span class="meta-pill meta-pill-rename" data-testid="diff-meta-rename">
              重命名: {headerMeta.renameText}
            </span>
          {/if}
          {#if headerMeta.modeChangeText !== null}
            <span class="meta-pill meta-pill-mode" data-testid="diff-meta-mode">
              权限: {headerMeta.modeChangeText}
            </span>
          {/if}
        </div>
      {:else if fallbackPathTitle !== null}
        <div class="file-title-row">
          <strong class="file-title" data-testid="diff-file-title">{fallbackPathTitle}</strong>
        </div>
      {:else}
        <div class="file-title-row">
          <strong class="file-title file-title-muted" data-testid="diff-file-title">
            未选择变更文件
          </strong>
        </div>
      {/if}
    </div>

    <div class="diff-toolbar-controls">
      <!-- 双基准切换（Unstaged: Index -> Working Tree / Staged: HEAD -> Index） -->
      {#if isBasisSwitchable}
        <div class="segmented-group" role="group" aria-label="Diff 对比基准">
          <button
            type="button"
            class={['segmented-btn', activeBasis === 'Unstaged' && 'segmented-btn-active']}
            data-testid="diff-basis-unstaged"
            aria-pressed={activeBasis === 'Unstaged'}
            onclick={() => selectBasis('Unstaged')}
          >
            Unstaged
          </button>
          <button
            type="button"
            class={['segmented-btn', activeBasis === 'Staged' && 'segmented-btn-active']}
            data-testid="diff-basis-staged"
            aria-pressed={activeBasis === 'Staged'}
            onclick={() => selectBasis('Staged')}
          >
            Staged
          </button>
        </div>
      {:else}
        <span class="readonly-basis-badge" data-testid="diff-basis-commit">Commit</span>
      {/if}

      <!-- 视图切换：Unified / Split（为 12A.3 SplitDiff 预留） -->
      <div class="segmented-group" role="group" aria-label="Diff 展示模式">
        <button
          type="button"
          class={['segmented-btn', activeViewMode === 'unified' && 'segmented-btn-active']}
          data-testid="diff-view-unified"
          aria-pressed={activeViewMode === 'unified'}
          onclick={() => selectViewMode('unified')}
        >
          Unified
        </button>
        <button
          type="button"
          class={['segmented-btn', activeViewMode === 'split' && 'segmented-btn-active']}
          data-testid="diff-view-split"
          aria-pressed={activeViewMode === 'split'}
          onclick={() => selectViewMode('split')}
        >
          Split
        </button>
      </div>

      <!-- Ignore Whitespace 开关 -->
      <button
        type="button"
        class={['toggle-btn', activeIgnoreWhitespace && 'toggle-btn-active']}
        data-testid="diff-ignore-whitespace-toggle"
        aria-pressed={activeIgnoreWhitespace}
        title="忽略行内空白变更（开启期间仅阅读，不执行局部 Patch 写入）"
        onclick={toggleIgnoreWhitespace}
      >
        Ignore Whitespace
      </button>
    </div>
  </header>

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
          {#if activeController !== null}
            <button
              type="button"
              class="card-action-btn"
              data-testid="diff-retry-button"
              onclick={retryLoad}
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
      {:else}
        <article class="fallback-card" data-testid="diff-fallback-split" aria-label="Split Diff 预留视图">
          <h3 class="fallback-title">Split 左右对齐视图槽</h3>
          <p class="fallback-desc">
            当前未注入 Split 视图实现（计划波次 12A.3 接入左右对齐虚拟滚动组件），可先切回 Unified 视图查看完整文本差异。
          </p>
          <div class="fallback-actions">
            <button
              type="button"
              class="card-action-btn"
              data-testid="diff-fallback-switch-unified"
              onclick={() => selectViewMode('unified')}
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
        onExpandChunk={handleChunkExpand}
        {viewportHeight}
        {rowHeight}
        {overscan}
        {initialScrollTop}
        highlightPending={controllerState?.highlightPending ?? false}
        highlightLanguage={controllerState?.highlightLanguage}
        ignoreWhitespace={activeIgnoreWhitespace}
      />
    {/if}
  </div>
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

  .diff-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    min-height: var(--toolbar-height);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .diff-file-identity {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
    flex: 1;
  }

  .file-title-row {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .file-title {
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .file-title-muted {
    color: var(--text-muted);
    font-weight: 500;
  }

  .kind-badge,
  .lang-badge,
  .readonly-basis-badge {
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .file-meta-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .file-path {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    min-width: 0;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .meta-pill {
    padding: var(--space-half) var(--space-1);
    border-radius: var(--radius-sm);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    background: var(--bg-surface);
    color: var(--text-secondary);
    border: var(--space-hairline) solid var(--border-subtle);
    max-width: 100%;
    overflow-wrap: anywhere;
  }

  .meta-pill-rename {
    background: var(--bg-selected);
    color: var(--text-primary);
  }

  .meta-pill-mode {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .diff-toolbar-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    flex-shrink: 0;
  }

  .segmented-group {
    display: inline-flex;
    align-items: center;
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    overflow: hidden;
    background: var(--bg-surface);
  }

  .segmented-btn {
    padding: var(--space-1) var(--space-2);
    border: none;
    background: transparent;
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .segmented-btn + .segmented-btn {
    border-left: var(--space-hairline) solid var(--border-subtle);
  }

  .segmented-btn:hover {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .segmented-btn-active {
    background: var(--accent-primary);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .segmented-btn-active:hover {
    background: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .toggle-btn,
  .card-action-btn {
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .toggle-btn:hover,
  .card-action-btn:hover {
    background: var(--bg-surface-hover);
  }

  .toggle-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    color: var(--text-primary);
    font-weight: 600;
  }

  .segmented-btn:focus-visible,
  .toggle-btn:focus-visible,
  .card-action-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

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
