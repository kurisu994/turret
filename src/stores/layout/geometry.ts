// 多屏钳位、DPI 换算与三栏分隔线拖动/ARIA 几何计算

import {
  DEFAULT_MAIN_LAYOUT,
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_SIDEBAR_WIDTH,
  MIN_WINDOW_WIDTH,
  resolveLayoutColumnWidths,
  type LayoutSnapshot,
} from '$lib/ipc';
import {
  clampNumber,
  isFiniteNumber,
  isPositiveFiniteNumber,
  normalizeRatioTriplet,
  roundLogicalPx,
} from './primitives';
import { sanitizeLayoutSnapshot } from './sanitize';
import { MIN_VISIBLE_TITLEBAR_HEIGHT, MIN_VISIBLE_TITLEBAR_WIDTH, MIN_WINDOW_HEIGHT } from './types';
import type {
  ClampWindowOptions,
  DisplayRect,
  ThreeColumnDragResult,
  VersionedLayoutSnapshot,
  VerticalSplitterAriaBounds,
  VerticalSplitterKind,
} from './types';

/** 缩放因子比对容差 */
const SCALE_FACTOR_EPSILON = 1e-4;

/** 规范化并筛选有效的可见显示器描述 */
function normalizeValidDisplays(displays: readonly DisplayRect[]): DisplayRect[] {
  const valid: DisplayRect[] = [];
  for (const item of displays) {
    if (
      item !== null &&
      typeof item === 'object' &&
      typeof item.displayId === 'string' &&
      item.displayId.trim().length > 0 &&
      isFiniteNumber(item.x) &&
      isFiniteNumber(item.y) &&
      isPositiveFiniteNumber(item.width) &&
      isPositiveFiniteNumber(item.height)
    ) {
      valid.push({
        displayId: item.displayId,
        x: roundLogicalPx(item.x),
        y: roundLogicalPx(item.y),
        width: Math.max(1, roundLogicalPx(item.width)),
        height: Math.max(1, roundLogicalPx(item.height)),
        scaleFactor: isPositiveFiniteNumber(item.scaleFactor) ? item.scaleFactor : 1,
        isPrimary: item.isPrimary === true,
      });
    }
  }
  return valid;
}

/** 计算窗口标题栏在指定显示器上的可见交集与可操作性 */
function evaluateTitlebarVisibility(
  wx: number,
  wy: number,
  ww: number,
  wh: number,
  display: DisplayRect,
): { operable: boolean; visibleArea: number } {
  const titlebarHeight = Math.min(wh, MIN_VISIBLE_TITLEBAR_HEIGHT);
  const overlapX = Math.max(
    0,
    Math.min(wx + ww, display.x + display.width) - Math.max(wx, display.x),
  );
  const overlapY = Math.max(
    0,
    Math.min(wy + titlebarHeight, display.y + display.height) - Math.max(wy, display.y),
  );
  const minRequiredWidth = Math.min(ww, MIN_VISIBLE_TITLEBAR_WIDTH);
  const minRequiredHeight = Math.min(wh, MIN_VISIBLE_TITLEBAR_HEIGHT);
  const topVisible = wy >= display.y && wy + titlebarHeight <= display.y + display.height;
  const operable =
    topVisible && overlapX >= minRequiredWidth && overlapY >= minRequiredHeight;
  return {
    operable,
    visibleArea: overlapX * overlapY,
  };
}

/** 计算窗口整体与显示器的交集面积 */
function computeRectOverlapArea(
  wx: number,
  wy: number,
  ww: number,
  wh: number,
  display: DisplayRect,
): number {
  const overlapX = Math.max(
    0,
    Math.min(wx + ww, display.x + display.width) - Math.max(wx, display.x),
  );
  const overlapY = Math.max(
    0,
    Math.min(wy + wh, display.y + display.height) - Math.max(wy, display.y),
  );
  return overlapX * overlapY;
}

/**
 * 将窗口几何位置与尺寸安全钳位到可见显示器工作区：
 * - 同屏同缩放时逻辑像素取整误差 <= 1px；
 * - 原 displayId 消失或完全离屏/标题栏不可操作时自动回收到主可见屏（或首个可见屏）且保证标题栏/控件可操作；
 * - 不同 scaleFactor 下安全换算并守住最小/最大窗口边界；
 * - 空 displays 列表时安全降级不崩溃。
 */
export function clampWindowToVisibleDisplays(
  snapshot: VersionedLayoutSnapshot,
  displays: readonly DisplayRect[],
  options?: ClampWindowOptions,
): VersionedLayoutSnapshot {
  const sanitized = sanitizeLayoutSnapshot(snapshot).snapshot;
  const validDisplays = normalizeValidDisplays(displays);
  if (validDisplays.length === 0) {
    return sanitized;
  }

  const primaryDisplay =
    validDisplays.find((d) => d.isPrimary === true) ?? validDisplays[0];

  let targetDisplay: DisplayRect;
  let shouldCenterOnTarget = false;
  let matchedSameDisplayById = false;

  if (sanitized.displayId !== null) {
    const matched = validDisplays.find((d) => d.displayId === sanitized.displayId);
    if (matched !== undefined) {
      targetDisplay = matched;
      matchedSameDisplayById = true;
    } else {
      // 原 displayId 已拔出消失，自动回收到主可见屏（或首个可见屏）
      targetDisplay = primaryDisplay;
      shouldCenterOnTarget = true;
    }
  } else {
    // 未记录 displayId 时优先挑选标题栏可操作且可见交集最大的屏幕，否则回收至主屏
    let bestDisplay: DisplayRect | null = null;
    let bestArea = -1;
    for (const candidate of validDisplays) {
      const visibility = evaluateTitlebarVisibility(
        sanitized.x,
        sanitized.y,
        sanitized.width,
        sanitized.height,
        candidate,
      );
      if (visibility.operable && visibility.visibleArea > bestArea) {
        bestArea = visibility.visibleArea;
        bestDisplay = candidate;
      }
    }
    if (bestDisplay !== null) {
      targetDisplay = bestDisplay;
    } else {
      targetDisplay = primaryDisplay;
      const overlapOnPrimary = computeRectOverlapArea(
        sanitized.x,
        sanitized.y,
        sanitized.width,
        sanitized.height,
        primaryDisplay,
      );
      shouldCenterOnTarget = overlapOnPrimary <= 0;
    }
  }

  // 计算跨 DPI 缩放换算因子（10I P1-08：仅当快照显式记录来源 DPI 或调用方提供快照源 DPI 时才换算，
  // 未记录来源 DPI 时恒保持 1.0 逻辑尺寸不变，绝不以当前窗口 DPI 冒充快照源 DPI）
  const rawSourceScale = isPositiveFiniteNumber(options?.sourceScaleFactor)
    ? options.sourceScaleFactor
    : isPositiveFiniteNumber(sanitized.sourceScaleFactor)
      ? sanitized.sourceScaleFactor
      : undefined;
  const targetScale = targetDisplay.scaleFactor;
  const hasScaleChange =
    isPositiveFiniteNumber(rawSourceScale) &&
    Math.abs(rawSourceScale - targetScale) > SCALE_FACTOR_EPSILON;
  const scaleRatio = hasScaleChange ? rawSourceScale / targetScale : 1;

  // 换算目标逻辑宽高并钳位在 [最小窗口尺寸, 目标屏逻辑尺寸] 之间
  const maxDisplayWidth = targetDisplay.width;
  const maxDisplayHeight = targetDisplay.height;
  const effectiveMinWidth = Math.min(MIN_WINDOW_WIDTH, maxDisplayWidth);
  const effectiveMinHeight = Math.min(MIN_WINDOW_HEIGHT, maxDisplayHeight);

  const scaledWidth = hasScaleChange
    ? roundLogicalPx(sanitized.width * scaleRatio)
    : sanitized.width;
  const scaledHeight = hasScaleChange
    ? roundLogicalPx(sanitized.height * scaleRatio)
    : sanitized.height;

  const clampedWidth = clampNumber(scaledWidth, effectiveMinWidth, maxDisplayWidth);
  const clampedHeight = clampNumber(scaledHeight, effectiveMinHeight, maxDisplayHeight);

  // 换算目标逻辑坐标
  let candidateX = sanitized.x;
  let candidateY = sanitized.y;
  if (!shouldCenterOnTarget && hasScaleChange) {
    candidateX =
      targetDisplay.x + roundLogicalPx((sanitized.x - targetDisplay.x) * scaleRatio);
    candidateY =
      targetDisplay.y + roundLogicalPx((sanitized.y - targetDisplay.y) * scaleRatio);
  }

  // 若命中原屏但当前已完全离屏或标题栏不可操作，按离屏程度决定居中回收或边沿钳位
  const titlebarCheck = evaluateTitlebarVisibility(
    candidateX,
    candidateY,
    clampedWidth,
    clampedHeight,
    targetDisplay,
  );
  const overlapArea = computeRectOverlapArea(
    candidateX,
    candidateY,
    clampedWidth,
    clampedHeight,
    targetDisplay,
  );

  if (matchedSameDisplayById && overlapArea <= 0) {
    // 窗口已完全离开所在屏幕区域，回收到主可见屏居中展示
    targetDisplay = primaryDisplay;
    shouldCenterOnTarget = true;
  } else if (!titlebarCheck.operable && overlapArea <= 0) {
    targetDisplay = primaryDisplay;
    shouldCenterOnTarget = true;
  }

  // 若前面回退改变了目标屏，重新按最终目标屏尺寸收口宽高
  const finalMaxW = targetDisplay.width;
  const finalMaxH = targetDisplay.height;
  const finalWidth = clampNumber(
    clampedWidth,
    Math.min(MIN_WINDOW_WIDTH, finalMaxW),
    finalMaxW,
  );
  const finalHeight = clampNumber(
    clampedHeight,
    Math.min(MIN_WINDOW_HEIGHT, finalMaxH),
    finalMaxH,
  );

  const minAllowedX = targetDisplay.x;
  const maxAllowedX = targetDisplay.x + Math.max(0, finalMaxW - finalWidth);
  const minAllowedY = targetDisplay.y;
  const maxAllowedY = targetDisplay.y + Math.max(0, finalMaxH - finalHeight);

  let finalX: number;
  let finalY: number;

  if (shouldCenterOnTarget) {
    finalX = clampNumber(
      targetDisplay.x + roundLogicalPx((finalMaxW - finalWidth) / 2),
      minAllowedX,
      maxAllowedX,
    );
    finalY = clampNumber(
      targetDisplay.y + roundLogicalPx((finalMaxH - finalHeight) / 2),
      minAllowedY,
      maxAllowedY,
    );
  } else {
    finalX = clampNumber(roundLogicalPx(candidateX), minAllowedX, maxAllowedX);
    finalY = clampNumber(roundLogicalPx(candidateY), minAllowedY, maxAllowedY);
  }

  // 同步更新列宽与最终宽度的自洽关系（在拔屏/缩屏回收到 900px 等窄屏时同步钳位比例三元组，避免像素宽与比例脱节）
  const nextSnapshot: VersionedLayoutSnapshot = {
    ...sanitized,
    displayId: targetDisplay.displayId,
    x: roundLogicalPx(finalX),
    y: roundLogicalPx(finalY),
    width: roundLogicalPx(finalWidth),
    height: roundLogicalPx(finalHeight),
  };

  const resolvedColumns = resolveLayoutColumnWidths(nextSnapshot, nextSnapshot.width);
  const resolvedAvailable =
    resolvedColumns.sidebarWidth +
    resolvedColumns.middleWidth +
    resolvedColumns.rightWidth;
  const violatesMinAtClampedWidth =
    resolvedAvailable * nextSnapshot.sidebarRatio < MIN_SIDEBAR_WIDTH - 0.5 ||
    resolvedAvailable * nextSnapshot.middleRatio < MIN_MIDDLE_WIDTH - 0.5 ||
    resolvedAvailable * nextSnapshot.rightRatio < MIN_RIGHT_PANEL_WIDTH - 0.5;
  if (violatesMinAtClampedWidth) {
    const syncedRatios = normalizeRatioTriplet(
      resolvedColumns.sidebarWidth,
      resolvedColumns.middleWidth,
      resolvedColumns.rightWidth,
    );
    nextSnapshot.sidebarRatio = syncedRatios.sidebarRatio;
    nextSnapshot.middleRatio = syncedRatios.middleRatio;
    nextSnapshot.rightRatio = syncedRatios.rightRatio;
  }
  nextSnapshot.sidebarWidth = resolvedColumns.sidebarWidth;
  nextSnapshot.rightPanelWidth = resolvedColumns.rightWidth;

  return nextSnapshot;
}

/**
 * 按三栏分隔线拖动增量计算新的三栏比例与像素宽度：
 * - 拖动 left-center 时保持右栏不动，仅在左栏与中栏之间重分配；
 * - 拖动 center-right 时保持左栏不动，仅在中栏与右栏之间重分配；
 * - 严格守住 160 / 280 / 260 最小列宽，保证三栏 + 分隔线宽度总和对齐视口且比例和为 1.0。
 */
export function computeThreeColumnRatiosFromDrag(
  current: LayoutSnapshot,
  splitter: VerticalSplitterKind,
  deltaPx: number,
  viewportWidth: number,
): ThreeColumnDragResult {
  const safeViewport = isPositiveFiniteNumber(viewportWidth)
    ? roundLogicalPx(viewportWidth)
    : isPositiveFiniteNumber(current.width)
      ? Math.max(MIN_WINDOW_WIDTH, roundLogicalPx(current.width))
      : DEFAULT_MAIN_LAYOUT.width;
  const safeCurrent = sanitizeLayoutSnapshot(current, DEFAULT_MAIN_LAYOUT, {
    referenceViewportWidth: safeViewport,
  }).snapshot;
  const safeDelta = isFiniteNumber(deltaPx) ? deltaPx : 0;

  const baseWidths = resolveLayoutColumnWidths(safeCurrent, safeViewport);
  const available =
    baseWidths.sidebarWidth + baseWidths.middleWidth + baseWidths.rightWidth;

  let sidebarWidth = baseWidths.sidebarWidth;
  let middleWidth = baseWidths.middleWidth;
  let rightWidth = baseWidths.rightWidth;

  if (splitter === 'left-center') {
    const pairTotal = available - rightWidth;
    const maxSidebar = Math.max(MIN_SIDEBAR_WIDTH, pairTotal - MIN_MIDDLE_WIDTH);
    sidebarWidth = clampNumber(
      roundLogicalPx(baseWidths.sidebarWidth + safeDelta),
      MIN_SIDEBAR_WIDTH,
      maxSidebar,
    );
    middleWidth = pairTotal - sidebarWidth;
  } else {
    const pairTotal = available - sidebarWidth;
    const maxRight = Math.max(MIN_RIGHT_PANEL_WIDTH, pairTotal - MIN_MIDDLE_WIDTH);
    // 分隔线向右拖 (deltaPx > 0) 时中栏变宽、右栏变窄；向左拖 (deltaPx < 0) 时右栏变宽
    rightWidth = clampNumber(
      roundLogicalPx(baseWidths.rightWidth - safeDelta),
      MIN_RIGHT_PANEL_WIDTH,
      maxRight,
    );
    middleWidth = pairTotal - rightWidth;
  }

  const ratios = normalizeRatioTriplet(sidebarWidth, middleWidth, rightWidth);

  return {
    sidebarRatio: ratios.sidebarRatio,
    middleRatio: ratios.middleRatio,
    rightRatio: ratios.rightRatio,
    sidebarWidth,
    middleWidth,
    rightWidth,
  };
}

/**
 * 依据当前实时视口宽度与三栏最小列宽约束（160 / 280 / 260），计算垂直分隔线精确 ARIA 范围（P2-01）：
 * 保证任意视口（含宽屏 1920px+ 与 900px 窄屏）下恒满足 aria-valuemin <= aria-valuenow <= aria-valuemax。
 */
export function computeVerticalSplitterAriaBounds(
  current: LayoutSnapshot,
  splitter: VerticalSplitterKind,
  viewportWidth: number,
): VerticalSplitterAriaBounds {
  const safeViewport = isPositiveFiniteNumber(viewportWidth)
    ? roundLogicalPx(viewportWidth)
    : current.width;
  const safeCurrent = sanitizeLayoutSnapshot(current, DEFAULT_MAIN_LAYOUT, {
    referenceViewportWidth: safeViewport,
  }).snapshot;
  const widths = resolveLayoutColumnWidths(safeCurrent, safeViewport);
  const available = widths.sidebarWidth + widths.middleWidth + widths.rightWidth;
  if (available <= 0) {
    return { valueNow: 20, valueMin: 10, valueMax: 70 };
  }

  if (splitter === 'left-center') {
    const maxSidebar = Math.max(
      MIN_SIDEBAR_WIDTH,
      available - widths.rightWidth - MIN_MIDDLE_WIDTH,
    );
    const valueMin = Math.round((MIN_SIDEBAR_WIDTH / available) * 100);
    const valueMax = Math.max(valueMin, Math.round((maxSidebar / available) * 100));
    const valueNow = clampNumber(
      Math.round((widths.sidebarWidth / available) * 100),
      valueMin,
      valueMax,
    );
    return { valueNow, valueMin, valueMax };
  }

  const maxRight = Math.max(
    MIN_RIGHT_PANEL_WIDTH,
    available - widths.sidebarWidth - MIN_MIDDLE_WIDTH,
  );
  const valueMin = Math.round((MIN_RIGHT_PANEL_WIDTH / available) * 100);
  const valueMax = Math.max(valueMin, Math.round((maxRight / available) * 100));
  const valueNow = clampNumber(
    Math.round((widths.rightWidth / available) * 100),
    valueMin,
    valueMax,
  );
  return { valueNow, valueMin, valueMax };
}
