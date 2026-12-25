// 布局 Store 三栏比例、分栏、窗口边界与多屏视图变更

import { DEFAULT_MAIN_LAYOUT, MIN_WINDOW_WIDTH } from '$lib/ipc';
import {
  clampWindowToVisibleDisplays,
  computeThreeColumnRatiosFromDrag,
} from './geometry';
import {
  cloneLayout,
  isPositiveFiniteNumber,
  roundLogicalPx,
} from './primitives';
import { sanitizeLayoutSnapshot } from './sanitize';
import type { LayoutStoreState } from './state-model';
import { applyLocalMutation } from './store-persistence';
import {
  DEFAULT_WORKING_COPY_COMPOSER_RATIO,
  type ClampWindowOptions,
  type DisplayRect,
  type VersionedLayoutSnapshot,
  type VerticalSplitterKind,
  type WindowBoundsUpdate,
} from './types';

/** 设置三栏宽度比例（按实时视口宽度校验、归一化、最小列宽钳位并同步像素宽） */
export function setColumnRatios(
state: LayoutStoreState,
  sidebarRatio: number,
  middleRatio: number,
  rightRatio: number,
  commitOptions?: { commit?: boolean },
): VersionedLayoutSnapshot {
  const effectiveWidth =
    state.hasExplicitViewportWidth && state.viewportWidth >= MIN_WINDOW_WIDTH
      ? state.viewportWidth
      : state.layout.width;
  const sanitized = sanitizeLayoutSnapshot(
    {
      ...state.layout,
      width: effectiveWidth,
      sidebarRatio,
      middleRatio,
      rightRatio,
    },
    state.layout,
    { referenceViewportWidth: effectiveWidth },
  ).snapshot;
  return applyLocalMutation(state, sanitized, commitOptions?.commit === true);
}

/** 拖动左-中或中-右垂直分隔线平滑更新三栏比例（同步实时有效宽度避免保存失真，拖动中不频繁落盘） */
export function dragVerticalSplitter(
state: LayoutStoreState,
  splitter: VerticalSplitterKind,
  deltaPx: number,
  viewportWidthOverride?: number,
): VersionedLayoutSnapshot {
  const effectiveWidth = isPositiveFiniteNumber(viewportWidthOverride)
    ? roundLogicalPx(viewportWidthOverride)
    : state.viewportWidth;
  if (isPositiveFiniteNumber(viewportWidthOverride)) {
    state.viewportWidth = effectiveWidth;
    state.hasExplicitViewportWidth = true;
  }
  const dragged = computeThreeColumnRatiosFromDrag(
    state.layout,
    splitter,
    deltaPx,
    effectiveWidth,
  );
  const nextLayout: VersionedLayoutSnapshot = {
    ...state.layout,
    width: Math.max(MIN_WINDOW_WIDTH, effectiveWidth),
    sidebarRatio: dragged.sidebarRatio,
    middleRatio: dragged.middleRatio,
    rightRatio: dragged.rightRatio,
    sidebarWidth: dragged.sidebarWidth,
    rightPanelWidth: dragged.rightWidth,
  };
  return applyLocalMutation(state, nextLayout, false);
}

/** 重置三栏比例至默认冻结值 */
export function resetColumnRatios(state: LayoutStoreState, commitOptions?: { commit?: boolean }): VersionedLayoutSnapshot {
  return setColumnRatios(state,
    DEFAULT_MAIN_LAYOUT.sidebarRatio,
    DEFAULT_MAIN_LAYOUT.middleRatio,
    DEFAULT_MAIN_LAYOUT.rightRatio,
    commitOptions,
  );
}

/** 设置 Working Copy 提交面板高度占比（越界钳位至 [0.15, 0.75]，非法值回退 0.28） */
export function setWorkingCopyComposerRatio(
state: LayoutStoreState,
  ratio: number,
  commitOptions?: { commit?: boolean },
): VersionedLayoutSnapshot {
  const effectiveWidth =
    state.hasExplicitViewportWidth && state.viewportWidth >= MIN_WINDOW_WIDTH
      ? state.viewportWidth
      : state.layout.width;
  const sanitized = sanitizeLayoutSnapshot(
    {
      ...state.layout,
      workingCopyComposerRatio: ratio,
    },
    state.layout,
    { referenceViewportWidth: effectiveWidth },
  ).snapshot;
  return applyLocalMutation(state, sanitized, commitOptions?.commit === true);
}

/** 重置 Working Copy 提交面板高度占比至默认 0.28 */
export function resetWorkingCopyComposerRatio(
state: LayoutStoreState,
  commitOptions?: { commit?: boolean },
): VersionedLayoutSnapshot {
  return setWorkingCopyComposerRatio(state,
    DEFAULT_WORKING_COPY_COMPOSER_RATIO,
    commitOptions,
  );
}

/** 更新窗口逻辑坐标、尺寸与显示器归属（可选立即按可见屏钳位与落盘） */
export function setWindowBounds(
state: LayoutStoreState,
  bounds: WindowBoundsUpdate,
  boundsOptions?: {
    displays?: readonly DisplayRect[];
    sourceScaleFactor?: number;
    commit?: boolean;
  },
): VersionedLayoutSnapshot {
  const nextWidthCandidate = isPositiveFiniteNumber(bounds.width)
    ? Math.max(MIN_WINDOW_WIDTH, roundLogicalPx(bounds.width))
    : state.layout.width;
  const sanitized = sanitizeLayoutSnapshot(
    {
      ...state.layout,
      ...bounds,
    },
    state.layout,
    { referenceViewportWidth: nextWidthCandidate },
  ).snapshot;

  const finalSnapshot =
    boundsOptions?.displays && boundsOptions.displays.length > 0
      ? clampWindowToVisibleDisplays(sanitized, boundsOptions.displays, {
          sourceScaleFactor: boundsOptions.sourceScaleFactor,
        })
      : sanitized;

  state.viewportWidth = finalSnapshot.width;
  return applyLocalMutation(state, finalSnapshot, boundsOptions?.commit === true);
}

/** 根据最新可见显示器集合执行拔屏回收与 DPI 缩放钳位 */
export function applyDisplays(
state: LayoutStoreState,
  displays: readonly DisplayRect[],
  displayOptions?: ClampWindowOptions & { commit?: boolean },
): VersionedLayoutSnapshot {
  const clamped = clampWindowToVisibleDisplays(state.layout, displays, {
    sourceScaleFactor: displayOptions?.sourceScaleFactor,
  });
  const changed =
    clamped.displayId !== state.layout.displayId ||
    clamped.x !== state.layout.x ||
    clamped.y !== state.layout.y ||
    clamped.width !== state.layout.width ||
    clamped.height !== state.layout.height ||
    clamped.sidebarWidth !== state.layout.sidebarWidth ||
    clamped.rightPanelWidth !== state.layout.rightPanelWidth ||
    Math.abs(clamped.sidebarRatio - state.layout.sidebarRatio) > 1e-6 ||
    Math.abs(clamped.middleRatio - state.layout.middleRatio) > 1e-6 ||
    Math.abs(clamped.rightRatio - state.layout.rightRatio) > 1e-6;

  if (!changed && displayOptions?.commit !== true) {
    return cloneLayout(state.layout);
  }

  state.viewportWidth = clamped.width;
  return applyLocalMutation(state, clamped, displayOptions?.commit === true);
}
