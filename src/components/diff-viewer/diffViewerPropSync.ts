// DiffViewer 组件外部 Props 类型、受控/非受控同步状态机与视图态派生纯逻辑（P0-01 / P1-12）
import type { Snippet } from 'svelte';
import type { DiffBasis, DiffChunkSlice, DiffResponse, FileStatusEntry } from '$lib/ipc';
import type {
  ImagePreviewReleaser,
  ImagePreviewResolver,
  ImagePreviewSourceInput,
} from './imagePreviewModel';
import type { ShikiHighlightClient, ShikiThemeMode } from './shiki.worker';
import { extractDiffPreviewHandles } from './diffViewerModel';
import type {
  DiffFetcher,
  DiffSelectionTarget,
  DiffViewMode,
  DiffViewerController,
  DiffViewerState,
} from './diffViewerModel';

/** DiffViewer 主组件对外 Props 契约 */
export interface DiffViewerProps {
  /** 可注入外部控制器实例（单测或父级共享状态） */
  controller?: DiffViewerController;
  /** 当前选中目标文件与快照版本，变化时自动拉取并作废旧请求 */
  target?: DiffSelectionTarget | null;
  /** 可选当前选中工作区文件的实时状态（用于双基准 Staged/Unstaged 语义标识与半选双侧提示） */
  fileStatus?: FileStatusEntry | null;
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
  splitSlot?: Snippet<[import('./diffViewerModel').DiffViewerSplitSlotContext]>;
}

/** 非受控单向 prop 上次同步游标（仅外部 prop 真正变化时才覆盖内部状态，P1-12） */
export interface DiffViewerPropSyncState {
  lastSyncedController: DiffViewerController | null;
  lastAppliedBasisProp: DiffBasis | undefined;
  lastAppliedIgnoreWhitespaceProp: boolean | undefined;
  lastAppliedViewModeProp: DiffViewMode | undefined;
}

/** 创建初始空的 DiffViewer prop 同步游标状态 */
export function createDiffViewerPropSyncState(): DiffViewerPropSyncState {
  return {
    lastSyncedController: null,
    lastAppliedBasisProp: undefined,
    lastAppliedIgnoreWhitespaceProp: undefined,
    lastAppliedViewModeProp: undefined,
  };
}

/**
 * 将外部 target / basis / ignoreWhitespace 联合同步到当前控制器或本地覆盖态（P0-01 & P1-12）：
 * 必须在 Svelte `$effect` 的 `untrack` 块内调用，确保不引入响应式自环。
 */
export function syncDiffViewerTargetAndOptions(params: {
  syncState: DiffViewerPropSyncState;
  current: DiffViewerController | null;
  ownedController: DiffViewerController | null;
  nextTarget: DiffSelectionTarget | null | undefined;
  nextBasisProp: DiffBasis | undefined;
  nextIgnoreWhitespaceProp: boolean | undefined;
  basisControlled: boolean;
  iwControlled: boolean;
  onSetLocalBasis: (value: DiffBasis) => void;
  onSetLocalIgnoreWhitespace: (value: boolean) => void;
}): void {
  const {
    syncState,
    current,
    ownedController,
    nextTarget,
    nextBasisProp,
    nextIgnoreWhitespaceProp,
    basisControlled,
    iwControlled,
  } = params;

  const controllerChanged = current !== syncState.lastSyncedController;
  if (controllerChanged) {
    syncState.lastSyncedController = current;
    if (current !== null && current === ownedController) {
      // 自建控制器构造时已采纳当前 prop 作为初值，避免冗余覆盖
      syncState.lastAppliedBasisProp = nextBasisProp;
      syncState.lastAppliedIgnoreWhitespaceProp = nextIgnoreWhitespaceProp;
    } else {
      syncState.lastAppliedBasisProp = undefined;
      syncState.lastAppliedIgnoreWhitespaceProp = undefined;
    }
  }

  const shouldSyncBasis =
    nextBasisProp !== undefined &&
    (basisControlled || nextBasisProp !== syncState.lastAppliedBasisProp);
  const shouldSyncIw =
    nextIgnoreWhitespaceProp !== undefined &&
    (iwControlled || nextIgnoreWhitespaceProp !== syncState.lastAppliedIgnoreWhitespaceProp);

  if (shouldSyncBasis) {
    syncState.lastAppliedBasisProp = nextBasisProp;
  }
  if (shouldSyncIw) {
    syncState.lastAppliedIgnoreWhitespaceProp = nextIgnoreWhitespaceProp;
  }

  if (current === null) {
    if (shouldSyncBasis && !basisControlled) {
      params.onSetLocalBasis(nextBasisProp);
    }
    if (shouldSyncIw && !iwControlled) {
      params.onSetLocalIgnoreWhitespace(nextIgnoreWhitespaceProp);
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
}

/** 同步外部 viewMode prop（严格受控或外部值真正变化时才驱动切换） */
export function syncDiffViewerViewMode(params: {
  syncState: DiffViewerPropSyncState;
  current: DiffViewerController | null;
  nextViewModeProp: DiffViewMode | undefined;
  vmControlled: boolean;
  onSetLocalViewMode: (value: DiffViewMode) => void;
}): void {
  const { syncState, current, nextViewModeProp, vmControlled } = params;
  const shouldSyncViewMode =
    nextViewModeProp !== undefined &&
    (vmControlled || nextViewModeProp !== syncState.lastAppliedViewModeProp);
  if (!shouldSyncViewMode) {
    return;
  }
  syncState.lastAppliedViewModeProp = nextViewModeProp;

  if (current === null) {
    if (!vmControlled) {
      params.onSetLocalViewMode(nextViewModeProp);
    }
    return;
  }
  current.setViewMode(nextViewModeProp);
}

/** 计算当前生效对比基准（单一权威状态来源，确保标题/按钮选中态与请求一致） */
export function resolveEffectiveDiffBasis(params: {
  isControlled: boolean;
  basis: DiffBasis | undefined;
  initialBasis: DiffBasis | undefined;
  hasController: boolean;
  controllerState: DiffViewerState | null;
  localBasisOverride: DiffBasis | null;
  activeDiff: DiffResponse | null;
}): DiffBasis {
  if (params.isControlled) {
    return params.basis ?? 'Unstaged';
  }
  if (params.hasController) {
    return (
      params.controllerState?.basis ??
      params.basis ??
      params.initialBasis ??
      params.activeDiff?.basis ??
      'Unstaged'
    );
  }
  return (
    params.localBasisOverride ??
    params.basis ??
    params.initialBasis ??
    params.activeDiff?.basis ??
    'Unstaged'
  );
}

/** 计算当前生效 Ignore Whitespace 开关状态 */
export function resolveEffectiveIgnoreWhitespace(params: {
  isControlled: boolean;
  ignoreWhitespace: boolean | undefined;
  initialIgnoreWhitespace: boolean | undefined;
  hasController: boolean;
  controllerState: DiffViewerState | null;
  localIgnoreWhitespaceOverride: boolean | null;
  activeDiff: DiffResponse | null;
}): boolean {
  if (params.isControlled) {
    return params.ignoreWhitespace ?? false;
  }
  if (params.hasController) {
    return (
      params.controllerState?.ignoreWhitespace ??
      params.ignoreWhitespace ??
      params.initialIgnoreWhitespace ??
      params.activeDiff?.ignoreWhitespace ??
      false
    );
  }
  return (
    params.localIgnoreWhitespaceOverride ??
    params.ignoreWhitespace ??
    params.initialIgnoreWhitespace ??
    params.activeDiff?.ignoreWhitespace ??
    false
  );
}

/** 计算当前生效 Unified / Split 视图模式 */
export function resolveEffectiveViewMode(params: {
  isControlled: boolean;
  viewMode: DiffViewMode | undefined;
  initialViewMode: DiffViewMode | undefined;
  hasController: boolean;
  controllerState: DiffViewerState | null;
  localViewModeOverride: DiffViewMode | null;
}): DiffViewMode {
  if (params.isControlled) {
    return params.viewMode ?? 'unified';
  }
  if (params.hasController) {
    return (
      params.controllerState?.viewMode ??
      params.viewMode ??
      params.initialViewMode ??
      'unified'
    );
  }
  return (
    params.localViewModeOverride ??
    params.viewMode ??
    params.initialViewMode ??
    'unified'
  );
}

/** 计算受控图片 Diff 的句柄身份键（避免对象浅拷贝触发误释放） */
export function computeControlledImageHandlesKey(params: {
  hasController: boolean;
  hasCustomImageSlot: boolean;
  diff: DiffResponse | null | undefined;
}): string {
  if (
    params.hasController ||
    params.hasCustomImageSlot ||
    params.diff === undefined ||
    params.diff === null ||
    params.diff.kind !== 'Image'
  ) {
    return '';
  }
  return extractDiffPreviewHandles(params.diff).join('|');
}
