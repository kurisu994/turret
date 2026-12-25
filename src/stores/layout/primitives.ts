// 布局快照的基础数值、作用域键与比例归一化辅助

import {
  DEFAULT_MAIN_LAYOUT,
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_SIDEBAR_WIDTH,
} from '$lib/ipc';
import type { VersionedLayoutSnapshot } from './types';
import type { WindowKind } from '$lib/ipc';

/** 判定值是否为正安全整数（用于校验单调 writeSequence） */
export function isPositiveSafeInteger(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    value >= 1
  );
}

/** 判定值是否为非空字符串（用于校验 writerId） */
export function isNonEmptyString(value: unknown): value is string {
  return typeof value === 'string' && value.trim().length > 0;
}

let globalLayoutWriterCounter = 0;

/** 生成全局唯一的布局写入方实例标识 */
export function generateLayoutWriterId(): string {
  globalLayoutWriterCounter += 1;
  const entropy =
    typeof globalThis !== 'undefined' &&
    typeof globalThis.crypto !== 'undefined' &&
    typeof globalThis.crypto.randomUUID === 'function'
      ? globalThis.crypto.randomUUID().replace(/-/g, '').slice(0, 10)
      : `${Date.now().toString(36)}-${Math.floor(Math.random() * 0xfffff).toString(36)}`;
  return `layout-writer-${globalLayoutWriterCounter}-${entropy}`;
}

/** 克隆布局快照（保留可选并发与基线元数据），防止外部意外就地修改内部缓存 */
export function cloneLayout(layout: VersionedLayoutSnapshot): VersionedLayoutSnapshot {
  const copy: VersionedLayoutSnapshot = {
    version: layout.version,
    repoId: layout.repoId,
    windowKind: layout.windowKind,
    displayId: layout.displayId,
    x: layout.x,
    y: layout.y,
    width: layout.width,
    height: layout.height,
    sidebarWidth: layout.sidebarWidth,
    rightPanelWidth: layout.rightPanelWidth,
    sidebarRatio: layout.sidebarRatio,
    middleRatio: layout.middleRatio,
    rightRatio: layout.rightRatio,
    workingCopyComposerRatio: layout.workingCopyComposerRatio,
  };
  if (isPositiveSafeInteger(layout.writeSequence)) {
    copy.writeSequence = layout.writeSequence;
  }
  if (isNonEmptyString(layout.writerId)) {
    copy.writerId = layout.writerId.trim();
  }
  if (isPositiveSafeInteger(layout.writeEpoch)) {
    copy.writeEpoch = layout.writeEpoch;
  }
  if (isNonEmptyString(layout.expectedBaseWriterId)) {
    copy.expectedBaseWriterId = layout.expectedBaseWriterId.trim();
  }
  if (isPositiveSafeInteger(layout.expectedBaseEpoch)) {
    copy.expectedBaseEpoch = layout.expectedBaseEpoch;
  }
  if (isPositiveSafeInteger(layout.expectedBaseSequence)) {
    copy.expectedBaseSequence = layout.expectedBaseSequence;
  }
  if (isPositiveFiniteNumber(layout.sourceScaleFactor)) {
    copy.sourceScaleFactor = layout.sourceScaleFactor;
  }
  return copy;
}

/** 克隆并剥离仅用于单次保存 CAS 校验的 expectedBase* 字段（用于缓存、内存持久化与状态展示） */
export function stripExpectedBaseFields(
  layout: VersionedLayoutSnapshot,
): VersionedLayoutSnapshot {
  const copy = cloneLayout(layout);
  delete copy.expectedBaseWriterId;
  delete copy.expectedBaseEpoch;
  delete copy.expectedBaseSequence;
  return copy;
}

/** 构造消除 -0 的整数逻辑像素值 */
export function roundLogicalPx(value: number): number {
  const rounded = Math.round(value);
  return rounded === 0 ? 0 : rounded;
}

/** 将数值钳位至闭合区间 [min, max] */
export function clampNumber(value: number, min: number, max: number): number {
  if (value < min) {
    return min;
  }
  if (value > max) {
    return max;
  }
  return value;
}

/** 判定值是否为有限数字 */
export function isFiniteNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

/** 判定值是否为有限正数 */
export function isPositiveFiniteNumber(value: unknown): value is number {
  return isFiniteNumber(value) && value > 0;
}

/** 判定窗口类型是否合法 */
export function isValidWindowKind(value: unknown): value is WindowKind {
  return value === 'main' || value === 'bookmarks';
}

/** 规范化仓库标识：仅保留非空字符串，其余归为 null */
export function normalizeRepoId(repoId: string | null | undefined): string | null {
  if (typeof repoId !== 'string') {
    return null;
  }
  return repoId.trim().length > 0 ? repoId : null;
}

/** 生成按 (windowKind, repoId) 严格隔离的缓存键，避免与特殊字符串碰撞 */
export function makeLayoutScopeKey(repoId: string | null, windowKind: WindowKind): string {
  return repoId === null ? `${windowKind}:__global__` : `${windowKind}:repo:${repoId}`;
}

/** 将正三元组归一化，确保三栏比例和严格为 1.0 且三项均大于 0 */
/** 将正三元组归一化，确保三栏比例和严格为 1.0 且三项均大于 0 */
export function normalizeRatioTriplet(
  sidebar: number,
  middle: number,
  right: number,
): { sidebarRatio: number; middleRatio: number; rightRatio: number } {
  if (
    isPositiveFiniteNumber(sidebar) &&
    isPositiveFiniteNumber(middle) &&
    isPositiveFiniteNumber(right)
  ) {
    const sum = sidebar + middle + right;
    if (isPositiveFiniteNumber(sum)) {
      const sidebarRatio = sidebar / sum;
      const rightRatio = right / sum;
      const middleRatio = 1 - sidebarRatio - rightRatio;
      if (
        isPositiveFiniteNumber(sidebarRatio) &&
        isPositiveFiniteNumber(middleRatio) &&
        isPositiveFiniteNumber(rightRatio) &&
        Math.abs(sidebarRatio + middleRatio + rightRatio - 1.0) <= 1e-12
      ) {
        return { sidebarRatio, middleRatio, rightRatio };
      }
    }
  }

  return {
    sidebarRatio: DEFAULT_MAIN_LAYOUT.sidebarRatio,
    middleRatio: DEFAULT_MAIN_LAYOUT.middleRatio,
    rightRatio: DEFAULT_MAIN_LAYOUT.rightRatio,
  };
}

/** 根据像素宽度约束构造绝对安全的三栏宽度分配（总和严格等于 available） */
/** 根据像素宽度约束构造绝对安全的三栏宽度分配（总和严格等于 available） */
export function clampColumnWidthsForAvailable(
  rawSidebarWidth: number,
  rawRightWidth: number,
  available: number,
): { sidebarWidth: number; middleWidth: number; rightWidth: number } {
  const minTotal = MIN_SIDEBAR_WIDTH + MIN_MIDDLE_WIDTH + MIN_RIGHT_PANEL_WIDTH;
  const effectiveAvailable = Math.max(roundLogicalPx(available), minTotal);

  let sidebarWidth = Math.max(MIN_SIDEBAR_WIDTH, roundLogicalPx(rawSidebarWidth));
  let rightWidth = Math.max(MIN_RIGHT_PANEL_WIDTH, roundLogicalPx(rawRightWidth));

  const maxCombinedSideAndRight = effectiveAvailable - MIN_MIDDLE_WIDTH;
  if (sidebarWidth + rightWidth > maxCombinedSideAndRight) {
    const excess = sidebarWidth + rightWidth - maxCombinedSideAndRight;
    const sideSlack = sidebarWidth - MIN_SIDEBAR_WIDTH;
    const rightSlack = rightWidth - MIN_RIGHT_PANEL_WIDTH;
    const totalSlack = sideSlack + rightSlack;
    if (totalSlack > 0) {
      const sideCut = Math.min(sideSlack, Math.floor((excess * sideSlack) / totalSlack));
      const rightCut = Math.min(rightSlack, excess - sideCut);
      sidebarWidth -= sideCut;
      rightWidth -= rightCut;
      let leftover = sidebarWidth + rightWidth - maxCombinedSideAndRight;
      if (leftover > 0 && sidebarWidth > MIN_SIDEBAR_WIDTH) {
        const extraCut = Math.min(leftover, sidebarWidth - MIN_SIDEBAR_WIDTH);
        sidebarWidth -= extraCut;
        leftover -= extraCut;
      }
      if (leftover > 0 && rightWidth > MIN_RIGHT_PANEL_WIDTH) {
        const extraCut = Math.min(leftover, rightWidth - MIN_RIGHT_PANEL_WIDTH);
        rightWidth -= extraCut;
      }
    } else {
      sidebarWidth = MIN_SIDEBAR_WIDTH;
      rightWidth = MIN_RIGHT_PANEL_WIDTH;
    }
  }

  const middleWidth = effectiveAvailable - sidebarWidth - rightWidth;
  return { sidebarWidth, middleWidth, rightWidth };
}
