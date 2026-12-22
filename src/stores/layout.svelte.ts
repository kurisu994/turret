// 基于 Svelte 5 Runes 的窗口、三栏与 Working Copy 上下分割布局状态管理（按仓库与窗口隔离、坏值净化、多屏缩放/拔屏恢复、末次写入胜出与过期回调拦截）

import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_SIDEBAR_WIDTH,
  MIN_WINDOW_WIDTH,
  SPLITTER_TOTAL_WIDTH,
  getIpcTransportAdapter,
  invokeCommand,
  isTauriRuntime,
  normalizeCommandError,
  resolveLayoutColumnWidths,
  type CommandError,
  type LayoutColumnWidths,
  type LayoutSnapshot,
  type WindowKind,
} from '$lib/ipc';

/** Working Copy 提交面板最小高度占比 */
export const WORKING_COPY_COMPOSER_MIN_RATIO = 0.15;

/** Working Copy 提交面板最大高度占比 */
export const WORKING_COPY_COMPOSER_MAX_RATIO = 0.75;

/** Working Copy 提交面板默认高度占比 */
export const DEFAULT_WORKING_COPY_COMPOSER_RATIO = 0.28;

/** 主窗口最小逻辑高度（像素） */
export const MIN_WINDOW_HEIGHT = 560;

/** 窗口标题栏必须保持可见可操作的最小逻辑宽度（像素） */
export const MIN_VISIBLE_TITLEBAR_WIDTH = 200;

/** 窗口标题栏必须保持可见可操作的最小逻辑高度（像素） */
export const MIN_VISIBLE_TITLEBAR_HEIGHT = 48;

/** 三栏比例之和校验容差（与 ipc.ts / Rust LayoutSnapshot 同源） */
const RATIO_SUM_TOLERANCE = 1e-6;

/** 缩放因子比对容差 */
const SCALE_FACTOR_EPSILON = 1e-4;

/** 可见显示器工作区逻辑矩形描述 */
export interface DisplayRect {
  displayId: string;
  x: number;
  y: number;
  width: number;
  height: number;
  scaleFactor: number;
  isPrimary?: boolean;
}

/** 布局快照持久化适配器（默认走 Tauri IPC，非 Tauri 预览降级内存存储） */
export interface LayoutPersistenceAdapter {
  load(repoId: string | null, windowKind: WindowKind): Promise<LayoutSnapshot>;
  save(layout: LayoutSnapshot): Promise<void>;
}

/** 布局快照校验与净化结果 */
export interface SanitizeLayoutResult {
  snapshot: LayoutSnapshot;
  hadInvalidValues: boolean;
  reasons: string[];
}

/** 布局快照校验与净化可选项 */
export interface SanitizeLayoutOptions {
  /** 当前实时视口宽度（用于按实时可用宽度而非旧快照宽度校验三栏最小列宽） */
  referenceViewportWidth?: number;
}

/** 布局快照归属字段校验结果（P1-02） */
export interface LayoutOwnershipValidationResult {
  valid: boolean;
  reason: string | null;
}

/** 垂直分隔线 ARIA 约束范围（P2-01） */
export interface VerticalSplitterAriaBounds {
  valueNow: number;
  valueMin: number;
  valueMax: number;
}

/** 多屏钳位与跨缩放换算可选项 */
export interface ClampWindowOptions {
  sourceScaleFactor?: number;
}

/** 创建布局状态 Store 的配置选项 */
export interface LayoutStoreOptions {
  adapter?: LayoutPersistenceAdapter;
  windowKind?: WindowKind;
  initialViewportWidth?: number;
  debounceMs?: number;
}

/** 三栏垂直分隔线标识 */
export type VerticalSplitterKind = 'left-center' | 'center-right';

/** 三栏分隔线拖动换算结果 */
export interface ThreeColumnDragResult {
  sidebarRatio: number;
  middleRatio: number;
  rightRatio: number;
  sidebarWidth: number;
  middleWidth: number;
  rightWidth: number;
}

/** 窗口几何边界局部更新载荷 */
export type WindowBoundsUpdate = Partial<
  Pick<LayoutSnapshot, 'displayId' | 'x' | 'y' | 'width' | 'height'>
>;

/** 判定值是否为正安全整数（用于校验单调 writeSequence） */
function isPositiveSafeInteger(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    value >= 1
  );
}

/** 克隆布局快照，防止外部意外就地修改内部缓存 */
function cloneLayout(layout: LayoutSnapshot): LayoutSnapshot {
  const copy: LayoutSnapshot = {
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
  return copy;
}

/**
 * 校验加载得到的布局快照归属字段（repoId / windowKind）是否与请求键严格一致（P1-02）：
 * 不匹配时返回 valid=false，调用方必须拒绝采用并回退默认布局，绝不静默改写归属。
 */
export function validateLayoutOwnership(
  candidate: Partial<LayoutSnapshot> | null | undefined,
  expectedRepoId: string | null,
  expectedWindowKind: WindowKind,
): LayoutOwnershipValidationResult {
  const normalizedExpectedRepo = normalizeRepoId(expectedRepoId);
  if (candidate === null || candidate === undefined || typeof candidate !== 'object') {
    return {
      valid: false,
      reason: '布局快照缺失或非对象，无法验证归属字段',
    };
  }

  if (!isValidWindowKind(candidate.windowKind) || candidate.windowKind !== expectedWindowKind) {
    return {
      valid: false,
      reason: `布局快照 windowKind (${String(candidate.windowKind)}) 与请求键 (${expectedWindowKind}) 不匹配`,
    };
  }

  if (candidate.repoId === undefined) {
    return {
      valid: false,
      reason: '布局快照缺少 repoId 归属字段',
    };
  }

  if (candidate.repoId !== null && typeof candidate.repoId !== 'string') {
    return {
      valid: false,
      reason: `布局快照 repoId 类型非法 (${typeof candidate.repoId})`,
    };
  }

  const normalizedCandidateRepo = normalizeRepoId(candidate.repoId);
  if (normalizedCandidateRepo !== normalizedExpectedRepo) {
    return {
      valid: false,
      reason: `布局快照 repoId (${String(normalizedCandidateRepo)}) 与请求键 (${String(normalizedExpectedRepo)}) 不匹配`,
    };
  }

  return { valid: true, reason: null };
}

/** 构造消除 -0 的整数逻辑像素值 */
function roundLogicalPx(value: number): number {
  const rounded = Math.round(value);
  return rounded === 0 ? 0 : rounded;
}

/** 将数值钳位至闭合区间 [min, max] */
function clampNumber(value: number, min: number, max: number): number {
  if (value < min) {
    return min;
  }
  if (value > max) {
    return max;
  }
  return value;
}

/** 判定值是否为有限数字 */
function isFiniteNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

/** 判定值是否为有限正数 */
function isPositiveFiniteNumber(value: unknown): value is number {
  return isFiniteNumber(value) && value > 0;
}

/** 判定窗口类型是否合法 */
function isValidWindowKind(value: unknown): value is WindowKind {
  return value === 'main' || value === 'bookmarks';
}

/** 规范化仓库标识：仅保留非空字符串，其余归为 null */
function normalizeRepoId(repoId: string | null | undefined): string | null {
  if (typeof repoId !== 'string') {
    return null;
  }
  return repoId.trim().length > 0 ? repoId : null;
}

/** 生成按 (windowKind, repoId) 严格隔离的缓存键，避免与特殊字符串碰撞 */
function makeLayoutScopeKey(repoId: string | null, windowKind: WindowKind): string {
  return repoId === null ? `${windowKind}:__global__` : `${windowKind}:repo:${repoId}`;
}

/** 将正三元组归一化，确保三栏比例和严格为 1.0 且三项均大于 0 */
function normalizeRatioTriplet(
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
function clampColumnWidthsForAvailable(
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

/** 从可选 fallback 构建绝对干净的基线布局快照（绝不传播 fallback 中的坏值） */
function buildCleanFallbackBase(
  fallback?: Partial<LayoutSnapshot>,
): LayoutSnapshot {
  const base = cloneLayout(DEFAULT_MAIN_LAYOUT);
  if (!fallback || typeof fallback !== 'object') {
    return base;
  }

  if (
    isFiniteNumber(fallback.version) &&
    Number.isInteger(fallback.version) &&
    fallback.version >= 1
  ) {
    base.version = fallback.version;
  }
  if (fallback.repoId === null || typeof fallback.repoId === 'string') {
    base.repoId = normalizeRepoId(fallback.repoId);
  }
  if (isValidWindowKind(fallback.windowKind)) {
    base.windowKind = fallback.windowKind;
  }
  if (fallback.displayId === null) {
    base.displayId = null;
  } else if (
    typeof fallback.displayId === 'string' &&
    fallback.displayId.trim().length > 0
  ) {
    base.displayId = fallback.displayId;
  }
  if (isFiniteNumber(fallback.x)) {
    base.x = roundLogicalPx(fallback.x);
  }
  if (isFiniteNumber(fallback.y)) {
    base.y = roundLogicalPx(fallback.y);
  }
  if (isPositiveFiniteNumber(fallback.width)) {
    base.width = Math.max(MIN_WINDOW_WIDTH, roundLogicalPx(fallback.width));
  }
  if (isPositiveFiniteNumber(fallback.height)) {
    base.height = Math.max(MIN_WINDOW_HEIGHT, roundLogicalPx(fallback.height));
  }
  if (isPositiveFiniteNumber(fallback.workingCopyComposerRatio)) {
    base.workingCopyComposerRatio = clampNumber(
      fallback.workingCopyComposerRatio,
      WORKING_COPY_COMPOSER_MIN_RATIO,
      WORKING_COPY_COMPOSER_MAX_RATIO,
    );
  }

  if (
    isPositiveFiniteNumber(fallback.sidebarRatio) &&
    isPositiveFiniteNumber(fallback.middleRatio) &&
    isPositiveFiniteNumber(fallback.rightRatio)
  ) {
    const normalized = normalizeRatioTriplet(
      fallback.sidebarRatio,
      fallback.middleRatio,
      fallback.rightRatio,
    );
    base.sidebarRatio = normalized.sidebarRatio;
    base.middleRatio = normalized.middleRatio;
    base.rightRatio = normalized.rightRatio;
  }

  const resolved = resolveLayoutColumnWidths(base, base.width);
  const available = base.width - SPLITTER_TOTAL_WIDTH;
  if (
    available * base.sidebarRatio < MIN_SIDEBAR_WIDTH - 0.5 ||
    available * base.middleRatio < MIN_MIDDLE_WIDTH - 0.5 ||
    available * base.rightRatio < MIN_RIGHT_PANEL_WIDTH - 0.5
  ) {
    const clampedRatios = normalizeRatioTriplet(
      resolved.sidebarWidth,
      resolved.middleWidth,
      resolved.rightWidth,
    );
    base.sidebarRatio = clampedRatios.sidebarRatio;
    base.middleRatio = clampedRatios.middleRatio;
    base.rightRatio = clampedRatios.rightRatio;
  }
  base.sidebarWidth = resolved.sidebarWidth;
  base.rightPanelWidth = resolved.rightWidth;

  return base;
}

/**
 * 校验并净化布局快照：
 * - 拦截 NaN / Infinity / 负尺寸 / 非法比例和 / 低于最小列宽与窗口尺寸 / 上下分割越界；
 * - 支持按实时 referenceViewportWidth 校验三栏最小列宽，避免旧快照宽度导致比例回写失真（P0-02）；
 * - 同步更新 sidebarWidth / rightPanelWidth 并确保三栏比例之和严格为 1.0。
 */
export function sanitizeLayoutSnapshot(
  input: Partial<LayoutSnapshot> | null | undefined,
  fallback?: Partial<LayoutSnapshot>,
  options?: SanitizeLayoutOptions,
): SanitizeLayoutResult {
  const safeBase = buildCleanFallbackBase(fallback);
  const reasons: string[] = [];

  if (input === null || input === undefined || typeof input !== 'object') {
    reasons.push('布局快照缺失或格式非法，已回退安全默认值');
    return {
      snapshot: safeBase,
      hadInvalidValues: true,
      reasons,
    };
  }

  // 1. version
  let version = safeBase.version;
  if (input.version !== undefined) {
    if (
      isFiniteNumber(input.version) &&
      Number.isInteger(input.version) &&
      input.version >= 1
    ) {
      version = input.version;
    } else {
      reasons.push(`布局版本号无效 (${String(input.version)})，已回退为 ${safeBase.version}`);
    }
  }

  // 2. repoId
  let repoId = safeBase.repoId;
  if (input.repoId !== undefined) {
    if (input.repoId === null) {
      repoId = null;
    } else if (typeof input.repoId === 'string' && input.repoId.trim().length > 0) {
      repoId = input.repoId;
    } else {
      repoId = null;
      reasons.push('仓库标识格式非法，已重置为 null');
    }
  }

  // 3. windowKind
  let windowKind: WindowKind = safeBase.windowKind;
  if (input.windowKind !== undefined) {
    if (isValidWindowKind(input.windowKind)) {
      windowKind = input.windowKind;
    } else {
      reasons.push(`窗口类型无效 (${String(input.windowKind)})，已回退为 ${safeBase.windowKind}`);
    }
  }

  // 4. displayId
  let displayId = safeBase.displayId;
  if (input.displayId !== undefined) {
    if (input.displayId === null) {
      displayId = null;
    } else if (typeof input.displayId === 'string' && input.displayId.trim().length > 0) {
      displayId = input.displayId;
    } else {
      displayId = null;
      reasons.push('显示器标识格式非法，已重置为 null');
    }
  }

  // 5. 坐标 x / y（合法多屏坐标允许为负值，仅拦截非有限数字）
  let x = safeBase.x;
  if (input.x !== undefined) {
    if (isFiniteNumber(input.x)) {
      x = roundLogicalPx(input.x);
    } else {
      reasons.push(`窗口坐标 x 非法 (${String(input.x)})，已回退为 ${safeBase.x}`);
    }
  }

  let y = safeBase.y;
  if (input.y !== undefined) {
    if (isFiniteNumber(input.y)) {
      y = roundLogicalPx(input.y);
    } else {
      reasons.push(`窗口坐标 y 非法 (${String(input.y)})，已回退为 ${safeBase.y}`);
    }
  }

  // 6. 窗口尺寸 width / height（最小 900 × 560）
  let width = safeBase.width;
  if (input.width !== undefined) {
    if (!isPositiveFiniteNumber(input.width)) {
      reasons.push(`窗口宽度非法 (${String(input.width)})，已回退为 ${safeBase.width}`);
    } else {
      const rounded = roundLogicalPx(input.width);
      if (rounded < MIN_WINDOW_WIDTH) {
        width = MIN_WINDOW_WIDTH;
        reasons.push(`窗口宽度 ${rounded}px 小于最小宽度 ${MIN_WINDOW_WIDTH}px，已钳位`);
      } else {
        width = rounded;
      }
    }
  }

  let height = safeBase.height;
  if (input.height !== undefined) {
    if (!isPositiveFiniteNumber(input.height)) {
      reasons.push(`窗口高度非法 (${String(input.height)})，已回退为 ${safeBase.height}`);
    } else {
      const rounded = roundLogicalPx(input.height);
      if (rounded < MIN_WINDOW_HEIGHT) {
        height = MIN_WINDOW_HEIGHT;
        reasons.push(`窗口高度 ${rounded}px 小于最小高度 ${MIN_WINDOW_HEIGHT}px，已钳位`);
      } else {
        height = rounded;
      }
    }
  }

  // 7. Working Copy 提交面板上下分割比例 [0.15, 0.75]
  let workingCopyComposerRatio = safeBase.workingCopyComposerRatio;
  if (input.workingCopyComposerRatio !== undefined) {
    if (!isPositiveFiniteNumber(input.workingCopyComposerRatio)) {
      workingCopyComposerRatio = DEFAULT_WORKING_COPY_COMPOSER_RATIO;
      reasons.push(
        `Working Copy 提交面板比例非法 (${String(input.workingCopyComposerRatio)})，已回退为 ${DEFAULT_WORKING_COPY_COMPOSER_RATIO}`,
      );
    } else if (
      input.workingCopyComposerRatio < WORKING_COPY_COMPOSER_MIN_RATIO ||
      input.workingCopyComposerRatio > WORKING_COPY_COMPOSER_MAX_RATIO
    ) {
      workingCopyComposerRatio = clampNumber(
        input.workingCopyComposerRatio,
        WORKING_COPY_COMPOSER_MIN_RATIO,
        WORKING_COPY_COMPOSER_MAX_RATIO,
      );
      reasons.push(
        `Working Copy 提交面板比例 ${input.workingCopyComposerRatio} 越界，已钳位至 [${WORKING_COPY_COMPOSER_MIN_RATIO}, ${WORKING_COPY_COMPOSER_MAX_RATIO}]`,
      );
    } else {
      workingCopyComposerRatio = input.workingCopyComposerRatio;
    }
  }

  // 8. 三栏比例与像素宽度校验、钳位及双向同步
  const hasExplicitRatios =
    input.sidebarRatio !== undefined ||
    input.middleRatio !== undefined ||
    input.rightRatio !== undefined;
  const hasExplicitPixelWidths =
    input.sidebarWidth !== undefined || input.rightPanelWidth !== undefined;

  // 先审计显式传入的像素宽度是否本身低于最小列宽
  let explicitSidebarPxValid = false;
  let explicitRightPxValid = false;
  let candidateSidebarPx = safeBase.sidebarWidth;
  let candidateRightPx = safeBase.rightPanelWidth;

  if (input.sidebarWidth !== undefined) {
    if (!isPositiveFiniteNumber(input.sidebarWidth)) {
      reasons.push(`左栏宽度非法 (${String(input.sidebarWidth)})，已忽略并重算`);
    } else {
      const rounded = roundLogicalPx(input.sidebarWidth);
      if (rounded < MIN_SIDEBAR_WIDTH) {
        reasons.push(`左栏宽度 ${rounded}px 小于最小宽度 ${MIN_SIDEBAR_WIDTH}px，已钳位`);
        candidateSidebarPx = MIN_SIDEBAR_WIDTH;
      } else {
        candidateSidebarPx = rounded;
      }
      explicitSidebarPxValid = true;
    }
  }

  if (input.rightPanelWidth !== undefined) {
    if (!isPositiveFiniteNumber(input.rightPanelWidth)) {
      reasons.push(`右栏宽度非法 (${String(input.rightPanelWidth)})，已忽略并重算`);
    } else {
      const rounded = roundLogicalPx(input.rightPanelWidth);
      if (rounded < MIN_RIGHT_PANEL_WIDTH) {
        reasons.push(`右栏宽度 ${rounded}px 小于最小宽度 ${MIN_RIGHT_PANEL_WIDTH}px，已钳位`);
        candidateRightPx = MIN_RIGHT_PANEL_WIDTH;
      } else {
        candidateRightPx = rounded;
      }
      explicitRightPxValid = true;
    }
  }

  const referenceWidth =
    isPositiveFiniteNumber(options?.referenceViewportWidth) &&
    roundLogicalPx(options.referenceViewportWidth) >= MIN_WINDOW_WIDTH
      ? Math.max(width, roundLogicalPx(options.referenceViewportWidth))
      : width;
  const available = referenceWidth - SPLITTER_TOTAL_WIDTH;
  let sidebarRatio = safeBase.sidebarRatio;
  let middleRatio = safeBase.middleRatio;
  let rightRatio = safeBase.rightRatio;

  if (hasExplicitRatios) {
    const rawSide =
      input.sidebarRatio !== undefined ? input.sidebarRatio : safeBase.sidebarRatio;
    const rawMid =
      input.middleRatio !== undefined ? input.middleRatio : safeBase.middleRatio;
    const rawRight =
      input.rightRatio !== undefined ? input.rightRatio : safeBase.rightRatio;

    const allPositiveFinite =
      isPositiveFiniteNumber(rawSide) &&
      isPositiveFiniteNumber(rawMid) &&
      isPositiveFiniteNumber(rawRight);

    if (!allPositiveFinite) {
      reasons.push('三栏比例包含非有限或非正值，已回退安全默认比例');
      sidebarRatio = safeBase.sidebarRatio;
      middleRatio = safeBase.middleRatio;
      rightRatio = safeBase.rightRatio;
    } else {
      const rawSum = rawSide + rawMid + rawRight;
      if (!isPositiveFiniteNumber(rawSum)) {
        reasons.push('三栏比例和计算溢出，已回退安全默认比例');
        sidebarRatio = safeBase.sidebarRatio;
        middleRatio = safeBase.middleRatio;
        rightRatio = safeBase.rightRatio;
      } else {
        if (Math.abs(rawSum - 1.0) > RATIO_SUM_TOLERANCE) {
          reasons.push(`三栏比例之和为 ${rawSum.toFixed(6)}（应为 1.0），已归一化`);
        }
        const normalized = normalizeRatioTriplet(rawSide, rawMid, rawRight);
        sidebarRatio = normalized.sidebarRatio;
        middleRatio = normalized.middleRatio;
        rightRatio = normalized.rightRatio;
      }
    }
  } else if (hasExplicitPixelWidths && (explicitSidebarPxValid || explicitRightPxValid)) {
    const rawMiddlePx = available - candidateSidebarPx - candidateRightPx;
    if (rawMiddlePx < MIN_MIDDLE_WIDTH) {
      reasons.push(`中栏可用宽度 ${rawMiddlePx}px 小于最小宽度 ${MIN_MIDDLE_WIDTH}px，已钳位`);
    }
    const clampedWidths = clampColumnWidthsForAvailable(
      candidateSidebarPx,
      candidateRightPx,
      available,
    );
    const derivedRatios = normalizeRatioTriplet(
      clampedWidths.sidebarWidth,
      clampedWidths.middleWidth,
      clampedWidths.rightWidth,
    );
    sidebarRatio = derivedRatios.sidebarRatio;
    middleRatio = derivedRatios.middleRatio;
    rightRatio = derivedRatios.rightRatio;
  }

  // 根据当前有效参考宽度验证比例是否低于三栏最小宽度，必要时钳位并回算比例使三栏严格自洽
  const preClampedSnapshot: LayoutSnapshot = {
    version,
    repoId,
    windowKind,
    displayId,
    x,
    y,
    width,
    height,
    sidebarWidth: safeBase.sidebarWidth,
    rightPanelWidth: safeBase.rightPanelWidth,
    sidebarRatio,
    middleRatio,
    rightRatio,
    workingCopyComposerRatio,
  };

  const resolvedWidths = resolveLayoutColumnWidths(preClampedSnapshot, referenceWidth);
  const rawSideWidthFromRatio = available * sidebarRatio;
  const rawMidWidthFromRatio = available * middleRatio;
  const rawRightWidthFromRatio = available * rightRatio;

  let violatedMinColumn = false;
  if (rawSideWidthFromRatio < MIN_SIDEBAR_WIDTH - 0.5) {
    violatedMinColumn = true;
    reasons.push(`左栏按比例换算宽度小于最小宽度 ${MIN_SIDEBAR_WIDTH}px，已钳位`);
  }
  if (rawMidWidthFromRatio < MIN_MIDDLE_WIDTH - 0.5) {
    violatedMinColumn = true;
    reasons.push(`中栏按比例换算宽度小于最小宽度 ${MIN_MIDDLE_WIDTH}px，已钳位`);
  }
  if (rawRightWidthFromRatio < MIN_RIGHT_PANEL_WIDTH - 0.5) {
    violatedMinColumn = true;
    reasons.push(`右栏按比例换算宽度小于最小宽度 ${MIN_RIGHT_PANEL_WIDTH}px，已钳位`);
  }

  if (violatedMinColumn) {
    const syncedRatios = normalizeRatioTriplet(
      resolvedWidths.sidebarWidth,
      resolvedWidths.middleWidth,
      resolvedWidths.rightWidth,
    );
    sidebarRatio = syncedRatios.sidebarRatio;
    middleRatio = syncedRatios.middleRatio;
    rightRatio = syncedRatios.rightRatio;
  } else {
    // 保证浮点精确和为 1.0
    const exactRatios = normalizeRatioTriplet(sidebarRatio, middleRatio, rightRatio);
    sidebarRatio = exactRatios.sidebarRatio;
    middleRatio = exactRatios.middleRatio;
    rightRatio = exactRatios.rightRatio;
  }

  // 9. 可选单调写入序号校验（保持缺省时不写入字段以兼容黄金契约）
  let writeSequence: number | undefined = undefined;
  if (input.writeSequence !== undefined) {
    if (isPositiveSafeInteger(input.writeSequence)) {
      writeSequence = input.writeSequence;
    } else {
      reasons.push(
        `写入序号 writeSequence 非法 (${String(input.writeSequence)})，已忽略`,
      );
    }
  } else if (isPositiveSafeInteger(safeBase.writeSequence)) {
    writeSequence = safeBase.writeSequence;
  }

  const finalSnapshot: LayoutSnapshot = {
    version,
    repoId,
    windowKind,
    displayId,
    x,
    y,
    width,
    height,
    sidebarWidth: resolvedWidths.sidebarWidth,
    rightPanelWidth: resolvedWidths.rightWidth,
    sidebarRatio,
    middleRatio,
    rightRatio,
    workingCopyComposerRatio,
  };
  if (writeSequence !== undefined) {
    finalSnapshot.writeSequence = writeSequence;
  }

  return {
    snapshot: finalSnapshot,
    hadInvalidValues: reasons.length > 0,
    reasons,
  };
}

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
  snapshot: LayoutSnapshot,
  displays: readonly DisplayRect[],
  options?: ClampWindowOptions,
): LayoutSnapshot {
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

  // 计算跨 DPI 缩放换算因子（同缩放或未提供 sourceScaleFactor 时保持 1.0，误差 <= 1px）
  const rawSourceScale = options?.sourceScaleFactor;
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

  // 同步更新列宽与最终宽度的自洽关系（在极端窄屏 < 900px 情况下仍保持有效比例）
  const nextSnapshot: LayoutSnapshot = {
    ...sanitized,
    displayId: targetDisplay.displayId,
    x: roundLogicalPx(finalX),
    y: roundLogicalPx(finalY),
    width: roundLogicalPx(finalWidth),
    height: roundLogicalPx(finalHeight),
  };

  const resolvedColumns = resolveLayoutColumnWidths(nextSnapshot, nextSnapshot.width);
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

/**
 * 创建默认布局持久化适配器：
 * - 在 Tauri 运行时或注入自定义 IPC 传输适配器时调用 layout_load / layout_save IPC 命令；
 * - 加载前严格校验快照归属字段（repoId / windowKind），不匹配时拒绝采用并回退默认布局（P1-02）；
 * - 在非 Tauri 浏览器预览模式下安全降级为内存存储并校验单调 writeSequence，不抛未捕获错误。
 */
export function createDefaultLayoutPersistenceAdapter(): LayoutPersistenceAdapter {
  const memoryStore = new Map<string, LayoutSnapshot>();

  function createFallbackSnapshot(
    repoId: string | null,
    windowKind: WindowKind,
  ): LayoutSnapshot {
    return sanitizeLayoutSnapshot(
      {
        ...DEFAULT_MAIN_LAYOUT,
        repoId,
        windowKind,
      },
      DEFAULT_MAIN_LAYOUT,
    ).snapshot;
  }

  function saveToMemoryWithSeqCheck(key: string, clean: LayoutSnapshot): void {
    const existing = memoryStore.get(key);
    const existingSeq = existing?.writeSequence;
    if (isPositiveSafeInteger(existingSeq)) {
      const incomingSeq = clean.writeSequence;
      if (!isPositiveSafeInteger(incomingSeq) || incomingSeq <= existingSeq) {
        const err: CommandError = {
          code: 'StaleState',
          message: `Stale layout writeSequence (${String(incomingSeq ?? null)} <= ${existingSeq})`,
          retryable: false,
          details: {
            reason: 'stale_write_sequence',
            existingWriteSequence: existingSeq,
            incomingWriteSequence: incomingSeq ?? null,
          },
        };
        throw err;
      }
    }
    memoryStore.set(key, cloneLayout(clean));
  }

  return {
    async load(repoId: string | null, windowKind: WindowKind): Promise<LayoutSnapshot> {
      const normalizedRepo = normalizeRepoId(repoId);
      const key = makeLayoutScopeKey(normalizedRepo, windowKind);

      if (!isTauriRuntime() && getIpcTransportAdapter() === null) {
        const stored = memoryStore.get(key);
        if (!stored) {
          return createFallbackSnapshot(normalizedRepo, windowKind);
        }
        const ownership = validateLayoutOwnership(stored, normalizedRepo, windowKind);
        if (!ownership.valid) {
          return createFallbackSnapshot(normalizedRepo, windowKind);
        }
        return cloneLayout(stored);
      }

      try {
        const loaded = await invokeCommand(IPC_COMMANDS.LAYOUT_LOAD, {
          repoId: normalizedRepo,
          windowKind,
        });
        // P1-02：加载快照前严格验证归属字段，不匹配时拒绝采用并回退默认布局，绝不静默改写归属
        const ownership = validateLayoutOwnership(loaded, normalizedRepo, windowKind);
        if (!ownership.valid) {
          return createFallbackSnapshot(normalizedRepo, windowKind);
        }
        const clean = sanitizeLayoutSnapshot(
          loaded,
          createFallbackSnapshot(normalizedRepo, windowKind),
        ).snapshot;
        memoryStore.set(key, cloneLayout(clean));
        return clean;
      } catch (err) {
        const normalized = normalizeCommandError(err);
        if (!isTauriRuntime() && normalized.code === 'NotImplemented') {
          const stored = memoryStore.get(key);
          return stored
            ? cloneLayout(stored)
            : createFallbackSnapshot(normalizedRepo, windowKind);
        }
        throw normalized;
      }
    },

    async save(layout: LayoutSnapshot): Promise<void> {
      const clean = sanitizeLayoutSnapshot(layout, DEFAULT_MAIN_LAYOUT).snapshot;
      const key = makeLayoutScopeKey(clean.repoId, clean.windowKind);

      if (!isTauriRuntime() && getIpcTransportAdapter() === null) {
        saveToMemoryWithSeqCheck(key, clean);
        return;
      }

      try {
        await invokeCommand(IPC_COMMANDS.LAYOUT_SAVE, { layout: clean });
        memoryStore.set(key, cloneLayout(clean));
      } catch (err) {
        const normalized = normalizeCommandError(err);
        if (!isTauriRuntime() && normalized.code === 'NotImplemented') {
          saveToMemoryWithSeqCheck(key, clean);
          return;
        }
        throw normalized;
      }
    },
  };
}

/** 创建基于 Svelte 5 Runes 的布局状态 Store 实例 */
export function createLayoutStore(options?: LayoutStoreOptions) {
  const adapter: LayoutPersistenceAdapter =
    options?.adapter ?? createDefaultLayoutPersistenceAdapter();
  const initialWindowKind: WindowKind = isValidWindowKind(options?.windowKind)
    ? options.windowKind
    : 'main';
  const hasInitialViewportOverride = isPositiveFiniteNumber(
    options?.initialViewportWidth,
  );
  const initialViewportWidth: number = hasInitialViewportOverride
    ? roundLogicalPx(options!.initialViewportWidth!)
    : DEFAULT_MAIN_LAYOUT.width;
  const debounceMs: number =
    isFiniteNumber(options?.debounceMs) && options.debounceMs > 0
      ? Math.round(options.debounceMs)
      : 0;

  function createScopedDefault(
    repoId: string | null,
    kind: WindowKind,
  ): LayoutSnapshot {
    return sanitizeLayoutSnapshot(
      {
        ...DEFAULT_MAIN_LAYOUT,
        repoId,
        windowKind: kind,
      },
      DEFAULT_MAIN_LAYOUT,
    ).snapshot;
  }

  let activeRepoId = $state<string | null>(null);
  let windowKind = $state<WindowKind>(initialWindowKind);
  let viewportWidth = $state<number>(initialViewportWidth);
  let hasExplicitViewportWidth = hasInitialViewportOverride;
  let layout = $state<LayoutSnapshot>(createScopedDefault(null, initialWindowKind));
  let loadGeneration = $state<number>(0);
  let saveSequence = $state<number>(0);
  let isLoading = $state<boolean>(false);
  let isSaving = $state<boolean>(false);
  let isDirty = $state<boolean>(false);
  let lastError = $state<CommandError | null>(null);

  // 按 (windowKind, repoId) 严格隔离的缓存、本地修订、已确认修订、脏集合、单调写入序号与单飞合并队列（P0-03 / P1-01）
  const layoutCache = new Map<string, LayoutSnapshot>();
  const localRevisionByKey = new Map<string, number>();
  const committedRevisionByKey = new Map<string, number>();
  const dirtyKeys = new Set<string>();
  const writeSequenceByKey = new Map<string, number>();
  const pendingTimersByKey = new Map<string, ReturnType<typeof setTimeout>>();
  const pendingPayloadByKey = new Map<
    string,
    { layout: LayoutSnapshot; revision: number }
  >();
  const queuedSaveByKey = new Map<
    string,
    { layout: LayoutSnapshot; revision: number }
  >();
  const inFlightPromiseByKey = new Map<string, Promise<void>>();
  const inFlightRevisionByKey = new Map<string, number>();
  const inFlightSaves = new Set<Promise<void>>();

  // reset() 递增 storeEpoch，彻底隔离重置前遗留的全部异步回调
  let storeEpoch = 0;

  const columnWidths = $derived<LayoutColumnWidths>(
    resolveLayoutColumnWidths(layout, viewportWidth),
  );

  function getActiveKey(): string {
    return makeLayoutScopeKey(activeRepoId, windowKind);
  }

  function clearPendingTimer(key: string): void {
    const timer = pendingTimersByKey.get(key);
    if (timer !== undefined) {
      clearTimeout(timer);
      pendingTimersByKey.delete(key);
    }
    pendingPayloadByKey.delete(key);
  }

  function hasUnconfirmedScopeState(key: string): boolean {
    const localRev = localRevisionByKey.get(key) ?? 0;
    const committedRev = committedRevisionByKey.get(key) ?? 0;
    return (
      dirtyKeys.has(key) ||
      localRev > committedRev ||
      inFlightPromiseByKey.has(key) ||
      queuedSaveByKey.has(key) ||
      pendingPayloadByKey.has(key)
    );
  }

  function extractExistingWriteSequenceFromError(err: CommandError): number | null {
    if (err.code !== 'StaleState' || err.details === null || typeof err.details !== 'object') {
      return null;
    }
    const raw: unknown = Reflect.get(err.details, 'existingWriteSequence');
    return isPositiveSafeInteger(raw) ? raw : null;
  }

  /** 按当前作用域实际参考宽度净化快照，避免旧快照 width 压缩当前宽屏比例（P0-02） */
  function sanitizeSnapshotForKey(
    key: string,
    snapshotToSave: LayoutSnapshot,
  ): LayoutSnapshot {
    const useLiveViewport =
      key === getActiveKey() &&
      hasExplicitViewportWidth &&
      isPositiveFiniteNumber(viewportWidth) &&
      viewportWidth >= MIN_WINDOW_WIDTH;
    const effectiveWidth = useLiveViewport
      ? roundLogicalPx(viewportWidth)
      : Math.max(MIN_WINDOW_WIDTH, roundLogicalPx(snapshotToSave.width));
    const prepared: LayoutSnapshot = {
      ...snapshotToSave,
      width: effectiveWidth,
    };
    return sanitizeLayoutSnapshot(prepared, DEFAULT_MAIN_LAYOUT, {
      referenceViewportWidth: effectiveWidth,
    }).snapshot;
  }

  /**
   * 单飞串行队列核心（P0-03）：
   * - 同一作用域 key 任意时刻至多存在一个在途 adapter.save()；
   * - 在途期间新到达的提交自动合并到 queuedSaveByKey，待前一次完成后立刻按更新的递增 writeSequence 落盘；
   * - 彻底杜绝同仓两次保存逆序完成导致旧值覆写新值。
   */
  function dispatchSaveForKey(
    key: string,
    snapshotToSave: LayoutSnapshot,
    snapshotRevision: number,
  ): Promise<void> {
    clearPendingTimer(key);

    const cleanSnapshot = sanitizeSnapshotForKey(key, snapshotToSave);
    saveSequence += 1;

    // 若该作用域已有在途写入，则合并为待执行最新快照，绝不并发发起第二条写入
    const existingInFlight = inFlightPromiseByKey.get(key);
    if (existingInFlight !== undefined) {
      const existingQueued = queuedSaveByKey.get(key);
      if (existingQueued === undefined || snapshotRevision >= existingQueued.revision) {
        queuedSaveByKey.set(key, {
          layout: cloneLayout(cleanSnapshot),
          revision: snapshotRevision,
        });
      }
      if (key === getActiveKey()) {
        isSaving = true;
      }
      return existingInFlight;
    }

    const capturedEpoch = storeEpoch;
    let currentLayoutToSave = cleanSnapshot;
    let currentRevisionToSave = snapshotRevision;

    if (key === getActiveKey()) {
      isSaving = true;
    }

    let runnerPromise!: Promise<void>;
    runnerPromise = (async () => {
      try {
        while (true) {
          if (capturedEpoch !== storeEpoch) {
            return;
          }

          const nextScopeSeq = (writeSequenceByKey.get(key) ?? 0) + 1;
          writeSequenceByKey.set(key, nextScopeSeq);
          const payloadWithSeq: LayoutSnapshot = {
            ...cloneLayout(currentLayoutToSave),
            writeSequence: nextScopeSeq,
          };
          inFlightRevisionByKey.set(key, currentRevisionToSave);

          try {
            await adapter.save(payloadWithSeq);

            if (capturedEpoch !== storeEpoch) {
              return;
            }

            const prevCommitted = committedRevisionByKey.get(key) ?? 0;
            if (currentRevisionToSave > prevCommitted) {
              committedRevisionByKey.set(key, currentRevisionToSave);
            }

            // 同步更新缓存中已确认的 writeSequence，但不覆写更新的本地编辑
            const cached = layoutCache.get(key);
            if (cached !== undefined && (localRevisionByKey.get(key) ?? 0) <= currentRevisionToSave) {
              cached.writeSequence = nextScopeSeq;
            }
            if (
              key === getActiveKey() &&
              (localRevisionByKey.get(key) ?? 0) <= currentRevisionToSave
            ) {
              layout = { ...layout, writeSequence: nextScopeSeq };
            }

            // 若在途期间合并了更新的快照，继续串行落盘最新值
            const queued = queuedSaveByKey.get(key);
            if (queued !== undefined) {
              queuedSaveByKey.delete(key);
              currentLayoutToSave = sanitizeSnapshotForKey(key, queued.layout);
              currentRevisionToSave = queued.revision;
              continue;
            }

            const latestLocalRev = localRevisionByKey.get(key) ?? 0;
            const latestCommittedRev = committedRevisionByKey.get(key) ?? 0;
            if (latestLocalRev <= latestCommittedRev) {
              dirtyKeys.delete(key);
            }

            if (key === getActiveKey()) {
              isSaving = false;
              isDirty = dirtyKeys.has(key);
              lastError = null;
            }
            return;
          } catch (err) {
            if (capturedEpoch !== storeEpoch) {
              return;
            }

            const normalizedErr = normalizeCommandError(err);
            const serverSeq = extractExistingWriteSequenceFromError(normalizedErr);
            if (serverSeq !== null) {
              writeSequenceByKey.set(
                key,
                Math.max(writeSequenceByKey.get(key) ?? 0, serverSeq),
              );
            }

            // 若在旧保存失败前已有更新的待写快照入队，直接推进执行最新快照而不让旧错误污染状态
            const queued = queuedSaveByKey.get(key);
            if (queued !== undefined) {
              queuedSaveByKey.delete(key);
              currentLayoutToSave = sanitizeSnapshotForKey(key, queued.layout);
              currentRevisionToSave = queued.revision;
              continue;
            }

            // 最新一次保存失败：保留 dirty 标记供后续显式 flush() 重试
            dirtyKeys.add(key);
            if (key === getActiveKey()) {
              isSaving = false;
              isDirty = true;
              lastError = normalizedErr;
            }
            return;
          }
        }
      } finally {
        if (inFlightPromiseByKey.get(key) === runnerPromise) {
          inFlightPromiseByKey.delete(key);
          inFlightRevisionByKey.delete(key);
        }
        inFlightSaves.delete(runnerPromise);
      }
    })();

    inFlightPromiseByKey.set(key, runnerPromise);
    inFlightSaves.add(runnerPromise);
    return runnerPromise;
  }

  /** 调度防抖保存（仅当配置了 debounceMs > 0 时启用） */
  function scheduleDebouncedSave(
    key: string,
    snapshotToSave: LayoutSnapshot,
    revision: number,
  ): void {
    clearPendingTimer(key);
    const snapshotCopy = cloneLayout(snapshotToSave);
    pendingPayloadByKey.set(key, { layout: snapshotCopy, revision });
    const capturedEpoch = storeEpoch;
    const timer = setTimeout(() => {
      pendingTimersByKey.delete(key);
      const pending = pendingPayloadByKey.get(key);
      pendingPayloadByKey.delete(key);
      if (capturedEpoch !== storeEpoch || pending === undefined) {
        return;
      }
      void dispatchSaveForKey(key, pending.layout, pending.revision);
    }, debounceMs);
    pendingTimersByKey.set(key, timer);
  }

  /** 应用一次本地布局变更：递增本地修订号、写入隔离缓存并按需落盘 */
  function applyLocalMutation(
    nextSnapshot: LayoutSnapshot,
    commit: boolean,
  ): LayoutSnapshot {
    const key = getActiveKey();
    const enforced: LayoutSnapshot = {
      ...nextSnapshot,
      repoId: activeRepoId,
      windowKind,
    };
    const nextRevision = (localRevisionByKey.get(key) ?? 0) + 1;
    localRevisionByKey.set(key, nextRevision);
    dirtyKeys.add(key);

    layout = enforced;
    layoutCache.set(key, cloneLayout(enforced));
    isDirty = true;

    if (commit) {
      void dispatchSaveForKey(key, enforced, nextRevision);
    } else if (debounceMs > 0) {
      scheduleDebouncedSave(key, enforced, nextRevision);
    }

    return cloneLayout(enforced);
  }

  /** 更新当前视口逻辑宽度（仅接受有限正数，用于实时列宽与无失真保存参考） */
  function setViewportWidth(width: number): void {
    if (!isPositiveFiniteNumber(width)) {
      return;
    }
    viewportWidth = roundLogicalPx(width);
    hasExplicitViewportWidth = true;
  }

  /** 切换到目标仓库（或 null 全局）与窗口类型并异步加载持久化布局 */
  async function loadForRepo(
    repoId: string | null,
    loadOptions?: {
      windowKind?: WindowKind;
      displays?: readonly DisplayRect[];
      sourceScaleFactor?: number;
    },
  ): Promise<LayoutSnapshot> {
    const targetRepoId = normalizeRepoId(repoId);
    const targetWindowKind: WindowKind = isValidWindowKind(loadOptions?.windowKind)
      ? loadOptions.windowKind
      : windowKind;

    const prevKey = getActiveKey();
    const nextKey = makeLayoutScopeKey(targetRepoId, targetWindowKind);

    // 切仓离开旧仓前，若旧仓存在未落盘的本地编辑或防抖保存，立刻触发旧仓单飞落盘防止丢失
    if (prevKey !== nextKey) {
      const prevPending = pendingPayloadByKey.get(prevKey);
      if (prevPending !== undefined) {
        void dispatchSaveForKey(prevKey, prevPending.layout, prevPending.revision);
      } else if (dirtyKeys.has(prevKey)) {
        const prevCached = layoutCache.get(prevKey) ?? cloneLayout(layout);
        const prevRev = localRevisionByKey.get(prevKey) ?? 0;
        const prevCommitted = committedRevisionByKey.get(prevKey) ?? 0;
        const prevQueuedRev = queuedSaveByKey.get(prevKey)?.revision ?? -1;
        const prevInFlightRev = inFlightRevisionByKey.get(prevKey) ?? -1;
        const latestScheduledRev = Math.max(prevQueuedRev, prevInFlightRev);
        if (prevRev > prevCommitted && prevRev > latestScheduledRev) {
          void dispatchSaveForKey(prevKey, prevCached, prevRev);
        }
      }
    }

    loadGeneration += 1;
    const capturedGen = loadGeneration;
    const capturedEpoch = storeEpoch;

    activeRepoId = targetRepoId;
    windowKind = targetWindowKind;
    lastError = null;
    isLoading = true;
    isSaving = inFlightPromiseByKey.has(nextKey);

    // 切仓立即隔离内存视图：命中本仓缓存则直接呈现（含未确认脏编辑），否则呈现干净默认基线，杜绝跨仓串值
    if (prevKey !== nextKey) {
      const cached = layoutCache.get(nextKey);
      const immediateBase = cached
        ? cloneLayout(cached)
        : createScopedDefault(targetRepoId, targetWindowKind);
      const immediateClamped =
        loadOptions?.displays && loadOptions.displays.length > 0
          ? clampWindowToVisibleDisplays(immediateBase, loadOptions.displays, {
              sourceScaleFactor: loadOptions.sourceScaleFactor,
            })
          : immediateBase;
      layout = immediateClamped;
      isDirty = dirtyKeys.has(nextKey);
    }

    const capturedRevision = localRevisionByKey.get(nextKey) ?? 0;
    const hadUnconfirmedBeforeLoad = hasUnconfirmedScopeState(nextKey);

    try {
      const loaded = await adapter.load(targetRepoId, targetWindowKind);

      // 严格过期回调拦截：reset、切仓或更新的 loadGeneration 均拦截
      if (
        capturedEpoch !== storeEpoch ||
        capturedGen !== loadGeneration ||
        getActiveKey() !== nextKey
      ) {
        return cloneLayout(layout);
      }

      // P1-02：校验加载快照归属字段与请求键严格一致，不匹配时绝不采用并拒绝静默改写归属
      const ownership = validateLayoutOwnership(loaded, targetRepoId, targetWindowKind);
      if (ownership.valid && isPositiveSafeInteger(loaded.writeSequence)) {
        writeSequenceByKey.set(
          nextKey,
          Math.max(writeSequenceByKey.get(nextKey) ?? 0, loaded.writeSequence),
        );
      }

      // P1-01：若本仓在加载前或加载期间存在尚未确认落盘的脏修订/在途保存，旧磁盘值绝不得覆盖本地缓存或清除 dirty
      const hasUnconfirmedNow =
        hasUnconfirmedScopeState(nextKey) ||
        (localRevisionByKey.get(nextKey) ?? 0) !== capturedRevision;
      const hasExplicitOlderWriteSeq =
        ownership.valid &&
        isPositiveSafeInteger(loaded.writeSequence) &&
        loaded.writeSequence < (writeSequenceByKey.get(nextKey) ?? 0);

      if (hadUnconfirmedBeforeLoad || hasUnconfirmedNow || hasExplicitOlderWriteSeq) {
        isLoading = false;
        isDirty = dirtyKeys.has(nextKey);
        isSaving = inFlightPromiseByKey.has(nextKey);
        if (loadOptions?.displays && loadOptions.displays.length > 0) {
          const clampedKeep = clampWindowToVisibleDisplays(layout, loadOptions.displays, {
            sourceScaleFactor: loadOptions.sourceScaleFactor,
          });
          layout = clampedKeep;
          layoutCache.set(nextKey, cloneLayout(clampedKeep));
        }
        return cloneLayout(layout);
      }

      const fallback = createScopedDefault(targetRepoId, targetWindowKind);
      const sanitized = ownership.valid
        ? sanitizeLayoutSnapshot(loaded, fallback, {
            referenceViewportWidth: hasExplicitViewportWidth ? viewportWidth : undefined,
          }).snapshot
        : fallback;

      const finalSnapshot =
        loadOptions?.displays && loadOptions.displays.length > 0
          ? clampWindowToVisibleDisplays(sanitized, loadOptions.displays, {
              sourceScaleFactor: loadOptions.sourceScaleFactor,
            })
          : sanitized;

      layout = finalSnapshot;
      if (!hasExplicitViewportWidth) {
        viewportWidth = finalSnapshot.width;
      }
      layoutCache.set(nextKey, cloneLayout(finalSnapshot));
      dirtyKeys.delete(nextKey);
      isDirty = false;
      isLoading = false;
      isSaving = inFlightPromiseByKey.has(nextKey);
      lastError = null;
      return cloneLayout(finalSnapshot);
    } catch (err) {
      if (
        capturedEpoch !== storeEpoch ||
        capturedGen !== loadGeneration ||
        getActiveKey() !== nextKey
      ) {
        return cloneLayout(layout);
      }

      isLoading = false;
      isSaving = inFlightPromiseByKey.has(nextKey);
      if (
        hadUnconfirmedBeforeLoad ||
        hasUnconfirmedScopeState(nextKey) ||
        (localRevisionByKey.get(nextKey) ?? 0) !== capturedRevision
      ) {
        isDirty = dirtyKeys.has(nextKey);
        return cloneLayout(layout);
      }

      lastError = normalizeCommandError(err);
      return cloneLayout(layout);
    }
  }

  /** 设置三栏宽度比例（按实时视口宽度校验、归一化、最小列宽钳位并同步像素宽） */
  function setColumnRatios(
    sidebarRatio: number,
    middleRatio: number,
    rightRatio: number,
    commitOptions?: { commit?: boolean },
  ): LayoutSnapshot {
    const effectiveWidth =
      hasExplicitViewportWidth && viewportWidth >= MIN_WINDOW_WIDTH
        ? viewportWidth
        : layout.width;
    const sanitized = sanitizeLayoutSnapshot(
      {
        ...layout,
        width: effectiveWidth,
        sidebarRatio,
        middleRatio,
        rightRatio,
      },
      layout,
      { referenceViewportWidth: effectiveWidth },
    ).snapshot;
    return applyLocalMutation(sanitized, commitOptions?.commit === true);
  }

  /** 拖动左-中或中-右垂直分隔线平滑更新三栏比例（同步实时有效宽度避免保存失真，拖动中不频繁落盘） */
  function dragVerticalSplitter(
    splitter: VerticalSplitterKind,
    deltaPx: number,
    viewportWidthOverride?: number,
  ): LayoutSnapshot {
    const effectiveWidth = isPositiveFiniteNumber(viewportWidthOverride)
      ? roundLogicalPx(viewportWidthOverride)
      : viewportWidth;
    if (isPositiveFiniteNumber(viewportWidthOverride)) {
      viewportWidth = effectiveWidth;
      hasExplicitViewportWidth = true;
    }
    const dragged = computeThreeColumnRatiosFromDrag(
      layout,
      splitter,
      deltaPx,
      effectiveWidth,
    );
    const nextLayout: LayoutSnapshot = {
      ...layout,
      width: Math.max(MIN_WINDOW_WIDTH, effectiveWidth),
      sidebarRatio: dragged.sidebarRatio,
      middleRatio: dragged.middleRatio,
      rightRatio: dragged.rightRatio,
      sidebarWidth: dragged.sidebarWidth,
      rightPanelWidth: dragged.rightWidth,
    };
    return applyLocalMutation(nextLayout, false);
  }

  /** 重置三栏比例至默认冻结值 */
  function resetColumnRatios(commitOptions?: { commit?: boolean }): LayoutSnapshot {
    return setColumnRatios(
      DEFAULT_MAIN_LAYOUT.sidebarRatio,
      DEFAULT_MAIN_LAYOUT.middleRatio,
      DEFAULT_MAIN_LAYOUT.rightRatio,
      commitOptions,
    );
  }

  /** 设置 Working Copy 提交面板高度占比（越界钳位至 [0.15, 0.75]，非法值回退 0.28） */
  function setWorkingCopyComposerRatio(
    ratio: number,
    commitOptions?: { commit?: boolean },
  ): LayoutSnapshot {
    const effectiveWidth =
      hasExplicitViewportWidth && viewportWidth >= MIN_WINDOW_WIDTH
        ? viewportWidth
        : layout.width;
    const sanitized = sanitizeLayoutSnapshot(
      {
        ...layout,
        workingCopyComposerRatio: ratio,
      },
      layout,
      { referenceViewportWidth: effectiveWidth },
    ).snapshot;
    return applyLocalMutation(sanitized, commitOptions?.commit === true);
  }

  /** 重置 Working Copy 提交面板高度占比至默认 0.28 */
  function resetWorkingCopyComposerRatio(
    commitOptions?: { commit?: boolean },
  ): LayoutSnapshot {
    return setWorkingCopyComposerRatio(
      DEFAULT_WORKING_COPY_COMPOSER_RATIO,
      commitOptions,
    );
  }

  /** 更新窗口逻辑坐标、尺寸与显示器归属（可选立即按可见屏钳位与落盘） */
  function setWindowBounds(
    bounds: WindowBoundsUpdate,
    boundsOptions?: {
      displays?: readonly DisplayRect[];
      sourceScaleFactor?: number;
      commit?: boolean;
    },
  ): LayoutSnapshot {
    const nextWidthCandidate = isPositiveFiniteNumber(bounds.width)
      ? Math.max(MIN_WINDOW_WIDTH, roundLogicalPx(bounds.width))
      : layout.width;
    const sanitized = sanitizeLayoutSnapshot(
      {
        ...layout,
        ...bounds,
      },
      layout,
      { referenceViewportWidth: nextWidthCandidate },
    ).snapshot;

    const finalSnapshot =
      boundsOptions?.displays && boundsOptions.displays.length > 0
        ? clampWindowToVisibleDisplays(sanitized, boundsOptions.displays, {
            sourceScaleFactor: boundsOptions.sourceScaleFactor,
          })
        : sanitized;

    viewportWidth = finalSnapshot.width;
    return applyLocalMutation(finalSnapshot, boundsOptions?.commit === true);
  }

  /** 根据最新可见显示器集合执行拔屏回收与 DPI 缩放钳位 */
  function applyDisplays(
    displays: readonly DisplayRect[],
    displayOptions?: ClampWindowOptions & { commit?: boolean },
  ): LayoutSnapshot {
    const clamped = clampWindowToVisibleDisplays(layout, displays, {
      sourceScaleFactor: displayOptions?.sourceScaleFactor,
    });
    const changed =
      clamped.displayId !== layout.displayId ||
      clamped.x !== layout.x ||
      clamped.y !== layout.y ||
      clamped.width !== layout.width ||
      clamped.height !== layout.height ||
      clamped.sidebarWidth !== layout.sidebarWidth ||
      clamped.rightPanelWidth !== layout.rightPanelWidth;

    if (!changed && displayOptions?.commit !== true) {
      return cloneLayout(layout);
    }

    viewportWidth = clamped.width;
    return applyLocalMutation(clamped, displayOptions?.commit === true);
  }

  /** 立即提交并落盘当前活跃仓库的布局快照（可选校验预期作用域防止跨仓误提交） */
  async function commitLayout(commitOptions?: {
    expectedRepoId?: string | null;
    expectedWindowKind?: WindowKind;
  }): Promise<void> {
    if (
      commitOptions?.expectedRepoId !== undefined &&
      normalizeRepoId(commitOptions.expectedRepoId) !== activeRepoId
    ) {
      return;
    }
    if (
      commitOptions?.expectedWindowKind !== undefined &&
      commitOptions.expectedWindowKind !== windowKind
    ) {
      return;
    }

    const key = getActiveKey();
    const currentRev = localRevisionByKey.get(key) ?? 0;
    const snapshotToSave = sanitizeSnapshotForKey(key, {
      ...layout,
      repoId: activeRepoId,
      windowKind,
    });
    layout = snapshotToSave;
    layoutCache.set(key, cloneLayout(snapshotToSave));
    await dispatchSaveForKey(key, snapshotToSave, currentRev);
  }

  /** 立即冲刷全部作用域的待防抖与脏布局落盘，并等待所有在途及排队保存结束（P1-01） */
  async function flush(): Promise<void> {
    const pendingEntries = Array.from(pendingPayloadByKey.entries());
    for (const [key, entry] of pendingEntries) {
      void dispatchSaveForKey(key, entry.layout, entry.revision);
    }

    const activeKey = getActiveKey();
    const allDirtyScopes = Array.from(dirtyKeys);
    for (const scopeKey of allDirtyScopes) {
      const localRev = localRevisionByKey.get(scopeKey) ?? 0;
      const committedRev = committedRevisionByKey.get(scopeKey) ?? 0;
      const queuedRev = queuedSaveByKey.get(scopeKey)?.revision ?? -1;
      const inFlightRev = inFlightRevisionByKey.get(scopeKey) ?? -1;
      const latestScheduledRev = Math.max(queuedRev, inFlightRev);

      if (localRev > committedRev && localRev > latestScheduledRev) {
        const snapshotToSave =
          scopeKey === activeKey
            ? cloneLayout({
                ...layout,
                repoId: activeRepoId,
                windowKind,
              })
            : layoutCache.get(scopeKey) !== undefined
              ? cloneLayout(layoutCache.get(scopeKey)!)
              : null;
        if (snapshotToSave !== null) {
          layoutCache.set(scopeKey, cloneLayout(snapshotToSave));
          void dispatchSaveForKey(scopeKey, snapshotToSave, localRev);
        }
      }
    }

    while (inFlightSaves.size > 0) {
      const batch = Array.from(inFlightSaves);
      await Promise.allSettled(batch);
    }
  }

  /** 查询指定仓库与窗口类型是否仍有未确认的脏布局修订 */
  function isScopeDirty(
    repoId: string | null,
    windowKindOverride?: WindowKind,
  ): boolean {
    const targetRepo = normalizeRepoId(repoId);
    const targetKind: WindowKind = isValidWindowKind(windowKindOverride)
      ? windowKindOverride
      : windowKind;
    return dirtyKeys.has(makeLayoutScopeKey(targetRepo, targetKind));
  }

  /** 读取指定作用域当前已分配的最高 writeSequence */
  function getWriteSequence(
    repoId: string | null = activeRepoId,
    windowKindOverride?: WindowKind,
  ): number {
    const targetRepo = normalizeRepoId(repoId);
    const targetKind: WindowKind = isValidWindowKind(windowKindOverride)
      ? windowKindOverride
      : windowKind;
    return writeSequenceByKey.get(makeLayoutScopeKey(targetRepo, targetKind)) ?? 0;
  }

  /** 读取指定仓库与窗口类型已缓存的布局快照（不存在返回 null） */
  function getCachedLayout(
    repoId: string | null,
    windowKindOverride?: WindowKind,
  ): LayoutSnapshot | null {
    const targetRepo = normalizeRepoId(repoId);
    const targetKind: WindowKind = isValidWindowKind(windowKindOverride)
      ? windowKindOverride
      : windowKind;
    const cached = layoutCache.get(makeLayoutScopeKey(targetRepo, targetKind));
    return cached ? cloneLayout(cached) : null;
  }

  /** 重置 Store 全部状态与缓存，并作废全部在途异步 load/save 回调 */
  function reset(): void {
    storeEpoch += 1;
    loadGeneration += 1;
    saveSequence += 1;

    for (const timer of pendingTimersByKey.values()) {
      clearTimeout(timer);
    }
    pendingTimersByKey.clear();
    pendingPayloadByKey.clear();
    queuedSaveByKey.clear();
    inFlightPromiseByKey.clear();
    inFlightRevisionByKey.clear();
    layoutCache.clear();
    localRevisionByKey.clear();
    committedRevisionByKey.clear();
    dirtyKeys.clear();
    writeSequenceByKey.clear();

    activeRepoId = null;
    windowKind = initialWindowKind;
    viewportWidth = initialViewportWidth;
    hasExplicitViewportWidth = hasInitialViewportOverride;
    layout = createScopedDefault(null, initialWindowKind);
    isLoading = false;
    isSaving = false;
    isDirty = false;
    lastError = null;
  }

  return {
    get layout() {
      return layout;
    },
    get activeRepoId() {
      return activeRepoId;
    },
    get windowKind() {
      return windowKind;
    },
    get viewportWidth() {
      return viewportWidth;
    },
    get columnWidths() {
      return columnWidths;
    },
    get loadGeneration() {
      return loadGeneration;
    },
    get saveSequence() {
      return saveSequence;
    },
    get isLoading() {
      return isLoading;
    },
    get isSaving() {
      return isSaving;
    },
    get isDirty() {
      return isDirty;
    },
    get lastError() {
      return lastError;
    },
    setViewportWidth,
    loadForRepo,
    setColumnRatios,
    dragVerticalSplitter,
    resetColumnRatios,
    setWorkingCopyComposerRatio,
    resetWorkingCopyComposerRatio,
    setWindowBounds,
    applyDisplays,
    commitLayout,
    flush,
    isScopeDirty,
    getWriteSequence,
    getCachedLayout,
    reset,
  };
}

export type LayoutStore = ReturnType<typeof createLayoutStore>;

/** 全局布局状态 Store 单例 */
export const layoutStore: LayoutStore = createLayoutStore();
