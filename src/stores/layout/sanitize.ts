// 布局快照净化和默认作用域快照构造

import {
  DEFAULT_MAIN_LAYOUT,
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_SIDEBAR_WIDTH,
  MIN_WINDOW_WIDTH,
  SPLITTER_TOTAL_WIDTH,
  resolveLayoutColumnWidths,
  type LayoutSnapshot,
  type WindowKind,
} from '$lib/ipc';
import {
  clampColumnWidthsForAvailable,
  clampNumber,
  cloneLayout,
  isFiniteNumber,
  isNonEmptyString,
  isPositiveFiniteNumber,
  isPositiveSafeInteger,
  isValidWindowKind,
  normalizeRatioTriplet,
  normalizeRepoId,
  roundLogicalPx,
} from './primitives';
import {
  DEFAULT_WORKING_COPY_COMPOSER_RATIO,
  MIN_WINDOW_HEIGHT,
  WORKING_COPY_COMPOSER_MAX_RATIO,
  WORKING_COPY_COMPOSER_MIN_RATIO,
  type SanitizeLayoutOptions,
  type SanitizeLayoutResult,
  type VersionedLayoutSnapshot,
} from './types';

/** 三栏比例之和校验容差（与 ipc.ts / Rust LayoutSnapshot 同源） */
const RATIO_SUM_TOLERANCE = 1e-6;

/** 从可选 fallback 构建绝对干净的基线布局快照（绝不传播 fallback 中的坏值） */
function buildCleanFallbackBase(
  fallback?: Partial<VersionedLayoutSnapshot>,
): VersionedLayoutSnapshot {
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
  input: Partial<VersionedLayoutSnapshot> | null | undefined,
  fallback?: Partial<VersionedLayoutSnapshot>,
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

  // 9. 可选多窗口并发元数据校验（保持缺省时不写入字段以兼容黄金契约）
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

  let writerId: string | undefined = undefined;
  if (input.writerId !== undefined) {
    if (isNonEmptyString(input.writerId)) {
      writerId = input.writerId.trim();
    } else {
      reasons.push(`写入方标识 writerId 非法 (${String(input.writerId)})，已忽略`);
    }
  } else if (isNonEmptyString(safeBase.writerId)) {
    writerId = safeBase.writerId.trim();
  }

  let writeEpoch: number | undefined = undefined;
  if (input.writeEpoch !== undefined) {
    if (isPositiveSafeInteger(input.writeEpoch)) {
      writeEpoch = input.writeEpoch;
    } else {
      reasons.push(`写入代际 writeEpoch 非法 (${String(input.writeEpoch)})，已忽略`);
    }
  } else if (isPositiveSafeInteger(safeBase.writeEpoch)) {
    writeEpoch = safeBase.writeEpoch;
  }

  let expectedBaseWriterId: string | undefined = undefined;
  if (input.expectedBaseWriterId !== undefined) {
    if (isNonEmptyString(input.expectedBaseWriterId)) {
      expectedBaseWriterId = input.expectedBaseWriterId.trim();
    } else {
      reasons.push(
        `基线写入方标识 expectedBaseWriterId 非法 (${String(input.expectedBaseWriterId)})，已忽略`,
      );
    }
  }

  let expectedBaseEpoch: number | undefined = undefined;
  if (input.expectedBaseEpoch !== undefined) {
    if (isPositiveSafeInteger(input.expectedBaseEpoch)) {
      expectedBaseEpoch = input.expectedBaseEpoch;
    } else {
      reasons.push(
        `基线写入代际 expectedBaseEpoch 非法 (${String(input.expectedBaseEpoch)})，已忽略`,
      );
    }
  }

  let expectedBaseSequence: number | undefined = undefined;
  if (input.expectedBaseSequence !== undefined) {
    if (isPositiveSafeInteger(input.expectedBaseSequence)) {
      expectedBaseSequence = input.expectedBaseSequence;
    } else {
      reasons.push(
        `基线写入序号 expectedBaseSequence 非法 (${String(input.expectedBaseSequence)})，已忽略`,
      );
    }
  }

  let sourceScaleFactor: number | undefined = undefined;
  if (input.sourceScaleFactor !== undefined) {
    if (isPositiveFiniteNumber(input.sourceScaleFactor)) {
      sourceScaleFactor = input.sourceScaleFactor;
    } else {
      reasons.push(
        `快照来源缩放因子 sourceScaleFactor 非法 (${String(input.sourceScaleFactor)})，已忽略`,
      );
    }
  } else if (isPositiveFiniteNumber(safeBase.sourceScaleFactor)) {
    sourceScaleFactor = safeBase.sourceScaleFactor;
  }

  const finalSnapshot: VersionedLayoutSnapshot = {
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
  if (writerId !== undefined) {
    finalSnapshot.writerId = writerId;
  }
  if (writeEpoch !== undefined) {
    finalSnapshot.writeEpoch = writeEpoch;
  }
  if (expectedBaseWriterId !== undefined) {
    finalSnapshot.expectedBaseWriterId = expectedBaseWriterId;
  }
  if (expectedBaseEpoch !== undefined) {
    finalSnapshot.expectedBaseEpoch = expectedBaseEpoch;
  }
  if (expectedBaseSequence !== undefined) {
    finalSnapshot.expectedBaseSequence = expectedBaseSequence;
  }
  if (sourceScaleFactor !== undefined) {
    finalSnapshot.sourceScaleFactor = sourceScaleFactor;
  }

  return {
    snapshot: finalSnapshot,
    hadInvalidValues: reasons.length > 0,
    reasons,
  };
}

/** 依据仓库与窗口类型构造干净默认布局快照 */
export function createScopedLayoutDefault(
  repoId: string | null,
  windowKind: WindowKind,
): VersionedLayoutSnapshot {
  return sanitizeLayoutSnapshot(
    {
      ...DEFAULT_MAIN_LAYOUT,
      repoId,
      windowKind,
    },
    DEFAULT_MAIN_LAYOUT,
  ).snapshot;
}
