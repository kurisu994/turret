// DiffViewer 组件外部 Props 类型、受控/非受控同步状态机与视图态派生纯逻辑（P0-01 / P1-12）
import type { Snippet } from 'svelte';
import type {
  DiffBasis,
  DiffChunkSlice,
  DiffResponse,
  FileStatusEntry,
} from '$lib/ipc';
import type {
  HunkActionFeedback,
  HunkApplyExecutor,
  HunkRefreshContext,
  HunkRefreshReason,
} from './hunkActionsModel';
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
  /** 显式控制工作副本 Hunk 局部写入能力（`undefined` 时按 `Boolean(onApplyHunk)` 推断；显式传入 `false` 时强制禁写；Commit 基准始终禁写） */
  enableHunkActions?: boolean;
  /** 外部仓库全局忙碌态（与内部 Hunk 在途状态叠加禁用按钮防重复提交） */
  hunkActionsBusy?: boolean;
  /** 外部仓库选择会话代次（用于切仓/A→B→A 切回后严格隔离旧回调、在途态与迟到反馈） */
  selectionGeneration?: number;
  /** 当前仓库是否处于写后重扫失败待恢复阻断态（恢复前阻止盲目重复提交 Hunk 写入） */
  hunkRecoveryBlocked?: boolean;
  /** 当前仓库待恢复阻断原因说明 */
  hunkRecoveryReason?: string | null;
  /** 主壳当前活跃仓库标识（供重挂载且目标文件已消失时仍能准确关联按仓恢复会话，R5-P1-01） */
  hunkRecoveryRepoId?: string | null;
  /** 主壳按仓会话是否仍要求等待 Diff 视图确认新批次落定（供同仓切换视图重挂载继承，R5-P1-01 / R5-P1-03） */
  hunkDiffConfirmationRequired?: boolean;
  /** 主壳当前生效的工作副本恢复锁单调代次（供同仓重挂载继承及后发写失败合并升级同步，R5-P1-01 / R5-P1-03） */
  hunkRecoveryLockSeq?: number;
  /** 同仓同会话已接纳的显式刷新成功代次（即使返回同版本快照也能解除本地恢复锁，R2-P1-06） */
  refreshSuccessGeneration?: number;
  /** 同仓同会话最新显式手动刷新尝试代次（发起瞬间即推进，用于作废早于本次尝试的旧自动补偿 Diff 确认资格，绝不代表快照已接纳，R6-P1-03 路径 A） */
  refreshAttemptGeneration?: number;
  /** 同仓同会话最近一次已接纳刷新所对应的尝试代次（与 refreshSuccessGeneration 成对原子产生，严禁与实时 refreshAttemptGeneration 跨批次拼接，R10-P1-01） */
  acceptedRefreshAttemptGeneration?: number;
  /** 同仓同会话最近一次已接纳刷新的不可拆分原子三元组绑定（传入时作为唯一权威来源，R10-P1-01） */
  acceptedRefreshBinding?: {
    readonly generation: number;
    readonly lockSeq: number;
    readonly refreshSeq: number;
    readonly refreshAttemptSeq: number;
  } | null;
  /** 前端补偿刷新失败建立/解除本地恢复锁时通知主壳同步按仓恢复状态（建锁返回专属 lockSeq 令牌，解锁须原样回传并显式声明 diffConfirmed、confirmedRefreshSeq 与 confirmedRefreshAttemptSeq，R2-P1-06 / R2-P1-07 / R4-P1-01 / R4-P1-02 / R6-P1-02 / R6-P1-03） */
  onRecoveryBlockChange?: (state: {
    readonly repoId: string;
    readonly selectionGeneration?: number;
    readonly blocked: boolean;
    readonly reason: string | null;
    readonly lockSeq?: number;
    readonly requiresDiffConfirmation?: boolean;
    readonly diffConfirmed?: boolean;
    readonly confirmedRefreshSeq?: number;
    readonly confirmedRefreshAttemptSeq?: number;
    readonly releaseDiffConfirmationWait?: boolean;
  }) => number | void;
  /** Hunk 局部写入执行回调（未传且 enableHunkActions=true 时默认调用 repoApplyHunk） */
  onApplyHunk?: HunkApplyExecutor;
  /** Hunk 写入成功、过期、失败或需恢复后的外部仓库/Diff 刷新回调（返回 false 或 `{ ok: false }` 或抛错均表示刷新失败） */
  onRefreshAfterHunk?: (
    reason: HunkRefreshReason,
    context?: HunkRefreshContext,
  ) =>
    | void
    | boolean
    | {
        readonly ok: boolean;
        readonly superseded?: boolean;
        readonly error?: { readonly message?: string } | string | null;
      }
    | Promise<
        | boolean
        | {
            readonly ok: boolean;
            readonly superseded?: boolean;
            readonly error?: { readonly message?: string } | string | null;
          }
        | void
      >;
  /** Hunk 局部写入结果或拦截反馈回调（供主壳同步到顶部通知条） */
  onHunkFeedback?: (feedback: HunkActionFeedback) => void;
  /** Discard Hunk 二次确认弹框开关状态变更回调（供主壳抑制全局快捷键） */
  onHunkModalOpenChange?: (open: boolean) => void;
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
  /** 处于显式恢复刷新触发态时延后自动拉取，由恢复确认流程发起带锁与刷新批次元数据的唯一请求（R6-P1-03） */
  deferTargetAutoFetch?: boolean;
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
      autoFetch: params.deferTargetAutoFetch === true ? false : undefined,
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
