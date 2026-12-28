// 提交图 SVG 几何参数、路径构造与窄窗最大列宽响应式同步模块
// 保证垂直方向 0..rowHeight 严格 1:1 像素对齐，仅在水平方向压缩泳道间距，防止 900px 窄窗下多泳道右侧被裁切。
import type {
  CommitGraphIncomingSegment,
  CommitGraphOutgoingSegment,
  CommitGraphPassThroughLane,
} from './commit-graph-layout';

/** 常规泳道水平间距（逻辑像素） */
export const COMMIT_GRAPH_LANE_SPACING = 14;

/** 常规压缩下期望维持的最小泳道水平间距（逻辑像素）；极端多泳道超过当前窗口列宽容量时，为防止右侧裁切允许低于此值继续水平压缩 */
export const COMMIT_GRAPH_MIN_LANE_SPACING = 8;

/** 提交图左右基础安全边距（逻辑像素） */
export const COMMIT_GRAPH_PADDING_X = 6;

/** 单节点水平方向的最大外延半径（HEAD 光环 r=6.2 + strokeWidth/2=0.8 = 7.0 逻辑像素），用于防裁切边界约束 */
export const COMMIT_GRAPH_MAX_NODE_OUTER_RADIUS = 7;

/** 常规窗口（> 960px）保持舒适间距的最大泳道数阈值 */
export const COMMIT_GRAPH_COMFORT_LANES = 8;

/** 常规窗口提交图列最大钳制宽度（逻辑像素，与 src/app.css 的 :root --commit-graph-col-max-width 对齐） */
export const COMMIT_GRAPH_MAX_COLUMN_WIDTH = 124;

/** 900px 窄窗提交图列最大钳制宽度（逻辑像素，与 src/app.css 的 @media (max-width: 960px) 对齐） */
export const COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH = 96;

/** 窄窗响应式断点宽度（逻辑像素，与 src/app.css 的 @media (max-width: 960px) 保持一致） */
export const COMMIT_GRAPH_COMPACT_BREAKPOINT_PX = 960;

/** 窄窗媒体查询表达式（与 src/app.css 同步） */
export const COMMIT_GRAPH_COMPACT_MEDIA_QUERY = `(max-width: ${COMMIT_GRAPH_COMPACT_BREAKPOINT_PX}px)`;

/** 单行 SVG 提交图的统一几何参数 */
export interface CommitGraphGeometry {
  width: number;
  height: number;
  midY: number;
  paddingX: number;
  laneSpacing: number;
  maxLanes: number;
  /** 生效的提交图列最大宽度上限（常规 124 / 窄窗 96 / 显式覆盖） */
  maxColumnWidth: number;
  /** 是否因极端多泳道而压缩到低于 COMMIT_GRAPH_MIN_LANE_SPACING 以防右侧裁切 */
  isDenseCompressed: boolean;
}

/** 向下截断保留两位小数，防止水平间距因四舍五入微幅超出可用画布宽度 */
function floorToTwoDecimals(value: number): number {
  if (!Number.isFinite(value) || value <= 0) {
    return 0;
  }
  return Math.floor(value * 100) / 100;
}

/** 规范化提交图列最大宽度上限：确保为正有限值且至少足以完整容纳单节点外延 */
function normalizeMaxColumnWidth(maxColumnWidth: number | undefined): number {
  if (
    typeof maxColumnWidth !== 'number' ||
    !Number.isFinite(maxColumnWidth) ||
    maxColumnWidth <= 0
  ) {
    return COMMIT_GRAPH_MAX_COLUMN_WIDTH;
  }
  const minSafeColumnWidth = COMMIT_GRAPH_MAX_NODE_OUTER_RADIUS * 2;
  return Math.max(minSafeColumnWidth, Math.floor(maxColumnWidth));
}

/** 解析 CSS 计算样式中的像素宽度（如 "96px" / "124px"），无效时返回 null */
export function parseCssPixelWidth(rawValue: string | null | undefined): number | null {
  if (typeof rawValue !== 'string') {
    return null;
  }
  const trimmed = rawValue.trim();
  if (trimmed.length === 0) {
    return null;
  }
  const match = /^(\d+(?:\.\d+)?)(?:px)?$/i.exec(trimmed);
  if (!match) {
    return null;
  }
  const parsed = Number.parseFloat(match[1]);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : null;
}

/**
 * 依据显式属性覆盖、窄窗匹配态与 CSS 变量计算当前生效的提交图列最大宽度：
 * - 显式传入正数 `explicitMaxColumnWidth` 时最高优先；
 * - 处于 <= 960px 窄窗时收敛至 <= 96px，确保与 CSS `--commit-graph-col-max-width` 严密同步；
 * - 常规窗口优先采用有效 CSS 计算值，缺失时回退 124px。
 */
export function resolveCommitGraphMaxColumnWidth(options?: {
  explicitMaxColumnWidth?: number;
  isCompactViewport?: boolean;
  cssMaxColumnWidth?: number | null;
}): number {
  if (
    typeof options?.explicitMaxColumnWidth === 'number' &&
    Number.isFinite(options.explicitMaxColumnWidth) &&
    options.explicitMaxColumnWidth > 0
  ) {
    return normalizeMaxColumnWidth(options.explicitMaxColumnWidth);
  }

  const cssWidth =
    typeof options?.cssMaxColumnWidth === 'number' &&
    Number.isFinite(options.cssMaxColumnWidth) &&
    options.cssMaxColumnWidth > 0
      ? normalizeMaxColumnWidth(options.cssMaxColumnWidth)
      : null;

  if (options?.isCompactViewport === true) {
    return cssWidth !== null
      ? Math.min(cssWidth, COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH)
      : COMMIT_GRAPH_COMPACT_MAX_COLUMN_WIDTH;
  }

  return cssWidth ?? COMMIT_GRAPH_MAX_COLUMN_WIDTH;
}

/** 常规与窄窗下提交行左侧除提交图与标题区之外的水平固定开销（pad-left + pad-right + gap，与 src/app.css 同源） */
const COMMIT_ROW_REGULAR_HORIZONTAL_OVERHEAD_PX = 6 + 12 + 8;
const COMMIT_ROW_COMPACT_HORIZONTAL_OVERHEAD_PX = 4 + 8 + 6;
/** 窄中栏下必须为提交标题、Merge/Root 标签及 `+N` 引用溢出口预留的最小宽度（P2-05） */
const COMMIT_SUBJECT_MIN_RESERVE_FOR_GRAPH_PX = 96;
const COMMIT_KIND_TAG_AND_GAPS_RESERVE_FOR_GRAPH_PX = 4 + 44 + 4;
const COMMIT_REF_MIN_GROUP_RESERVE_FOR_GRAPH_PX = 28;

/**
 * 结合当前视口允许的最大提交图列宽与实际中栏可用行宽，计算整列统一的提交图最大列宽（P2-05）：
 * - 行宽充裕或未知时维持当前视口上限（常规 124px / 窄窗 96px）；
 * - 中栏被拖窄（例如 280px 最小中栏）时，为提交标题（>= 96px）、Merge/Root 标签（44px + 双 4px 间距）、
 *   引用徽章溢出口（>= 28px）及行内边距/间距留出硬性保底空间，按整列统一收紧图列最大宽度，
 *   保持双/四泳道零回退，同时确保八泳道及更多泳道下标题真实保住 >= 96px 且全列左对齐不抖动。
 */
export function resolveEffectiveCommitGraphMaxColumnWidth(options: {
  baseMaxColumnWidth: number;
  availableRowWidthPx?: number | null;
  isCompactViewport?: boolean;
}): number {
  const baseMax = normalizeMaxColumnWidth(options.baseMaxColumnWidth);
  const rowWidth = options.availableRowWidthPx;
  if (
    typeof rowWidth !== 'number' ||
    !Number.isFinite(rowWidth) ||
    rowWidth <= 0
  ) {
    return baseMax;
  }
  const rowOverhead =
    options.isCompactViewport === true
      ? COMMIT_ROW_COMPACT_HORIZONTAL_OVERHEAD_PX
      : COMMIT_ROW_REGULAR_HORIZONTAL_OVERHEAD_PX;
  const minReservedOutsideGraph =
    rowOverhead +
    COMMIT_SUBJECT_MIN_RESERVE_FOR_GRAPH_PX +
    COMMIT_KIND_TAG_AND_GAPS_RESERVE_FOR_GRAPH_PX +
    COMMIT_REF_MIN_GROUP_RESERVE_FOR_GRAPH_PX;
  const maxGraphForRow = Math.floor(rowWidth - minReservedOutsideGraph);
  return normalizeMaxColumnWidth(Math.min(baseMax, maxGraphForRow));
}

/** 安全读取文档根节点生效的 `--commit-graph-col-max-width` 像素值（SSR / 无样式引擎时返回 null） */
export function readDocumentCommitGraphMaxColumnWidth(): number | null {
  if (
    typeof window === 'undefined' ||
    typeof document === 'undefined' ||
    typeof window.getComputedStyle !== 'function' ||
    !document.documentElement
  ) {
    return null;
  }
  try {
    const raw = window
      .getComputedStyle(document.documentElement)
      .getPropertyValue('--commit-graph-col-max-width');
    return parseCssPixelWidth(raw);
  } catch {
    return null;
  }
}

/** 同步探测当前环境的提交图列最大宽度（支持 Node/SSR 与无 matchMedia 环境安全回退） */
export function detectCommitGraphMaxColumnWidth(): number {
  if (typeof window === 'undefined') {
    return COMMIT_GRAPH_MAX_COLUMN_WIDTH;
  }
  let isCompactViewport = false;
  if (typeof window.matchMedia === 'function') {
    try {
      isCompactViewport = Boolean(
        window.matchMedia(COMMIT_GRAPH_COMPACT_MEDIA_QUERY)?.matches,
      );
    } catch {
      isCompactViewport = false;
    }
  }
  return resolveCommitGraphMaxColumnWidth({
    isCompactViewport,
    cssMaxColumnWidth: readDocumentCommitGraphMaxColumnWidth(),
  });
}

/** 订阅窗口窄窗断点变化，实时同步提交图最大列宽并在卸载时可靠清理监听器 */
export function subscribeCommitGraphMaxColumnWidth(
  onChange: (maxColumnWidth: number) => void,
): () => void {
  if (typeof window === 'undefined') {
    onChange(COMMIT_GRAPH_MAX_COLUMN_WIDTH);
    return () => {};
  }

  const emitForMatch = (isCompactViewport: boolean): void => {
    onChange(
      resolveCommitGraphMaxColumnWidth({
        isCompactViewport,
        cssMaxColumnWidth: readDocumentCommitGraphMaxColumnWidth(),
      }),
    );
  };

  if (typeof window.matchMedia !== 'function') {
    emitForMatch(false);
    return () => {};
  }

  let mediaQuery: MediaQueryList | null = null;
  try {
    mediaQuery = window.matchMedia(COMMIT_GRAPH_COMPACT_MEDIA_QUERY);
  } catch {
    emitForMatch(false);
    return () => {};
  }

  if (!mediaQuery) {
    emitForMatch(false);
    return () => {};
  }

  emitForMatch(Boolean(mediaQuery.matches));

  const handleChange = (event: MediaQueryListEvent): void => {
    emitForMatch(Boolean(event.matches));
  };

  if (typeof mediaQuery.addEventListener === 'function') {
    mediaQuery.addEventListener('change', handleChange);
    return () => {
      mediaQuery?.removeEventListener?.('change', handleChange);
    };
  }

  if (typeof mediaQuery.addListener === 'function') {
    mediaQuery.addListener(handleChange);
    return () => {
      mediaQuery?.removeListener?.(handleChange);
    };
  }

  return () => {};
}

/**
 * 计算整列提交图统一的 SVG 几何参数：
 * - 依赖整张已加载拓扑图的 maxLanes 与当前视口生效的 maxColumnWidth（常规 124px / 900px 窄窗 96px），
 *   虚拟滚动时列宽完全稳定、标题左对齐不抖动；
 * - 垂直方向始终保持 0..rowHeight 1:1 像素对齐，绝不缩放高度；
 * - 泳道总宽未超出 maxColumnWidth 时保持 14px 舒适间距；超出后仅在水平方向压缩 laneSpacing，
 *   优先维持 >= COMMIT_GRAPH_MIN_LANE_SPACING（8px）可读间距，极端多泳道时继续压缩并保障首尾泳道节点
 *   （含 HEAD 光环半径与描边安全边距）完整落入 [0, width] 不被裁切。
 */
export function computeCommitGraphGeometry(
  maxLanes: number,
  rowHeight: number,
  maxColumnWidth: number = COMMIT_GRAPH_MAX_COLUMN_WIDTH,
): CommitGraphGeometry {
  const safeLanes = Math.max(1, Number.isFinite(maxLanes) ? Math.floor(maxLanes) : 1);
  const safeHeight = Math.max(1, Number.isFinite(rowHeight) ? rowHeight : 44);
  const effectiveMaxWidth = normalizeMaxColumnWidth(maxColumnWidth);

  let paddingX = Math.min(COMMIT_GRAPH_PADDING_X, effectiveMaxWidth / 2);
  const comfortWidth = paddingX * 2 + safeLanes * COMMIT_GRAPH_LANE_SPACING;

  if (comfortWidth <= effectiveMaxWidth) {
    return {
      width: comfortWidth,
      height: safeHeight,
      midY: safeHeight / 2,
      paddingX,
      laneSpacing: COMMIT_GRAPH_LANE_SPACING,
      maxLanes: safeLanes,
      maxColumnWidth: effectiveMaxWidth,
      isDenseCompressed: false,
    };
  }

  const width = effectiveMaxWidth;
  let available = Math.max(0, width - paddingX * 2);
  let laneSpacing = floorToTwoDecimals(available / safeLanes);

  // 极端多泳道下若基础左右留白 + 半格间距不足以容纳最大节点外沿（7px），提升左右安全边距防裁切
  const requiredEdgePadding = Math.min(COMMIT_GRAPH_MAX_NODE_OUTER_RADIUS, width / 2);
  if (paddingX + laneSpacing / 2 < requiredEdgePadding) {
    paddingX = requiredEdgePadding;
    available = Math.max(0, width - paddingX * 2);
    laneSpacing = floorToTwoDecimals(available / safeLanes);
  }

  // 当可用宽度不足以维持期望最小间距 COMMIT_GRAPH_MIN_LANE_SPACING（8px）时，
  // 允许间距低于该阈值以确保全部泳道完整落入 [0, width]，并显式标记密集压缩状态
  const isDenseCompressed = laneSpacing < COMMIT_GRAPH_MIN_LANE_SPACING;

  return {
    width,
    height: safeHeight,
    midY: safeHeight / 2,
    paddingX,
    laneSpacing,
    maxLanes: safeLanes,
    maxColumnWidth: effectiveMaxWidth,
    isDenseCompressed,
  };
}

/** 计算指定泳道在 SVG 坐标系中的中心 X 坐标 */
export function getCommitGraphLaneX(
  lane: number,
  geometry: CommitGraphGeometry,
): number {
  const safeLane = Math.max(0, lane);
  return Number(
    (geometry.paddingX + safeLane * geometry.laneSpacing + geometry.laneSpacing / 2).toFixed(3),
  );
}

/** 生成穿行泳道的垂直贯通路径（从 y=0 精准衔接到 y=rowHeight） */
export function buildPassThroughLanePath(
  passLane: CommitGraphPassThroughLane,
  geometry: CommitGraphGeometry,
): string {
  const x = getCommitGraphLaneX(passLane.lane, geometry);
  return `M ${x} 0 L ${x} ${geometry.height}`;
}

/** 生成入边 SVG 路径（行顶 y=0 到节点中心 y=midY，切线垂直连续） */
export function buildIncomingSegmentPath(
  segment: CommitGraphIncomingSegment,
  geometry: CommitGraphGeometry,
): string {
  const x1 = getCommitGraphLaneX(segment.fromLane, geometry);
  const x2 = getCommitGraphLaneX(segment.toLane, geometry);
  const midY = geometry.midY;
  if (segment.fromLane === segment.toLane) {
    return `M ${x1} 0 L ${x2} ${midY}`;
  }
  const c1Y = Number((midY * 0.55).toFixed(2));
  const c2Y = Number((midY * 0.45).toFixed(2));
  return `M ${x1} 0 C ${x1} ${c1Y}, ${x2} ${c2Y}, ${x2} ${midY}`;
}

/** 生成出边 SVG 路径（节点中心 y=midY 到行底 y=rowHeight 或跨页断点终点） */
export function buildOutgoingSegmentPath(
  segment: CommitGraphOutgoingSegment,
  geometry: CommitGraphGeometry,
): string {
  const x1 = getCommitGraphLaneX(segment.fromLane, geometry);
  const x2 = getCommitGraphLaneX(segment.toLane, geometry);
  const midY = geometry.midY;
  const endY = segment.isUnresolved
    ? Math.max(midY + 6, geometry.height - 4)
    : geometry.height;

  if (segment.fromLane === segment.toLane) {
    return `M ${x1} ${midY} L ${x2} ${endY}`;
  }
  const spanY = endY - midY;
  const c1Y = Number((midY + spanY * 0.45).toFixed(2));
  const c2Y = Number((midY + spanY * 0.55).toFixed(2));
  return `M ${x1} ${midY} C ${x1} ${c1Y}, ${x2} ${c2Y}, ${x2} ${endY}`;
}

/** 计算跨页未加载父节点断点圆圈中心坐标 */
export function getUnresolvedSegmentCapPoint(
  segment: CommitGraphOutgoingSegment,
  geometry: CommitGraphGeometry,
): { cx: number; cy: number } {
  return {
    cx: getCommitGraphLaneX(segment.toLane, geometry),
    cy: Math.max(geometry.midY + 6, geometry.height - 4),
  };
}
