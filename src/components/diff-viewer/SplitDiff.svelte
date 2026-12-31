<script module lang="ts">
  // 纯对齐行构建、横向度量、滚位守卫与独立选区模型位于同级 .ts 模块，此处重导出供外部组件与单测使用
  import * as __mod_alignedRows from './alignedRows';
  import * as __mod_splitHorizontalMetrics from './splitHorizontalMetrics';
  import * as __mod_splitSelection from './splitSelection';
  import type {
    AlignedCodeCell,
    AlignedPlaceholderCell,
    AlignedDiffCell,
    AlignedHunkHeaderRow,
    AlignedChunkExpandRow,
    AlignedPairKind,
    AlignedSplitPairRow,
    AlignedDiffRow,
    AlignedColumnMetrics,
  } from './alignedRows';
  import type {
    SplitHorizontalReachabilityInput,
    SplitHorizontalReachabilityResult,
  } from './splitHorizontalMetrics';
  import type {
    NormalizedSplitSelection,
    RowCharSelectionRange,
    SplitColumnSide,
    SplitSelectionPoint,
    SplitSelectionRange,
  } from './splitSelection';
  import type {
    CommandError,
    DiffBasis,
    DiffChunkSlice,
    DiffLine,
    DiffResponse,
    HunkAction,
  } from '$lib/ipc';
  import type { DiffBasisAvailability } from './diffBasisModel';
  import type { HunkHeaderTarget } from './hunkActionsModel';
  import type { DiffScrollAnchor, HighlightedLinesSource } from './unifiedDiffFormat';

  export const createPlaceholderCell = __mod_alignedRows.createPlaceholderCell;
  export const isPlaceholderCell = __mod_alignedRows.isPlaceholderCell;
  export const isCodeCell = __mod_alignedRows.isCodeCell;
  export const canOperateAlignedCell = __mod_alignedRows.canOperateAlignedCell;
  export const buildAlignedDiffRows = __mod_alignedRows.buildAlignedDiffRows;
  export const buildAlignedDiffRowsFromDiff = __mod_alignedRows.buildAlignedDiffRowsFromDiff;
  export const computeAlignedColumnMetrics = __mod_alignedRows.computeAlignedColumnMetrics;
  export const captureAlignedScrollAnchor = __mod_alignedRows.captureAlignedScrollAnchor;
  export const resolveAlignedRowIndexForAnchor = __mod_alignedRows.resolveAlignedRowIndexForAnchor;
  export const resolveAlignedScrollTopForAnchor = __mod_alignedRows.resolveAlignedScrollTopForAnchor;
  export const measureMonospaceDisplayColumns =
    __mod_splitHorizontalMetrics.measureMonospaceDisplayColumns;
  export const buildSplitTrackWidthCss = __mod_splitHorizontalMetrics.buildSplitTrackWidthCss;
  export const evaluateSplitHorizontalReachability =
    __mod_splitHorizontalMetrics.evaluateSplitHorizontalReachability;
  export const extractSelectedSplitText = __mod_splitSelection.extractSelectedSplitText;
  export const normalizeSplitSelection = __mod_splitSelection.normalizeSplitSelection;
  export const resolveRowSelectionRange = __mod_splitSelection.resolveRowSelectionRange;
  export const reconcileSplitSelection = __mod_splitSelection.reconcileSplitSelection;
  export const computeDragAutoScrollDelta = __mod_splitSelection.computeDragAutoScrollDelta;

  /** SplitDiff 组件对外 Props 契约 */
  export interface SplitDiffProps {
    /** 当前渲染的文本 Diff 响应 */
    diff: DiffResponse;
    /** 按 lineKey 映射的 Shiki 高亮 Token 集合 */
    highlightedLines?: HighlightedLinesSource;
    /** 摘要模式下已按需加载的分片行表（key 为 `${hunkIndex}:${chunkIndex}`） */
    expandedChunks?: ReadonlyMap<string, readonly DiffLine[]>;
    /** 当前正在加载中的分片键集合 */
    expandingChunkKeys?: ReadonlySet<string>;
    /** 按分片键记录的展开失败错误表 */
    chunkErrors?: ReadonlyMap<string, CommandError>;
    /** 点击展开单个 Hunk/Chunk 分片回调 */
    onExpandChunk?: (slice: DiffChunkSlice) => void | Promise<void>;
    /** 当前选中文件在 Staged / Unstaged 双侧的存在性（用于精准空态指引） */
    basisAvailability?: DiffBasisAvailability;
    /** 空态下推荐切换到另一对比基准的回调 */
    onSwitchBasis?: (nextBasis: DiffBasis) => void;
    /** 滚动容器高度（逻辑像素） */
    viewportHeight?: number;
    /** 单行固定高度（逻辑像素） */
    rowHeight?: number;
    /** 视口上下预渲染缓冲区行数 */
    overscan?: number;
    /** 初始滚动位置（逻辑像素） */
    initialScrollTop?: number;
    /** 来自 Unified ↔ Split 切换的逻辑滚动锚点（存在时优先于 initialScrollTop 还原位置） */
    scrollAnchor?: DiffScrollAnchor | null;
    /** 用户在 Split 视图主动滚动时上报的最新逻辑行锚点 */
    onScrollAnchorChange?: (anchor: DiffScrollAnchor | null) => void;
    /** 是否正在后台执行 Shiki 语法高亮 */
    highlightPending?: boolean;
    /** 当前识别的高亮语言名称 */
    highlightLanguage?: string;
    /** 当前是否启用忽略空白显示模式 */
    ignoreWhitespace?: boolean;
    /** 是否在 Hunk 头部渲染局部写入按钮（仅工作副本可写上下文开启，空占位行绝不渲染） */
    hunkActionsEnabled?: boolean;
    /** 当前是否处于 Hunk 写入或仓库忙碌态 */
    hunkActionBusy?: boolean;
    /** 当前正在执行的 Hunk 键（`${hunkIndex}:${action}`） */
    pendingHunkKey?: string | null;
    /** 当前文件真实允许执行的 Hunk 动作列表（如未跟踪文件仅允许 Stage） */
    hunkAllowedActions?: readonly HunkAction[];
    /** 未跟踪文件改用文件右键移入废纸篓的中文引导提示 */
    hunkUntrackedDiscardHint?: string | null;
    /** 可选额外禁用原因（如写后待恢复阻断） */
    hunkDisabledReason?: string | null;
    /** 当前展示 Diff 绑定的完整身份键（含仓库代次、文件代次、路径、指纹与双版本，用于重挂载与旧监听作废，R2-P1-01） */
    hunkIdentityKey?: string;
    /** 触发 Hunk 局部写入回调 */
    onRequestHunkAction?: (target: HunkHeaderTarget, action: HunkAction) => void;
  }

  export type {
    AlignedCodeCell,
    AlignedPlaceholderCell,
    AlignedDiffCell,
    AlignedHunkHeaderRow,
    AlignedChunkExpandRow,
    AlignedPairKind,
    AlignedSplitPairRow,
    AlignedDiffRow,
    AlignedColumnMetrics,
    SplitHorizontalReachabilityInput,
    SplitHorizontalReachabilityResult,
    SplitColumnSide,
    SplitSelectionPoint,
    SplitSelectionRange,
    NormalizedSplitSelection,
    RowCharSelectionRange,
  };
</script>

<script lang="ts">
  // Split Diff 左右对齐虚拟化渲染组件（12A.3）：
  // - 左右两列严格共享同一份对齐虚拟行与单一垂直滚动容器，确保垂直滚动零漂移；
  // - 左右各自独立控制长行横向滚动，不折行破坏等高行高；
  // - 空占位单元格仅作对齐补齐，无行号、不可选中、无任何操作控件；
  // - 支持 Unified ↔ Split 逻辑滚动锚点还原、大 Diff 分片按需展开与双基准空态引导。
  import { onDestroy, untrack } from 'svelte';
  import {
    createVirtualizer,
    type SvelteVirtualizer,
    type VirtualItem,
  } from '@tanstack/svelte-virtual';
  import {
    buildEmptyDiffBasisGuidance,
    type EmptyDiffBasisGuidance,
  } from './diffBasisModel';
  import { measureRenderedSideMinTrackWidthPx } from './splitHorizontalMetrics';
  import {
    createSplitSelection,
    createSplitSelectionRange,
    extendSplitSelection,
    getCodeCellAtRow,
    isSplitSelectionCollapsed,
    measureCodeViewportHorizontalRect,
    resolveCellCharOffsetFromPointer,
    resolveWordBoundsAtOffset,
    slicePlainTextWithSelection,
    sliceTokensWithSelection,
    type HorizontalViewportRect,
  } from './splitSelection';
  import {
    applyProgrammaticScrollTop,
    consumeProgrammaticScrollEcho,
    createProgrammaticScrollGuard,
    DEFAULT_DIFF_OVERSCAN,
    DEFAULT_DIFF_ROW_HEIGHT,
    DEFAULT_DIFF_VIEWPORT_HEIGHT,
    formatByteSize,
    formatTokenStyle,
    formatTruncatedReasonLabel,
    getDiffLinePrefix,
    lookupHighlightedTokens,
    makeChunkKey,
    resetProgrammaticScrollGuard,
    type VirtualWindowItem,
    type VirtualWindowSlice,
  } from './unifiedDiffFormat';
  import type { HighlightedToken } from './shiki.worker';
  import { computeVirtualWindow } from './unifiedDiffRows';
  import HunkActions from './HunkActions.svelte';

  /** 长行判定阈值（超过该字符数时启用横向同步滚动条提示） */
  const LONG_LINE_CHAR_THRESHOLD = 80;
  /** 拖选边缘持续自动滚动步进间隔（毫秒，约 60fps） */
  const DRAG_AUTO_SCROLL_INTERVAL_MS = 16;

  let {
    diff,
    highlightedLines,
    expandedChunks,
    expandingChunkKeys,
    chunkErrors,
    onExpandChunk,
    basisAvailability = {
      hasStaged: false,
      hasUnstaged: false,
      isConflicted: false,
      isPartiallyStaged: false,
    },
    onSwitchBasis,
    viewportHeight = DEFAULT_DIFF_VIEWPORT_HEIGHT,
    rowHeight = DEFAULT_DIFF_ROW_HEIGHT,
    overscan = DEFAULT_DIFF_OVERSCAN,
    initialScrollTop = 0,
    scrollAnchor = null,
    onScrollAnchorChange,
    highlightPending = false,
    highlightLanguage,
    ignoreWhitespace = false,
    hunkActionsEnabled = false,
    hunkActionBusy = false,
    pendingHunkKey = null,
    hunkAllowedActions = undefined,
    hunkUntrackedDiscardHint = null,
    hunkDisabledReason = null,
    hunkIdentityKey = undefined,
    onRequestHunkAction,
  }: SplitDiffProps = $props();

  let componentAlive = true;
  let liveHunkIdentityKey = '';
  onDestroy(() => {
    componentAlive = false;
    liveHunkIdentityKey = '';
  });

  let rootEl = $state<HTMLDivElement | null>(null);
  let scrollContainerEl = $state<HTMLDivElement | null>(null);
  let leftHScrollEl = $state<HTMLDivElement | null>(null);
  let rightHScrollEl = $state<HTMLDivElement | null>(null);
  let userScrollTop = $state<number | null>(null);
  let measuredViewportHeight = $state<number | null>(null);
  let physicalScrollTop = $state<number | null>(null);
  let leftScrollLeft = $state<number>(0);
  let rightScrollLeft = $state<number>(0);
  let leftMeasuredMinTrackPx = $state<number>(0);
  let rightMeasuredMinTrackPx = $state<number>(0);
  let splitSelection = $state<SplitSelectionRange | null>(null);
  let isDraggingSelection = $state<boolean>(false);
  let tanstackItems = $state<readonly VirtualItem[] | null>(null);
  let tanstackTotalSize = $state<number | null>(null);
  let tanstackScrollOffset = $state<number | null>(null);
  let tanstackViewportHeight = $state<number | null>(null);
  let virtualizerReady = $state<boolean>(false);
  let virtualizerRef: SvelteVirtualizer<HTMLDivElement, HTMLDivElement> | null = null;
  let lastDiffIdentity = '';
  let lastDragClientX: number | null = null;
  let lastDragClientY: number | null = null;
  let dragColumnViewportRect: HorizontalViewportRect | null = null;
  let hasPendingScrollEndpointSync = false;
  let movedByScrollSinceLastCellMove = false;
  let lastDragCrossedToOppositeSide = false;
  let dragAutoScrollRafId: number | null = null;
  let dragAutoScrollTimerId: ReturnType<typeof setTimeout> | null = null;
  const programmaticScrollGuard = createProgrammaticScrollGuard();

  const safeRowHeight = $derived<number>(
    Number.isFinite(rowHeight) && rowHeight > 0 ? rowHeight : DEFAULT_DIFF_ROW_HEIGHT,
  );
  const safeViewportHeight = $derived<number>(
    Number.isFinite(viewportHeight) && viewportHeight > 0
      ? viewportHeight
      : DEFAULT_DIFF_VIEWPORT_HEIGHT,
  );
  const safeOverscan = $derived<number>(
    Number.isFinite(overscan) && overscan >= 0 ? Math.floor(overscan) : DEFAULT_DIFF_OVERSCAN,
  );

  const alignedRows = $derived<AlignedDiffRow[]>(
    buildAlignedDiffRowsFromDiff(diff, {
      expandedChunks,
      expandingChunkKeys,
      chunkErrors,
    }),
  );

  const columnMetrics = $derived<AlignedColumnMetrics>(
    computeAlignedColumnMetrics(alignedRows),
  );

  const hasLongLine = $derived<boolean>(
    columnMetrics.maxLeftDisplayColumns > LONG_LINE_CHAR_THRESHOLD ||
      columnMetrics.maxRightDisplayColumns > LONG_LINE_CHAR_THRESHOLD ||
      leftMeasuredMinTrackPx > 0 ||
      rightMeasuredMinTrackPx > 0,
  );

  const leftTrackWidthStyle = $derived<string>(
    buildSplitTrackWidthCss(columnMetrics.maxLeftDisplayColumns, leftMeasuredMinTrackPx),
  );
  const rightTrackWidthStyle = $derived<string>(
    buildSplitTrackWidthCss(columnMetrics.maxRightDisplayColumns, rightMeasuredMinTrackPx),
  );

  /** 始终按稳定 lineKey 与当前 alignedRows 对齐后的有效选区（前置分片展开或行重排时自动重定位，失效即清空） */
  const resolvedSelection = $derived<SplitSelectionRange | null>(
    reconcileSplitSelection(alignedRows, splitSelection),
  );

  const activeSelectionSide = $derived<SplitColumnSide | null>(
    resolvedSelection !== null ? resolvedSelection.side : null,
  );
  const hasNonEmptySelection = $derived<boolean>(
    !isSplitSelectionCollapsed(resolvedSelection),
  );

  const resolvedInitialScrollTop = $derived.by<number>(() => {
    const anchorTop = resolveAlignedScrollTopForAnchor(alignedRows, scrollAnchor, safeRowHeight);
    if (anchorTop !== null) {
      return anchorTop;
    }
    return Number.isFinite(initialScrollTop) && initialScrollTop > 0 ? initialScrollTop : 0;
  });

  /** 虚拟渲染用视口高度：挂载后优先采用滚动容器实测 clientHeight，SSR/首帧或测不到有效高度时退回传入/默认 viewportHeight */
  const effectiveViewportHeight = $derived<number>(
    measuredViewportHeight !== null &&
      Number.isFinite(measuredViewportHeight) &&
      measuredViewportHeight > 0
      ? measuredViewportHeight
      : safeViewportHeight,
  );

  /** 逻辑期望滚位（优先用户主动滚动，否则保持来自跨视图锚点/初始值的逻辑滚位，不被程序化夹紧污染） */
  const effectiveScrollTop = $derived<number>(userScrollTop ?? resolvedInitialScrollTop);

  /** 当前滚动容器实际接受的物理滚位（SSR/首帧尚未完成容器同步时退回逻辑期望滚位） */
  const renderScrollTop = $derived<number>(
    physicalScrollTop !== null && Number.isFinite(physicalScrollTop)
      ? Math.max(0, physicalScrollTop)
      : effectiveScrollTop,
  );

  const fallbackWindow = $derived<VirtualWindowSlice<AlignedDiffRow>>(
    computeVirtualWindow(alignedRows, {
      scrollTop: renderScrollTop,
      viewportHeight: effectiveViewportHeight,
      rowHeight: safeRowHeight,
      overscan: safeOverscan,
    }),
  );

  const clampedEffectiveScrollTop = $derived<number>(
    Math.min(
      Math.max(0, fallbackWindow.totalHeight - effectiveViewportHeight),
      Math.max(0, renderScrollTop),
    ),
  );

  const renderedItems = $derived.by<VirtualWindowItem<AlignedDiffRow>[]>(() => {
    const tanstackOffsetSynced =
      tanstackScrollOffset !== null &&
      Math.abs(tanstackScrollOffset - clampedEffectiveScrollTop) <= safeRowHeight;
    const tanstackHeightSynced =
      tanstackViewportHeight === null ||
      Math.abs(tanstackViewportHeight - effectiveViewportHeight) <= safeRowHeight;
    const tanstackSynced = tanstackOffsetSynced && tanstackHeightSynced;
    if (tanstackSynced && tanstackItems !== null && tanstackItems.length > 0) {
      const mapped: VirtualWindowItem<AlignedDiffRow>[] = [];
      for (const vItem of tanstackItems) {
        const row = alignedRows[vItem.index];
        if (row !== undefined) {
          mapped.push({
            index: vItem.index,
            top: vItem.start,
            size: vItem.size,
            row,
          });
        }
      }
      if (mapped.length > 0) {
        return mapped;
      }
    }
    return fallbackWindow.items;
  });

  const totalHeight = $derived<number>(
    tanstackTotalSize !== null && tanstackItems !== null && tanstackItems.length > 0
      ? tanstackTotalSize
      : fallbackWindow.totalHeight,
  );

  const renderedStartIndex = $derived<number>(
    renderedItems.length > 0 ? renderedItems[0].index : 0,
  );
  const renderedEndIndex = $derived<number>(
    renderedItems.length > 0 ? renderedItems[renderedItems.length - 1].index : -1,
  );

  const loadedChunkCount = $derived.by<number>(() => {
    if (!diff.summaryOnly) {
      return diff.chunks.length;
    }
    let count = 0;
    for (const slice of diff.chunks) {
      if (expandedChunks?.has(makeChunkKey(slice.hunkIndex, slice.chunkIndex))) {
        count += 1;
      }
    }
    return count;
  });

  const showSummaryBanner = $derived<boolean>(
    diff.summaryOnly || diff.truncatedReasons.length > 0,
  );

  const effectiveIgnoreWhitespace = $derived<boolean>(
    diff.ignoreWhitespace || ignoreWhitespace,
  );

  const emptyBasisGuidance = $derived<EmptyDiffBasisGuidance>(
    buildEmptyDiffBasisGuidance(diff.basis, basisAvailability),
  );

  const columnLabels = $derived.by<{ left: string; right: string }>(() => {
    switch (diff.basis) {
      case 'Staged':
        return {
          left: '旧版本 · HEAD',
          right: '新版本 · Index（即将提交）',
        };
      case 'Commit':
        return {
          left: '旧版本 · Parent',
          right: '新版本 · Commit',
        };
      case 'Unstaged':
      default:
        return {
          left: '旧版本 · Index',
          right: '新版本 · Working Tree',
        };
    }
  });

  function readValidClientHeight(hostEl: HTMLDivElement | null): number | null {
    if (hostEl === null) {
      return null;
    }
    const height = hostEl.clientHeight;
    return Number.isFinite(height) && height > 0 ? height : null;
  }

  function syncMeasuredViewportHeight(hostEl: HTMLDivElement | null): number | null {
    const nextHeight = readValidClientHeight(hostEl);
    if (nextHeight !== null && nextHeight !== untrack(() => measuredViewportHeight)) {
      measuredViewportHeight = nextHeight;
    }
    return nextHeight;
  }

  // 挂载后实测滚动容器真实 clientHeight，并通过 ResizeObserver 持续跟踪 flex 布局变化
  $effect(() => {
    const hostEl = scrollContainerEl;
    if (hostEl === null) {
      measuredViewportHeight = null;
      return;
    }
    syncMeasuredViewportHeight(hostEl);

    if (typeof ResizeObserver === 'undefined') {
      return;
    }
    const observer = new ResizeObserver(() => {
      syncMeasuredViewportHeight(hostEl);
      if (Number.isFinite(hostEl.scrollTop)) {
        const observedTop = Math.max(0, hostEl.scrollTop);
        if (observedTop !== untrack(() => physicalScrollTop)) {
          physicalScrollTop = observedTop;
        }
      }
    });
    observer.observe(hostEl);
    return () => {
      observer.disconnect();
    };
  });

  // 切换文件/基准/忽略空白/源指纹时重置垂直与横向滚动位置、实测轨道与单列选区
  $effect(() => {
    const nextIdentity = `${diff.repoId}|${diff.commitOid ?? ''}|${diff.parentOid ?? ''}|${diff.repoPath}|${diff.basis}|${diff.ignoreWhitespace ? 'iw1' : 'iw0'}|${diff.sourceFingerprint}`;
    if (lastDiffIdentity !== '' && lastDiffIdentity !== nextIdentity) {
      userScrollTop = null;
      physicalScrollTop = null;
      leftScrollLeft = 0;
      rightScrollLeft = 0;
      leftMeasuredMinTrackPx = 0;
      rightMeasuredMinTrackPx = 0;
      splitSelection = null;
      stopSelectionDrag();
      resetProgrammaticScrollGuard(programmaticScrollGuard);
      const targetTop = untrack(() => resolvedInitialScrollTop);
      if (scrollContainerEl !== null) {
        syncMeasuredViewportHeight(scrollContainerEl);
        const applied = applyProgrammaticScrollTop(
          programmaticScrollGuard,
          scrollContainerEl,
          targetTop,
        );
        physicalScrollTop = applied.acceptedTop;
      }
      if (leftHScrollEl !== null) {
        leftHScrollEl.scrollLeft = 0;
      }
      if (rightHScrollEl !== null) {
        rightHScrollEl.scrollLeft = 0;
      }
    }
    lastDiffIdentity = nextIdentity;
  });

  // 挂载或未主动滚动期间同步还原来自 Unified ↔ Split 的逻辑锚点滚动偏移（仅记录容器实际接受的物理滚位，不覆盖原始逻辑锚点）
  $effect(() => {
    const hostEl = scrollContainerEl;
    if (hostEl === null || userScrollTop !== null) {
      return;
    }
    syncMeasuredViewportHeight(hostEl);
    const targetTop = resolvedInitialScrollTop;
    const applied = applyProgrammaticScrollTop(programmaticScrollGuard, hostEl, targetTop);
    physicalScrollTop = applied.acceptedTop;
  });

  function syncMeasuredHorizontalTracks(): void {
    const hostEl = scrollContainerEl;
    if (hostEl === null) {
      return;
    }
    const nextLeft = measureRenderedSideMinTrackWidthPx(hostEl, 'left', leftHScrollEl);
    if (nextLeft > untrack(() => leftMeasuredMinTrackPx)) {
      leftMeasuredMinTrackPx = nextLeft;
    }
    const nextRight = measureRenderedSideMinTrackWidthPx(hostEl, 'right', rightHScrollEl);
    if (nextRight > untrack(() => rightMeasuredMinTrackPx)) {
      rightMeasuredMinTrackPx = nextRight;
    }
  }

  // 运行时采集当前可见窗口内最长代码行的真实 DOM 溢出宽度，作为宽 CJK/粗体字形的像素兜底
  $effect(() => {
    const hostEl = scrollContainerEl;
    void leftHScrollEl;
    void rightHScrollEl;
    void renderedItems;
    if (hostEl === null) {
      return;
    }
    untrack(() => {
      syncMeasuredHorizontalTracks();
    });

    if (typeof ResizeObserver === 'undefined') {
      return;
    }
    const observer = new ResizeObserver(() => {
      syncMeasuredHorizontalTracks();
    });
    observer.observe(hostEl);
    return () => {
      observer.disconnect();
    };
  });

  // 对齐行重建（如展开前置分片）后按稳定 lineKey 同步回写选区状态，无法唯一定位时安全清空
  $effect(() => {
    const current = untrack(() => splitSelection);
    if (current === null) {
      return;
    }
    const reconciled = reconcileSplitSelection(alignedRows, current);
    if (reconciled === null) {
      splitSelection = null;
      stopSelectionDrag();
      return;
    }
    if (
      reconciled.anchor.rowIndex !== current.anchor.rowIndex ||
      reconciled.anchor.charOffset !== current.anchor.charOffset ||
      reconciled.focus.rowIndex !== current.focus.rowIndex ||
      reconciled.focus.charOffset !== current.focus.charOffset
    ) {
      splitSelection = reconciled;
    }
  });

  // 拖选期间虚拟窗口行挂载或横向滚位更新后，用最后一次指针坐标对真实挂载节点重新校正终点
  $effect(() => {
    if (!isDraggingSelection) {
      return;
    }
    void renderedItems;
    void leftScrollLeft;
    void rightScrollLeft;
    if (
      (hasPendingScrollEndpointSync || movedByScrollSinceLastCellMove) &&
      lastDragClientY !== null
    ) {
      untrack(() => {
        extendSelectionFromClientPoint(lastDragClientX ?? undefined, lastDragClientY ?? undefined);
      });
    }
  });

  // 拖选进行期间挂载窗口级指针监听，支持跨虚拟窗口滚屏、边缘持续自动滚动与松手最终校正
  $effect(() => {
    if (!isDraggingSelection || typeof window === 'undefined') {
      stopDragAutoScroll();
      return;
    }
    const handleWindowPointerMove = (event: PointerEvent): void => {
      if (typeof event.clientX === 'number' && Number.isFinite(event.clientX)) {
        lastDragClientX = event.clientX;
      }
      if (typeof event.clientY === 'number' && Number.isFinite(event.clientY)) {
        lastDragClientY = event.clientY;
      }
      lastDragCrossedToOppositeSide = false;
      movedByScrollSinceLastCellMove = false;
      extendSelectionFromClientPoint(lastDragClientX ?? undefined, lastDragClientY ?? undefined);
      syncDragAutoScroll();
    };
    const handleWindowPointerUp = (event: PointerEvent): void => {
      const hasEventX = typeof event.clientX === 'number' && Number.isFinite(event.clientX);
      const hasEventY = typeof event.clientY === 'number' && Number.isFinite(event.clientY);
      const finalClientX = hasEventX ? event.clientX : lastDragClientX;
      const finalClientY = hasEventY ? event.clientY : lastDragClientY;
      // 跨屏滚动或自动滚动后松手，或原生事件携带最终指针坐标时，强制基于当前已挂载行完成最终校正
      if (
        finalClientY !== null &&
        (hasPendingScrollEndpointSync ||
          movedByScrollSinceLastCellMove ||
          (!lastDragCrossedToOppositeSide && (hasEventX || hasEventY)))
      ) {
        extendSelectionFromClientPoint(finalClientX ?? undefined, finalClientY);
      }
      stopSelectionDrag();
    };
    const handleWindowPointerCancel = (): void => {
      stopSelectionDrag();
    };

    window.addEventListener('pointermove', handleWindowPointerMove);
    window.addEventListener('pointerup', handleWindowPointerUp);
    window.addEventListener('pointercancel', handleWindowPointerCancel);
    return () => {
      stopDragAutoScroll();
      window.removeEventListener('pointermove', handleWindowPointerMove);
      window.removeEventListener('pointerup', handleWindowPointerUp);
      window.removeEventListener('pointercancel', handleWindowPointerCancel);
    };
  });

  // 存在有效单列选区时监听窗口级 copy 事件（兼容菜单复制与原生选区已因跨屏卸载失效的场景）
  $effect(() => {
    if (!hasNonEmptySelection || typeof window === 'undefined') {
      return;
    }
    const handleWindowCopy = (event: ClipboardEvent): void => {
      if (event.defaultPrevented) {
        return;
      }
      if (isEditableTarget(event.target) || isEditableTarget(document.activeElement)) {
        return;
      }
      if (
        rootEl !== null &&
        !isNodeInsideContainer(event.target, rootEl) &&
        !isNodeInsideContainer(document.activeElement, rootEl)
      ) {
        return;
      }
      writeSelectionToClipboardEvent(event);
    };
    window.addEventListener('copy', handleWindowCopy);
    return () => {
      window.removeEventListener('copy', handleWindowCopy);
    };
  });

  // 浏览器运行时挂载单一 @tanstack/svelte-virtual 驱动左右共享的垂直虚拟滚动
  $effect(() => {
    if (typeof window === 'undefined' || scrollContainerEl === null) {
      virtualizerRef = null;
      virtualizerReady = false;
      tanstackItems = null;
      tanstackTotalSize = null;
      tanstackScrollOffset = null;
      tanstackViewportHeight = null;
      return;
    }

    const hostEl = scrollContainerEl;
    const measuredInitHeight = syncMeasuredViewportHeight(hostEl);
    const initCount = untrack(() => alignedRows.length);
    const initSize = untrack(() => safeRowHeight);
    const initScan = untrack(() => safeOverscan);
    const initHeight = measuredInitHeight ?? untrack(() => effectiveViewportHeight);
    const initOffset = untrack(() => renderScrollTop);

    const virtualizerStore = createVirtualizer<HTMLDivElement, HTMLDivElement>({
      count: initCount,
      getScrollElement: () => hostEl,
      estimateSize: () => initSize,
      overscan: initScan,
      initialRect: { width: 800, height: initHeight },
      initialOffset: initOffset,
    });

    const unsubscribe = virtualizerStore.subscribe(
      (instance: SvelteVirtualizer<HTMLDivElement, HTMLDivElement>) => {
        virtualizerRef = instance;
        virtualizerReady = true;
        tanstackItems = instance.getVirtualItems();
        tanstackTotalSize = instance.getTotalSize();
        tanstackScrollOffset = instance.scrollOffset ?? 0;
        const rectHeight = instance.scrollRect?.height;
        tanstackViewportHeight =
          typeof rectHeight === 'number' && Number.isFinite(rectHeight) && rectHeight > 0
            ? rectHeight
            : null;
      },
    );

    return () => {
      unsubscribe();
      virtualizerRef = null;
      virtualizerReady = false;
      tanstackItems = null;
      tanstackTotalSize = null;
      tanstackScrollOffset = null;
      tanstackViewportHeight = null;
    };
  });

  // 对齐行数、行高或视口尺寸变更时增量更新虚拟化器参数，不重建滚动容器
  $effect(() => {
    if (!virtualizerReady) {
      return;
    }
    const count = alignedRows.length;
    const estSize = safeRowHeight;
    const scan = safeOverscan;
    const vpHeight = effectiveViewportHeight;
    untrack(() => {
      virtualizerRef?.setOptions({
        count,
        estimateSize: () => estSize,
        overscan: scan,
        initialRect: { width: 800, height: vpHeight },
      });
    });
  });

  function isEditableTarget(node: unknown): boolean {
    if (node === null || node === undefined || typeof node !== 'object') {
      return false;
    }
    const tag = Reflect.get(node, 'tagName');
    if (typeof tag === 'string') {
      const upper = tag.toUpperCase();
      if (upper === 'INPUT' || upper === 'TEXTAREA' || upper === 'SELECT') {
        return true;
      }
    }
    return Reflect.get(node, 'isContentEditable') === true;
  }

  function isNodeInsideContainer(node: unknown, container: HTMLElement): boolean {
    let cur: unknown = node;
    while (cur !== null && cur !== undefined && typeof cur === 'object') {
      if (cur === container) {
        return true;
      }
      const nextParent = Reflect.get(cur, 'parentNode') ?? Reflect.get(cur, 'parent');
      cur = nextParent;
    }
    return false;
  }

  function stopDragAutoScroll(): void {
    if (typeof window !== 'undefined') {
      if (dragAutoScrollRafId !== null && typeof window.cancelAnimationFrame === 'function') {
        window.cancelAnimationFrame(dragAutoScrollRafId);
      }
    }
    if (dragAutoScrollTimerId !== null) {
      clearTimeout(dragAutoScrollTimerId);
    }
    dragAutoScrollRafId = null;
    dragAutoScrollTimerId = null;
  }

  function stopSelectionDrag(): void {
    stopDragAutoScroll();
    isDraggingSelection = false;
    lastDragClientX = null;
    lastDragClientY = null;
    dragColumnViewportRect = null;
    hasPendingScrollEndpointSync = false;
    movedByScrollSinceLastCellMove = false;
    lastDragCrossedToOppositeSide = false;
  }

  function getViewportScrollMetrics(hostEl: HTMLDivElement): {
    readonly top: number;
    readonly bottom: number;
    readonly maxScrollTop: number;
  } | null {
    const rect =
      typeof hostEl.getBoundingClientRect === 'function'
        ? hostEl.getBoundingClientRect()
        : null;
    if (rect === null || rect.height <= 0) {
      return null;
    }
    const layoutScrollHeight = Math.max(
      Number.isFinite(hostEl.scrollHeight) ? hostEl.scrollHeight : 0,
      totalHeight,
    );
    return {
      top: rect.top,
      bottom: rect.top + rect.height,
      maxScrollTop: Math.max(0, layoutScrollHeight - rect.height),
    };
  }

  function findRenderedCodeCellElement(
    rowIndex: number,
    side: SplitColumnSide,
  ): Element | null {
    if (scrollContainerEl === null || typeof scrollContainerEl.querySelectorAll !== 'function') {
      return null;
    }
    const targetIndex = String(rowIndex);
    const cells = scrollContainerEl.querySelectorAll('[data-testid="split-cell-code"]');
    for (const cell of cells) {
      if (
        cell.getAttribute('data-side') === side &&
        cell.getAttribute('data-aligned-index') === targetIndex
      ) {
        return cell;
      }
    }
    return null;
  }

  function findAnyRenderedCodeCellElement(side: SplitColumnSide): Element | null {
    if (scrollContainerEl === null || typeof scrollContainerEl.querySelectorAll !== 'function') {
      return null;
    }
    const cells = scrollContainerEl.querySelectorAll('[data-testid="split-cell-code"]');
    for (const cell of cells) {
      if (cell.getAttribute('data-side') === side) {
        return cell;
      }
    }
    return null;
  }

  function extendSelectionFromClientPoint(
    clientX: number | undefined,
    clientY: number | undefined,
  ): void {
    const current = resolvedSelection;
    const hostEl = scrollContainerEl;
    if (current === null || hostEl === null || alignedRows.length === 0) {
      return;
    }
    if (typeof clientY !== 'number' || !Number.isFinite(clientY)) {
      return;
    }
    const rect =
      typeof hostEl.getBoundingClientRect === 'function'
        ? hostEl.getBoundingClientRect()
        : null;
    if (rect === null || rect.height <= 0) {
      return;
    }
    // 指针拖出视口上/下边缘外时将落点 Y 夹紧至视口可见边界内，确保命中可见边界行并随自动滚动推进
    const clampedClientY = Math.min(
      Math.max(rect.top, rect.top + rect.height - 1),
      Math.max(rect.top, clientY),
    );
    const currentScrollTop = Number.isFinite(hostEl.scrollTop) ? hostEl.scrollTop : renderScrollTop;
    const relativeY = clampedClientY - rect.top + currentScrollTop;
    const rawRowIndex = Math.floor(relativeY / safeRowHeight);
    const targetRowIndex = Math.min(alignedRows.length - 1, Math.max(0, rawRowIndex));
    const cell = getCodeCellAtRow(alignedRows, targetRowIndex, current.side);

    if (cell === null) {
      hasPendingScrollEndpointSync = false;
      splitSelection = extendSplitSelection(alignedRows, current, targetRowIndex, 0);
      return;
    }

    const sideScrollLeft = current.side === 'left' ? leftScrollLeft : rightScrollLeft;
    const renderedCellEl = findRenderedCodeCellElement(targetRowIndex, current.side);
    const columnFallbackCellEl =
      renderedCellEl === null ? findAnyRenderedCodeCellElement(current.side) : null;
    const measuredRect = measureCodeViewportHorizontalRect(renderedCellEl ?? columnFallbackCellEl);
    if (measuredRect !== null) {
      dragColumnViewportRect = measuredRect;
    }
    // 目标虚拟行尚未挂载时挂起一次挂载后重算标记，待新虚拟窗口挂载后以真实目标节点完成校正
    hasPendingScrollEndpointSync = renderedCellEl === null;

    const fallbackEdge = targetRowIndex >= current.anchor.rowIndex ? 'end' : 'start';
    const charOffset = resolveCellCharOffsetFromPointer({
      content: cell.line.content,
      clientX,
      clientY: clampedClientY,
      cellEl: renderedCellEl,
      columnFallbackCellEl,
      fallbackViewportRect: dragColumnViewportRect,
      sideScrollLeft,
      fallbackEdge,
    });
    splitSelection = extendSplitSelection(alignedRows, current, targetRowIndex, charOffset);
  }

  function performDragAutoScrollStep(): boolean {
    const hostEl = scrollContainerEl;
    if (
      !isDraggingSelection ||
      resolvedSelection === null ||
      hostEl === null ||
      lastDragClientY === null
    ) {
      return false;
    }
    const metrics = getViewportScrollMetrics(hostEl);
    if (metrics === null) {
      return false;
    }
    const deltaY = computeDragAutoScrollDelta({
      clientY: lastDragClientY,
      viewportTop: metrics.top,
      viewportBottom: metrics.bottom,
      rowHeight: safeRowHeight,
    });
    if (deltaY === 0) {
      return false;
    }
    const currentTop = Number.isFinite(hostEl.scrollTop) ? hostEl.scrollTop : renderScrollTop;
    const targetTop = Math.min(metrics.maxScrollTop, Math.max(0, currentTop + deltaY));
    if (Math.abs(targetTop - currentTop) < 0.5) {
      return false;
    }
    hostEl.scrollTop = targetTop;
    const appliedTop = Number.isFinite(hostEl.scrollTop) ? hostEl.scrollTop : targetTop;
    if (Math.abs(appliedTop - currentTop) < 0.5) {
      return false;
    }
    userScrollTop = appliedTop;
    physicalScrollTop = appliedTop;
    movedByScrollSinceLastCellMove = true;
    hasPendingScrollEndpointSync = true;
    extendSelectionFromClientPoint(lastDragClientX ?? undefined, lastDragClientY);
    syncMeasuredHorizontalTracks();
    onScrollAnchorChange?.(captureAlignedScrollAnchor(alignedRows, appliedTop, safeRowHeight));
    return true;
  }

  function scheduleNextDragAutoScroll(immediateFrame: boolean): void {
    if (typeof window === 'undefined' || !isDraggingSelection) {
      return;
    }
    if (dragAutoScrollRafId !== null || dragAutoScrollTimerId !== null) {
      return;
    }
    const runTick = (): void => {
      dragAutoScrollRafId = null;
      dragAutoScrollTimerId = null;
      const progressed = performDragAutoScrollStep();
      if (progressed && isDraggingSelection) {
        scheduleNextDragAutoScroll(false);
      }
    };
    if (immediateFrame && typeof window.requestAnimationFrame === 'function') {
      dragAutoScrollRafId = window.requestAnimationFrame(() => {
        runTick();
      });
      return;
    }
    dragAutoScrollTimerId = setTimeout(runTick, DRAG_AUTO_SCROLL_INTERVAL_MS);
  }

  function syncDragAutoScroll(): void {
    const hostEl = scrollContainerEl;
    if (!isDraggingSelection || hostEl === null || lastDragClientY === null) {
      stopDragAutoScroll();
      return;
    }
    const metrics = getViewportScrollMetrics(hostEl);
    if (metrics === null) {
      stopDragAutoScroll();
      return;
    }
    const deltaY = computeDragAutoScrollDelta({
      clientY: lastDragClientY,
      viewportTop: metrics.top,
      viewportBottom: metrics.bottom,
      rowHeight: safeRowHeight,
    });
    if (deltaY === 0) {
      stopDragAutoScroll();
      return;
    }
    scheduleNextDragAutoScroll(true);
  }

  function handleCodeCellPointerDown(
    event: PointerEvent & { currentTarget: HTMLDivElement },
    rowIndex: number,
    side: SplitColumnSide,
    cell: AlignedCodeCell,
  ): void {
    // 仅处理主键（鼠标左键）起选，避免拦截右键菜单或非交互操作
    if (typeof event.button === 'number' && event.button !== 0) {
      return;
    }
    event.preventDefault();
    if (scrollContainerEl !== null && typeof scrollContainerEl.focus === 'function') {
      scrollContainerEl.focus();
    }

    const sideScrollLeft = side === 'left' ? leftScrollLeft : rightScrollLeft;
    const measuredRect = measureCodeViewportHorizontalRect(event.currentTarget);
    const charOffset = resolveCellCharOffsetFromPointer({
      content: cell.line.content,
      clientX: event.clientX,
      clientY: event.clientY,
      cellEl: event.currentTarget,
      fallbackViewportRect: measuredRect,
      sideScrollLeft,
      fallbackEdge: 'start',
    });

    // 支持 Shift+点击 在同一列跨屏快速扩展选区
    if (event.shiftKey && resolvedSelection !== null && resolvedSelection.side === side) {
      splitSelection = extendSplitSelection(alignedRows, resolvedSelection, rowIndex, charOffset);
      stopSelectionDrag();
      return;
    }

    // 三击选中整行，双击按单词边界选中
    if (typeof event.detail === 'number' && event.detail >= 3) {
      splitSelection = createSplitSelectionRange(
        alignedRows,
        side,
        rowIndex,
        0,
        cell.line.content.length,
      );
      stopSelectionDrag();
      return;
    }
    if (typeof event.detail === 'number' && event.detail === 2) {
      const bounds = resolveWordBoundsAtOffset(cell.line.content, charOffset);
      splitSelection = createSplitSelectionRange(
        alignedRows,
        side,
        rowIndex,
        bounds.startOffset,
        bounds.endOffset,
      );
      stopSelectionDrag();
      return;
    }

    stopDragAutoScroll();
    splitSelection = createSplitSelection(alignedRows, side, rowIndex, charOffset);
    isDraggingSelection = splitSelection !== null;
    dragColumnViewportRect = measuredRect;
    hasPendingScrollEndpointSync = false;
    movedByScrollSinceLastCellMove = false;
    lastDragCrossedToOppositeSide = false;
    lastDragClientX =
      typeof event.clientX === 'number' && Number.isFinite(event.clientX) ? event.clientX : null;
    lastDragClientY =
      typeof event.clientY === 'number' && Number.isFinite(event.clientY) ? event.clientY : null;
  }

  function handleCodeCellPointerMove(
    event: PointerEvent & { currentTarget: HTMLDivElement },
    rowIndex: number,
    side: SplitColumnSide,
    cell: AlignedCodeCell,
  ): void {
    const current = resolvedSelection;
    if (!isDraggingSelection || current === null) {
      return;
    }
    if (typeof event.clientX === 'number' && Number.isFinite(event.clientX)) {
      lastDragClientX = event.clientX;
    }
    if (typeof event.clientY === 'number' && Number.isFinite(event.clientY)) {
      lastDragClientY = event.clientY;
    }
    movedByScrollSinceLastCellMove = false;
    hasPendingScrollEndpointSync = false;

    // 指针滑入另一列时，仍严格锁定在起始列，仅更新行位置而绝不混入另一列文本
    if (side !== current.side) {
      lastDragCrossedToOppositeSide = true;
      const lockedCell = getCodeCellAtRow(alignedRows, rowIndex, current.side);
      const lockedOffset =
        lockedCell !== null
          ? rowIndex >= current.anchor.rowIndex
            ? lockedCell.line.content.length
            : 0
          : 0;
      splitSelection = extendSplitSelection(alignedRows, current, rowIndex, lockedOffset);
      syncDragAutoScroll();
      event.stopPropagation();
      return;
    }

    lastDragCrossedToOppositeSide = false;
    const measuredRect = measureCodeViewportHorizontalRect(event.currentTarget);
    if (measuredRect !== null) {
      dragColumnViewportRect = measuredRect;
    }
    const sideScrollLeft = side === 'left' ? leftScrollLeft : rightScrollLeft;
    const fallbackEdge = rowIndex >= current.anchor.rowIndex ? 'end' : 'start';
    const charOffset = resolveCellCharOffsetFromPointer({
      content: cell.line.content,
      clientX: event.clientX,
      clientY: event.clientY,
      cellEl: event.currentTarget,
      fallbackViewportRect: dragColumnViewportRect,
      sideScrollLeft,
      fallbackEdge,
    });
    splitSelection = extendSplitSelection(alignedRows, current, rowIndex, charOffset);
    syncDragAutoScroll();
    event.stopPropagation();
  }

  function writeSelectionToClipboardEvent(event: ClipboardEvent): boolean {
    if (!hasNonEmptySelection || resolvedSelection === null) {
      return false;
    }
    const selectedText = extractSelectedSplitText(alignedRows, resolvedSelection);
    if (selectedText.length === 0) {
      return false;
    }
    if (event.clipboardData && typeof event.clipboardData.setData === 'function') {
      event.clipboardData.setData('text/plain', selectedText);
      event.preventDefault();
      return true;
    }
    return false;
  }

  function handleCopyEvent(event: ClipboardEvent): void {
    if (isEditableTarget(event.target)) {
      return;
    }
    writeSelectionToClipboardEvent(event);
  }

  function handleRootKeyDown(event: KeyboardEvent): void {
    if (isEditableTarget(event.target)) {
      return;
    }
    if (event.key === 'Escape' && (splitSelection !== null || resolvedSelection !== null)) {
      splitSelection = null;
      stopSelectionDrag();
      return;
    }
    const isCopyShortcut =
      (event.metaKey || event.ctrlKey) &&
      !event.altKey &&
      typeof event.key === 'string' &&
      event.key.toLowerCase() === 'c';
    if (!isCopyShortcut || !hasNonEmptySelection || resolvedSelection === null) {
      return;
    }
    const nativeSelText =
      typeof window !== 'undefined' && typeof window.getSelection === 'function'
        ? (window.getSelection()?.toString() ?? '')
        : '';
    // 若浏览器当前无可用原生选区（含跨屏卸载后原生选区失效），直接基于独立行模型写入系统剪贴板
    if (nativeSelText.length === 0) {
      const selectedText = extractSelectedSplitText(alignedRows, resolvedSelection);
      if (selectedText.length > 0) {
        event.preventDefault();
        if (
          typeof navigator !== 'undefined' &&
          navigator.clipboard !== undefined &&
          typeof navigator.clipboard.writeText === 'function'
        ) {
          void navigator.clipboard.writeText(selectedText).catch(() => {
            // 受限宿主或权限拒绝时安全降级，不抛出未捕获异常
          });
        }
      }
    }
  }

  function handleViewportScroll(event: UIEvent & { currentTarget: HTMLDivElement }): void {
    const nextTop = event.currentTarget.scrollTop;
    const normalizedTop = Number.isFinite(nextTop) && nextTop > 0 ? nextTop : 0;
    syncMeasuredViewportHeight(event.currentTarget);
    physicalScrollTop = normalizedTop;
    if (consumeProgrammaticScrollEcho(programmaticScrollGuard, nextTop)) {
      return;
    }
    userScrollTop = normalizedTop;
    if (isDraggingSelection && lastDragClientY !== null) {
      movedByScrollSinceLastCellMove = true;
      hasPendingScrollEndpointSync = true;
      extendSelectionFromClientPoint(lastDragClientX ?? undefined, lastDragClientY);
    }
    syncMeasuredHorizontalTracks();
    onScrollAnchorChange?.(captureAlignedScrollAnchor(alignedRows, normalizedTop, safeRowHeight));
  }

  function handleLeftHScroll(event: UIEvent & { currentTarget: HTMLDivElement }): void {
    syncMeasuredHorizontalTracks();
    leftScrollLeft = Math.max(0, event.currentTarget.scrollLeft);
  }

  function handleRightHScroll(event: UIEvent & { currentTarget: HTMLDivElement }): void {
    syncMeasuredHorizontalTracks();
    rightScrollLeft = Math.max(0, event.currentTarget.scrollLeft);
  }

  function handleViewportWheel(event: WheelEvent & { currentTarget: HTMLDivElement }): void {
    const horizontalDelta =
      Math.abs(event.deltaX) > Math.abs(event.deltaY)
        ? event.deltaX
        : event.shiftKey && event.deltaY !== 0
          ? event.deltaY
          : 0;
    if (horizontalDelta === 0) {
      return;
    }
    const rect =
      typeof event.currentTarget.getBoundingClientRect === 'function'
        ? event.currentTarget.getBoundingClientRect()
        : null;
    const isRightSide =
      rect !== null && rect.width > 0 && event.clientX >= rect.left + rect.width / 2;
    const targetBar = isRightSide ? rightHScrollEl : leftHScrollEl;
    if (targetBar !== null) {
      const nextLeft = Math.max(0, targetBar.scrollLeft + horizontalDelta);
      targetBar.scrollLeft = nextLeft;
      if (isRightSide) {
        rightScrollLeft = targetBar.scrollLeft;
      } else {
        leftScrollLeft = targetBar.scrollLeft;
      }
    } else if (isRightSide) {
      rightScrollLeft = Math.max(0, rightScrollLeft + horizontalDelta);
    } else {
      leftScrollLeft = Math.max(0, leftScrollLeft + horizontalDelta);
    }
  }

  function triggerExpandChunk(slice: DiffChunkSlice): void {
    if (!onExpandChunk) {
      return;
    }
    void onExpandChunk(slice);
  }

  function resolvePendingActionForHunk(hunkIndex: number): HunkAction | null {
    if (pendingHunkKey === null) {
      return null;
    }
    if (pendingHunkKey === `${hunkIndex}:Stage`) {
      return 'Stage';
    }
    if (pendingHunkKey === `${hunkIndex}:Unstage`) {
      return 'Unstage';
    }
    if (pendingHunkKey === `${hunkIndex}:Discard`) {
      return 'Discard';
    }
    return null;
  }

  const effectiveHunkIdentityKey = $derived<string>(
    hunkIdentityKey !== undefined && hunkIdentityKey.length > 0
      ? hunkIdentityKey
      : `${diff.repoId}|${diff.repoPath}|${diff.basis}|${effectiveIgnoreWhitespace ? 'iw1' : 'iw0'}|${diff.sourceFingerprint}|${diff.stateVersion}|${diff.indexVersion}`,
  );

  $effect.pre(() => {
    liveHunkIdentityKey = effectiveHunkIdentityKey;
  });

  /**
   * 为单个 Split Hunk 头部创建冻结完整 Diff 身份快照的触发回调（R2-P1-01）：
   * - 创建时即冻结 repoId/repoPath/basis/sourceFingerprint/双版本与回调引用；
   * - 执行时严禁重读当前最新 diff 去拼装请求，仅比对冻结身份与实时身份是否完全一致。
   */
  function createFrozenHunkTrigger(
    row: AlignedHunkHeaderRow,
    capturedDiff: DiffResponse,
    capturedHandler: ((target: HunkHeaderTarget, action: HunkAction) => void) | undefined,
    capturedIdentityKey: string,
  ): (action: HunkAction) => void {
    const frozenTarget: HunkHeaderTarget = Object.freeze({
      hunkId: row.hunkId,
      hunkIndex: row.hunkIndex,
      title: row.title,
      lineCount: row.lineCount,
      byteSize: row.byteSize,
      boundRepoId: capturedDiff.repoId,
      boundRepoPath: capturedDiff.repoPath,
      boundBasis: capturedDiff.basis,
      boundSourceFingerprint: capturedDiff.sourceFingerprint,
      boundExpectedStateVersion: capturedDiff.stateVersion,
      boundExpectedIndexVersion: capturedDiff.indexVersion,
    });
    return (action: HunkAction): void => {
      if (!componentAlive || !capturedHandler) {
        return;
      }
      if (liveHunkIdentityKey !== '' && liveHunkIdentityKey !== capturedIdentityKey) {
        return;
      }
      if (
        !hunkActionsEnabled ||
        diff.basis === 'Commit' ||
        effectiveHunkIdentityKey !== capturedIdentityKey ||
        onRequestHunkAction !== capturedHandler ||
        diff.repoId !== capturedDiff.repoId ||
        diff.repoPath !== capturedDiff.repoPath ||
        diff.basis !== capturedDiff.basis ||
        diff.sourceFingerprint !== capturedDiff.sourceFingerprint ||
        diff.stateVersion !== capturedDiff.stateVersion ||
        diff.indexVersion !== capturedDiff.indexVersion
      ) {
        return;
      }
      capturedHandler(frozenTarget, action);
    };
  }

  function getCodeCellClass(cell: AlignedCodeCell): string {
    switch (cell.line.kind) {
      case 'Addition':
        return 'split-cell-addition';
      case 'Deletion':
        return 'split-cell-deletion';
      case 'NoNewline':
        return 'split-cell-nonewline';
      case 'Context':
      default:
        return 'split-cell-context';
    }
  }

  function getHighlightedTokens(lineKey: string): readonly HighlightedToken[] | null {
    const tokens = lookupHighlightedTokens(highlightedLines, lineKey);
    return tokens && tokens.length > 0 ? tokens : null;
  }
</script>

{#snippet renderPlaceholderCell(side: 'left' | 'right')}
  <div
    class={[
      'split-cell',
      side === 'left' ? 'split-cell-left' : 'split-cell-right',
      'split-cell-placeholder',
    ]}
    data-testid="split-cell-placeholder"
    data-side={side}
    data-cell-kind="placeholder"
    data-placeholder="true"
    data-interactive="false"
    aria-hidden="true"
  >
    <span class="split-gutter-num split-gutter-placeholder"></span>
    <span class="split-gutter-prefix split-gutter-placeholder"></span>
    <span class="split-placeholder-fill"></span>
  </div>
{/snippet}

{#snippet renderCodeCell(
  cell: AlignedCodeCell,
  rowIndex: number,
  side: 'left' | 'right',
  sideScrollLeft: number,
  tokens: readonly HighlightedToken[] | null,
  rowSelRange: RowCharSelectionRange | null,
)}
  <div
    class={[
      'split-cell',
      side === 'left' ? 'split-cell-left' : 'split-cell-right',
      getCodeCellClass(cell),
      rowSelRange !== null && 'split-cell-selected',
    ]}
    role="gridcell"
    tabindex="-1"
    data-testid="split-cell-code"
    data-side={side}
    data-cell-kind="code"
    data-placeholder="false"
    data-interactive="true"
    data-aligned-index={rowIndex}
    data-continuation={cell.isContinuation ? 'true' : 'false'}
    data-selected={rowSelRange !== null ? 'true' : 'false'}
    data-line-kind={cell.line.kind}
    data-hunk-id={cell.hunkId}
    data-line-key={cell.lineKey}
    data-line-number={cell.lineNumber ?? ''}
    onpointerdown={(event) => handleCodeCellPointerDown(event, rowIndex, side, cell)}
    onpointermove={(event) => handleCodeCellPointerMove(event, rowIndex, side, cell)}
  >
    <span class="split-gutter-num" aria-hidden="true">
      {cell.lineNumber ?? ''}
    </span>
    <span class="split-gutter-prefix" aria-hidden="true">
      {getDiffLinePrefix(cell.line.kind)}
    </span>
    <div class="split-code-viewport">
      <code
        class="split-line-code diff-content"
        style={sideScrollLeft > 0 ? `transform: translateX(-${sideScrollLeft}px);` : undefined}
      >
        {#if tokens !== null}
          {#each sliceTokensWithSelection(tokens, rowSelRange) as seg (`${seg.keySuffix}:${seg.token.offset}`)}
            <span
              class={['diff-token', seg.selected && 'diff-token-selected']}
              style={formatTokenStyle(seg.token)}
            >{seg.text}</span>
          {/each}
        {:else if rowSelRange !== null}
          {#each slicePlainTextWithSelection(cell.line.content, rowSelRange) as seg, segIdx (segIdx)}
            {#if seg.selected}
              <mark class="split-selection-mark">{seg.text}</mark>
            {:else}
              {seg.text}
            {/if}
          {/each}
        {:else}
          {cell.line.content}
        {/if}
      </code>
    </div>
  </div>
{/snippet}

<div
  {@attach (node) => { rootEl = node; return () => { rootEl = null; }; }}
  class="split-diff-root"
  data-testid="split-diff-root"
  data-basis={diff.basis}
  data-summary-only={diff.summaryOnly ? 'true' : 'false'}
  data-highlight-pending={highlightPending ? 'true' : 'false'}
  data-highlight-lang={highlightLanguage ?? ''}
  data-has-long-line={hasLongLine ? 'true' : 'false'}
  data-max-left-chars={columnMetrics.maxLeftChars}
  data-max-right-chars={columnMetrics.maxRightChars}
  data-max-left-display-cols={columnMetrics.maxLeftDisplayColumns}
  data-max-right-display-cols={columnMetrics.maxRightDisplayColumns}
  data-left-scroll-left={leftScrollLeft}
  data-right-scroll-left={rightScrollLeft}
  data-selection-side={activeSelectionSide ?? ''}
  data-selection-active={hasNonEmptySelection ? 'true' : 'false'}
  data-selection-anchor-row={resolvedSelection !== null ? resolvedSelection.anchor.rowIndex : ''}
  data-selection-anchor-key={resolvedSelection !== null ? resolvedSelection.anchor.lineKey : ''}
  data-selection-anchor-offset={resolvedSelection !== null ? resolvedSelection.anchor.charOffset : ''}
  data-selection-focus-row={resolvedSelection !== null ? resolvedSelection.focus.rowIndex : ''}
  data-selection-focus-key={resolvedSelection !== null ? resolvedSelection.focus.lineKey : ''}
  data-selection-focus-offset={resolvedSelection !== null ? resolvedSelection.focus.charOffset : ''}
  oncopy={handleCopyEvent}
>
  {#if showSummaryBanner}
    <section
      class="summary-banner"
      data-testid="split-diff-summary-banner"
      role="status"
      aria-live="polite"
    >
      <div class="summary-banner-header">
        <strong class="summary-title">大体积 Diff 摘要保护已启用</strong>
        <span class="summary-metrics" data-testid="split-diff-summary-metrics">
          {diff.totalLines} 行 · {formatByteSize(diff.totalBytes)} · 最长单行 {diff.maxLineChars} 字符
          {#if diff.chunks.length > 0}
            · 已展开 {loadedChunkCount} / {diff.chunks.length} 分片
          {/if}
        </span>
      </div>

      {#if diff.truncatedReasons.length > 0}
        <ul class="truncated-reason-list" data-testid="split-diff-truncated-reasons">
          {#each diff.truncatedReasons as reason (reason)}
            <li class="truncated-reason-pill" data-truncated-reason={reason}>
              {formatTruncatedReasonLabel(reason)} ({reason})
            </li>
          {/each}
        </ul>
      {/if}

      {#if diff.contentText}
        <p class="summary-content-text" data-testid="split-diff-summary-text">
          {diff.contentText}
        </p>
      {:else if diff.chunks.length > 0}
        <p class="summary-hint">
          默认折叠以避免 IPC 与渲染阻塞，点击下方各 Hunk/分片按钮即可按需展开查看左右对齐内容。
        </p>
      {/if}
    </section>
  {/if}

  {#if effectiveIgnoreWhitespace}
    <div class="whitespace-banner" data-testid="split-diff-ignore-whitespace-banner" role="note">
      当前已开启「忽略空白变更 (Ignore Whitespace)」，仅用于阅读对比，局部 Patch 写入已禁用以防行号偏移。
    </div>
  {/if}

  {#if alignedRows.length === 0}
    <div class="empty-diff-state" data-testid="split-diff-empty">
      {#if diff.summaryOnly && diff.contentText}
        <span>此文件超出按片索引上限，仅提供上方统计摘要。</span>
      {:else}
        <strong class="empty-diff-headline">{emptyBasisGuidance.headline}</strong>
        <p class="empty-diff-detail">{emptyBasisGuidance.detail}</p>
        {#if emptyBasisGuidance.recommendedBasis !== null && emptyBasisGuidance.recommendedActionLabel !== null && onSwitchBasis}
          <button
            type="button"
            class="diff-inline-btn empty-diff-switch-btn"
            data-testid="diff-empty-switch-basis-btn"
            data-target-basis={emptyBasisGuidance.recommendedBasis}
            onclick={() => {
              if (emptyBasisGuidance.recommendedBasis !== null) {
                onSwitchBasis(emptyBasisGuidance.recommendedBasis);
              }
            }}
          >
            {emptyBasisGuidance.recommendedActionLabel}
          </button>
        {/if}
      {/if}
    </div>
  {:else}
    <!-- 左右双列基准标题栏 -->
    <div class="split-column-header" data-testid="split-diff-column-header" role="presentation">
      <div class="split-column-title split-column-title-left" data-testid="split-column-header-left">
        {columnLabels.left}
      </div>
      <div class="split-column-title split-column-title-right" data-testid="split-column-header-right">
        {columnLabels.right}
      </div>
    </div>

    <!-- 单一共享垂直虚拟滚动容器：左右两列位于同一虚拟行内，确保滚动严格同步且零漂移 -->
    <div
      {@attach (node) => {
        scrollContainerEl = node;
        syncMeasuredViewportHeight(node);
        return () => {
          stopDragAutoScroll();
          scrollContainerEl = null;
          measuredViewportHeight = null;
          physicalScrollTop = null;
          resetProgrammaticScrollGuard(programmaticScrollGuard);
        };
      }}
      class="split-diff-viewport"
      data-testid="split-diff-viewport"
      data-total-rows={alignedRows.length}
      data-rendered-rows={renderedItems.length}
      data-start-index={renderedStartIndex}
      data-end-index={renderedEndIndex}
      data-scroll-top={renderScrollTop}
      style={`height: ${safeViewportHeight}px;`}
      tabindex="-1"
      onscroll={handleViewportScroll}
      onwheel={handleViewportWheel}
      onkeydown={handleRootKeyDown}
      role="grid"
      aria-label="Split Diff 左右对齐虚拟滚动内容区"
    >
      <div class="split-virtual-canvas" style={`height: ${totalHeight}px;`}>
        {#each renderedItems as vItem (vItem.row.key)}
          <div
            class="split-virtual-row"
            data-virtual-index={vItem.index}
            style={`transform: translateY(${vItem.top}px); height: ${vItem.size}px;`}
          >
            {#if vItem.row.kind === 'hunk_header'}
              <div
                class="diff-hunk-header"
                data-testid="diff-hunk-header"
                data-hunk-id={vItem.row.hunkId}
                data-hunk-index={vItem.row.hunkIndex}
              >
                <span class="hunk-title" title={vItem.row.title}>{vItem.row.title}</span>
                <span class="hunk-meta">
                  {vItem.row.lineCount} 行 · {formatByteSize(vItem.row.byteSize)}
                  {#if vItem.row.totalChunks > 1}
                    · 分片 {vItem.row.loadedChunks}/{vItem.row.totalChunks}
                  {/if}
                </span>
                {#if (hunkActionsEnabled && onRequestHunkAction && diff.basis !== 'Commit') || (vItem.row.firstUnloadedSlice !== null && onExpandChunk)}
                  <div class="hunk-header-trailing">
                    {#if hunkActionsEnabled && onRequestHunkAction && diff.basis !== 'Commit'}
                      {#key `${effectiveHunkIdentityKey}|${vItem.row.hunkId}|${vItem.row.hunkIndex}`}
                        <HunkActions
                          basis={diff.basis}
                          hunkId={vItem.row.hunkId}
                          hunkIndex={vItem.row.hunkIndex}
                          hunkTitle={vItem.row.title}
                          identityKey={`${effectiveHunkIdentityKey}|${vItem.row.hunkId}|${vItem.row.hunkIndex}`}
                          ignoreWhitespace={effectiveIgnoreWhitespace}
                          busy={hunkActionBusy}
                          pendingAction={resolvePendingActionForHunk(vItem.row.hunkIndex)}
                          allowedActions={hunkAllowedActions}
                          untrackedDiscardHint={hunkUntrackedDiscardHint}
                          disabledReason={hunkDisabledReason}
                          onTriggerAction={createFrozenHunkTrigger(
                            vItem.row,
                            diff,
                            onRequestHunkAction,
                            effectiveHunkIdentityKey,
                          )}
                        />
                      {/key}
                    {/if}
                    {#if vItem.row.firstUnloadedSlice !== null && onExpandChunk}
                      <button
                        type="button"
                        class="diff-inline-btn"
                        data-testid={`diff-hunk-expand-btn-${vItem.row.hunkIndex}`}
                        disabled={vItem.row.isExpanding}
                        aria-busy={vItem.row.isExpanding ? 'true' : undefined}
                        onclick={() => {
                          if (vItem.row.kind === 'hunk_header' && vItem.row.firstUnloadedSlice !== null) {
                            triggerExpandChunk(vItem.row.firstUnloadedSlice);
                          }
                        }}
                      >
                        {vItem.row.isExpanding ? '展开中...' : '展开此块'}
                      </button>
                    {/if}
                  </div>
                {/if}
              </div>
            {:else if vItem.row.kind === 'chunk_expand'}
              <div
                class={['diff-chunk-expand', vItem.row.error !== null && 'diff-chunk-expand-error']}
                data-testid="diff-chunk-expand-row"
                data-hunk-id={vItem.row.hunkId}
                data-hunk-index={vItem.row.hunkIndex}
                data-chunk-index={vItem.row.chunkIndex}
              >
                <span class="chunk-expand-info">
                  分片 {vItem.row.chunkIndex + 1}/{vItem.row.totalChunks}（起始行偏移 {vItem.row.offsetLines} · {vItem.row.lineCount} 行 · {formatByteSize(vItem.row.byteSize)}）
                </span>
                {#if vItem.row.error !== null}
                  <span
                    class="chunk-error-text"
                    role="alert"
                    data-testid={`diff-chunk-error-${vItem.row.hunkIndex}-${vItem.row.chunkIndex}`}
                  >
                    [{vItem.row.error.code}] {vItem.row.error.message}
                  </span>
                {/if}
                <button
                  type="button"
                  class="diff-inline-btn"
                  data-testid={`diff-expand-chunk-btn-${vItem.row.hunkIndex}-${vItem.row.chunkIndex}`}
                  disabled={vItem.row.isExpanding || !onExpandChunk}
                  aria-busy={vItem.row.isExpanding ? 'true' : undefined}
                  onclick={() => {
                    if (vItem.row.kind === 'chunk_expand') {
                      triggerExpandChunk(vItem.row.slice);
                    }
                  }}
                >
                  {#if vItem.row.isExpanding}
                    正在加载分片...
                  {:else if vItem.row.error !== null}
                    重试展开分片
                  {:else}
                    展开分片
                  {/if}
                </button>
              </div>
            {:else}
              <div
                class="split-pair-row"
                role="row"
                data-testid="split-pair-row"
                data-pair-kind={vItem.row.pairKind}
                data-hunk-id={vItem.row.hunkId}
                data-aligned-index={vItem.index}
              >
                <!-- 左侧单元格（旧版本） -->
                {#if vItem.row.left.kind === 'placeholder'}
                  {@render renderPlaceholderCell('left')}
                {:else}
                  {@render renderCodeCell(
                    vItem.row.left,
                    vItem.index,
                    'left',
                    leftScrollLeft,
                    getHighlightedTokens(vItem.row.left.lineKey),
                    resolveRowSelectionRange(alignedRows, resolvedSelection, vItem.index, 'left'),
                  )}
                {/if}

                <!-- 右侧单元格（新版本） -->
                {#if vItem.row.right.kind === 'placeholder'}
                  {@render renderPlaceholderCell('right')}
                {:else}
                  {@render renderCodeCell(
                    vItem.row.right,
                    vItem.index,
                    'right',
                    rightScrollLeft,
                    getHighlightedTokens(vItem.row.right.lineKey),
                    resolveRowSelectionRange(alignedRows, resolvedSelection, vItem.index, 'right'),
                  )}
                {/if}
              </div>
            {/if}
          </div>
        {/each}
      </div>
    </div>

    <!-- 左右各自独立的同步横向滚动轨道（长行场景下可独立横向浏览左右列完整内容） -->
    <div
      class={['split-hscroll-bar', hasLongLine && 'split-hscroll-bar-active']}
      data-testid="split-diff-hscroll-bar"
      aria-label="左右分栏长行横向滚动条"
    >
      <div
        {@attach (node) => { leftHScrollEl = node; return () => { leftHScrollEl = null; }; }}
        class="split-hscroll-pane split-hscroll-pane-left"
        data-testid="split-diff-hscroll-left"
        onscroll={handleLeftHScroll}
      >
        <div class="split-hscroll-track" style={leftTrackWidthStyle}></div>
      </div>
      <div
        {@attach (node) => { rightHScrollEl = node; return () => { rightHScrollEl = null; }; }}
        class="split-hscroll-pane split-hscroll-pane-right"
        data-testid="split-diff-hscroll-right"
        onscroll={handleRightHScroll}
      >
        <div class="split-hscroll-track" style={rightTrackWidthStyle}></div>
      </div>
    </div>
  {/if}
</div>

<style>
  .split-diff-root {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    min-width: 0;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
  }

  .summary-banner {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .summary-banner-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .summary-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .summary-metrics {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .truncated-reason-list {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
    list-style: none;
    margin: 0;
    padding: 0;
  }

  .truncated-reason-pill {
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    border: var(--space-hairline) solid var(--border-strong);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
  }

  .summary-content-text,
  .summary-hint {
    margin: 0;
    font-size: var(--font-size-xs);
  }

  .whitespace-banner {
    padding: var(--space-1) var(--space-3);
    background: var(--bg-surface);
    color: var(--text-secondary);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .empty-diff-state {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-1-5);
    padding: var(--space-3);
    color: var(--text-muted);
    font-size: var(--font-size-sm);
  }

  .empty-diff-headline {
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .empty-diff-detail {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .empty-diff-switch-btn {
    margin-left: 0;
  }

  .split-column-header {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    font-weight: 600;
    flex-shrink: 0;
    user-select: none;
    -webkit-user-select: none;
  }

  .split-column-title {
    padding: var(--space-1) var(--space-2);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .split-column-title-left {
    border-right: var(--space-hairline) solid var(--border-subtle);
  }

  .split-diff-viewport {
    position: relative;
    overflow-y: auto;
    overflow-x: hidden;
    flex: 1;
    min-height: 0;
    min-width: 0;
    background: var(--bg-panel);
    overscroll-behavior: none;
    container-type: inline-size;
    container-name: split-diff-viewport;
  }

  .split-virtual-canvas {
    position: relative;
    width: 100%;
  }

  .split-virtual-row {
    position: absolute;
    top: 0;
    left: 0;
    width: 100%;
    box-sizing: border-box;
  }

  .diff-hunk-header {
    display: flex;
    align-items: center;
    gap: var(--split-hunk-header-gap, var(--space-2));
    height: 100%;
    min-width: 0;
    padding: 0 var(--split-hunk-header-pad-x, var(--space-2));
    background: var(--bg-surface);
    color: var(--text-secondary);
    border-top: var(--space-hairline) solid var(--border-subtle);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    user-select: none;
    -webkit-user-select: none;
    overflow: hidden;
  }

  .hunk-title {
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    font-weight: 600;
    color: var(--text-primary);
    white-space: nowrap;
  }

  .hunk-meta {
    display: var(--split-hunk-meta-display, inline);
    flex: 0 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    color: var(--text-muted);
    white-space: nowrap;
  }

  .hunk-header-trailing {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    margin-left: auto;
    flex-shrink: 0;
  }

  .diff-chunk-expand {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    height: 100%;
    padding: 0 var(--space-3);
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    user-select: none;
    -webkit-user-select: none;
    overflow: hidden;
  }

  .diff-chunk-expand-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .chunk-expand-info {
    font-family: var(--font-mono);
    white-space: nowrap;
  }

  .chunk-error-text {
    color: var(--status-error-text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .diff-inline-btn {
    margin-left: auto;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    flex-shrink: 0;
  }

  .diff-inline-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .diff-inline-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .diff-inline-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  .split-pair-row {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    height: 100%;
    width: 100%;
    font-family: var(--font-mono);
    font-size: var(--font-size-sm);
    box-sizing: border-box;
  }

  .split-cell {
    display: flex;
    align-items: center;
    height: 100%;
    min-width: 0;
    overflow: hidden;
    box-sizing: border-box;
  }

  .split-cell-left {
    border-right: var(--space-hairline) solid var(--border-subtle);
  }

  .split-cell-context {
    background: var(--bg-panel);
    color: var(--text-primary);
  }

  .split-cell-addition {
    background: var(--diff-add-bg);
    color: var(--diff-add-text);
  }

  .split-cell-deletion {
    background: var(--diff-del-bg);
    color: var(--diff-del-text);
  }

  .split-cell-nonewline {
    background: var(--bg-surface);
    color: var(--text-muted);
    font-style: italic;
  }

  /* 空占位单元格：仅视觉静音填充，禁用选中与一切指针事件 */
  .split-cell-placeholder {
    background: var(--bg-surface);
    color: transparent;
    user-select: none;
    -webkit-user-select: none;
    pointer-events: none;
  }

  .split-gutter-num {
    display: inline-block;
    width: 5ch;
    padding: 0 var(--space-1);
    text-align: right;
    color: var(--text-muted);
    border-right: var(--space-hairline) solid var(--border-subtle);
    font-variant-numeric: tabular-nums;
    flex-shrink: 0;
    user-select: none;
    -webkit-user-select: none;
  }

  .split-gutter-prefix {
    display: inline-block;
    width: 2ch;
    text-align: center;
    font-weight: 600;
    flex-shrink: 0;
    user-select: none;
    -webkit-user-select: none;
  }

  .split-gutter-placeholder {
    color: transparent;
  }

  .split-placeholder-fill {
    display: block;
    flex: 1;
    height: 100%;
    min-width: 0;
  }

  .split-code-viewport {
    flex: 1;
    min-width: 0;
    height: 100%;
    overflow: hidden;
    display: flex;
    align-items: center;
  }

  .split-line-code {
    display: inline-block;
    padding: 0 var(--space-2);
    font-family: var(--font-mono);
    tab-size: 8;
    white-space: pre;
    flex-shrink: 0;
    user-select: text;
    -webkit-user-select: text;
  }

  /* 单列选区锁定：选中一侧时禁止另一侧响应原生文本选择，防止跨列误选 */
  .split-diff-root[data-selection-side='left'] .split-cell-right .split-line-code,
  .split-diff-root[data-selection-side='right'] .split-cell-left .split-line-code {
    user-select: none;
    -webkit-user-select: none;
  }

  .split-selection-mark,
  .diff-token-selected {
    background: var(--bg-selected);
    color: inherit;
    padding: 0;
    border-radius: 0;
  }

  .diff-token {
    white-space: pre;
  }

  .split-hscroll-bar {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    font-family: var(--font-mono);
    font-size: var(--font-size-sm);
    flex-shrink: 0;
  }

  .split-hscroll-pane {
    overflow-x: auto;
    overflow-y: hidden;
    height: var(--space-3);
    min-width: 0;
  }

  .split-hscroll-pane-left {
    border-right: var(--space-hairline) solid var(--border-subtle);
  }

  .split-hscroll-track {
    height: var(--space-hairline);
  }
</style>
