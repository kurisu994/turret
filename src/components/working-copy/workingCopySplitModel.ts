import type { Snippet } from 'svelte';

/** Working Copy 提交面板默认高度占比 */
export const DEFAULT_COMPOSER_RATIO = 0.28;

/** Working Copy 提交面板最小高度占比 */
export const MIN_COMPOSER_RATIO = 0.15;

/** Working Copy 提交面板最大高度占比 */
export const MAX_COMPOSER_RATIO = 0.75;

/** 默认变更文件列表最小逻辑高度（像素） */
export const DEFAULT_MIN_FILES_HEIGHT = 120;

/** 默认提交面板最小逻辑高度（像素） */
export const DEFAULT_MIN_COMPOSER_HEIGHT = 130;

/** 默认键盘微调步长（占总高度比例） */
export const DEFAULT_KEYBOARD_STEP = 0.02;

/** 判定实际渲染比例是否发生真实变化的浮点容差（指针拖拽与键盘微调共用，P2-09 / P2-R4-05） */
export const RATIO_CHANGE_EPSILON = 1e-6;

/** 判断新旧实际渲染比例是否发生超出浮点容差的真实变化 */
export function hasEffectiveRatioChanged(
  previousRatio: number,
  nextRatio: number,
  epsilon: number = RATIO_CHANGE_EPSILON,
): boolean {
  return Math.abs(nextRatio - previousRatio) > epsilon;
}

/** 拖动会话绑定的仓库作用域身份（用于隔离跨仓拖动污染） */
export interface WorkingCopyDragScope {
  repoId: string | null;
  selectionGeneration: number;
}

/** 单次指针拖动会话完整元数据（仓库 + 选择代次 + 指针标识） */
export interface WorkingCopyDragSessionMeta extends WorkingCopyDragScope {
  pointerId: number;
}

/** 拖动会话被取消的原因分类 */
export type WorkingCopyDragCancelReason =
  | 'repo_switch'
  | 'blur'
  | 'pointercancel'
  | 'escape'
  | 'dispose';

/** 基于实测容器高度扣除分隔条后的比例约束边界 */
export interface ComposerRatioBounds {
  minRatio: number;
  maxRatio: number;
  availableHeight: number;
  isInsufficientHeight: boolean;
}

/** WorkingCopySplit 组件属性契约 */
export interface WorkingCopySplitProps {
  banner?: Snippet;
  files: Snippet;
  composer: Snippet;
  splitterGrip?: Snippet;
  ratio?: number;
  repoId?: string | null;
  selectionGeneration?: number;
  minFilesHeight?: number;
  minComposerHeight?: number;
  onRatioChange?: (nextRatio: number, session?: WorkingCopyDragSessionMeta) => void;
  onCommitRatio?: (finalRatio: number, session?: WorkingCopyDragSessionMeta) => void;
  onCancelDrag?: (
    reason: WorkingCopyDragCancelReason,
    session?: WorkingCopyDragSessionMeta,
    startRatio?: number,
  ) => void;
  keyboardStep?: number;
}

/** 指针事件最小抽象（兼容浏览器 PointerEvent 与单测模拟事件） */
export interface SplitterPointerEventLike {
  pointerId: number;
  clientY: number;
  button?: number;
  pointerType?: string;
  preventDefault?: () => void;
}

/** 键盘事件最小抽象（兼容浏览器 KeyboardEvent 与单测模拟事件） */
export interface SplitterKeyEventLike {
  key: string;
  altKey?: boolean;
  ctrlKey?: boolean;
  metaKey?: boolean;
  shiftKey?: boolean;
  defaultPrevented?: boolean;
  preventDefault?: () => void;
}

/** 窗口级事件目标最小抽象（兼容 window 与单测替身） */
export interface SplitterWindowTargetLike {
  addEventListener(type: string, listener: (event: unknown) => void): void;
  removeEventListener(type: string, listener: (event: unknown) => void): void;
}

/** 分隔条元素指针捕获最小抽象 */
export interface SplitterElementCaptureLike {
  setPointerCapture?: (pointerId: number) => void;
  releasePointerCapture?: (pointerId: number) => void;
}

/** 指针拖拽会话控制器配置 */
export interface WorkingCopySplitDragControllerOptions {
  /** 读取当前实际渲染比例（用于基于当前视觉位置平滑计算拖拽位移） */
  getCurrentRatio: () => number;
  /** 读取拖拽前的原始持久化比例（缺省回退 getCurrentRatio；取消拖拽时严格还原此值，避免写回高度钳位值） */
  getPersistedRatio?: () => number;
  getContainerHeight: () => number;
  getSplitterHeight?: () => number;
  getMinComposerHeight: () => number;
  getMinFilesHeight: () => number;
  getScope?: () => WorkingCopyDragScope;
  getWindowTarget?: () => SplitterWindowTargetLike | null;
  getCaptureElement?: () => SplitterElementCaptureLike | null;
  onDraggingChange?: (dragging: boolean) => void;
  onRatioChange?: (nextRatio: number, session?: WorkingCopyDragSessionMeta) => void;
  onCommitRatio?: (finalRatio: number, session?: WorkingCopyDragSessionMeta) => void;
  onCancelDrag?: (
    reason: WorkingCopyDragCancelReason,
    session?: WorkingCopyDragSessionMeta,
    startRatio?: number,
  ) => void;
}

/** 指针拖拽会话控制器接口 */
export interface WorkingCopySplitDragController {
  readonly isDragging: boolean;
  readonly activeSession: WorkingCopyDragSessionMeta | null;
  start(event: SplitterPointerEventLike): boolean;
  cancel(reason?: WorkingCopyDragCancelReason): void;
  dispose(): void;
}

export function clampInterval(value: number, min: number, max: number): number {
  if (value < min) {
    return min;
  }
  if (value > max) {
    return max;
  }
  return value;
}

export function isPositiveFinite(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value) && value > 0;
}

export function normalizeDragScope(scope: WorkingCopyDragScope | undefined): WorkingCopyDragScope {
  const rawRepoId = scope?.repoId;
  const repoId =
    typeof rawRepoId === 'string' && rawRepoId.trim().length > 0 ? rawRepoId : null;
  const rawGen = scope?.selectionGeneration;
  const selectionGeneration =
    typeof rawGen === 'number' && Number.isFinite(rawGen) ? rawGen : 0;
  return { repoId, selectionGeneration };
}

export function isDragScopeMatching(
  session: WorkingCopyDragSessionMeta,
  current: WorkingCopyDragScope,
): boolean {
  return (
    session.repoId === current.repoId &&
    session.selectionGeneration === current.selectionGeneration
  );
}

/**
 * 按实测容器高度（扣除分隔条高度后）与上下最小像素高度约束，计算提交面板合法比例边界：
 * - 未提供容器高度（如 SSR）时回退静态基础区间 [0.15, 0.75]；
 * - 可用高度不足以同时满足两侧最小像素高度时，标记 isInsufficientHeight=true 供外层开启纵向滚动退路。
 */
export function resolveComposerRatioBounds(
  containerHeight?: number,
  minComposerHeight?: number,
  minFilesHeight?: number,
  splitterHeight?: number,
): ComposerRatioBounds {
  if (!isPositiveFinite(containerHeight)) {
    return {
      minRatio: MIN_COMPOSER_RATIO,
      maxRatio: MAX_COMPOSER_RATIO,
      availableHeight: 0,
      isInsufficientHeight: false,
    };
  }

  const safeSplitter = isPositiveFinite(splitterHeight) ? splitterHeight : 0;
  const availableHeight = Math.max(0, containerHeight - safeSplitter);
  const safeMinComposer = isPositiveFinite(minComposerHeight)
    ? minComposerHeight
    : 0;
  const safeMinFiles = isPositiveFinite(minFilesHeight) ? minFilesHeight : 0;
  const totalMin = safeMinComposer + safeMinFiles;
  const isInsufficientHeight = availableHeight <= 0 || availableHeight < totalMin;

  if (availableHeight <= 0) {
    const fallbackWeighted =
      totalMin > 0 ? safeMinComposer / totalMin : DEFAULT_COMPOSER_RATIO;
    const clampedFallback = clampInterval(
      fallbackWeighted,
      MIN_COMPOSER_RATIO,
      MAX_COMPOSER_RATIO,
    );
    return {
      minRatio: clampedFallback,
      maxRatio: clampedFallback,
      availableHeight: 0,
      isInsufficientHeight: true,
    };
  }

  const minByComposer = safeMinComposer / availableHeight;
  const maxByFiles = 1 - safeMinFiles / availableHeight;

  const effectiveMin = Math.max(MIN_COMPOSER_RATIO, minByComposer);
  const effectiveMax = Math.min(MAX_COMPOSER_RATIO, maxByFiles);

  if (effectiveMin > effectiveMax) {
    const fallbackWeighted =
      totalMin > 0 ? safeMinComposer / totalMin : DEFAULT_COMPOSER_RATIO;
    const clampedFallback = clampInterval(
      fallbackWeighted,
      MIN_COMPOSER_RATIO,
      MAX_COMPOSER_RATIO,
    );
    return {
      minRatio: clampedFallback,
      maxRatio: clampedFallback,
      availableHeight,
      isInsufficientHeight: true,
    };
  }

  return {
    minRatio: effectiveMin,
    maxRatio: effectiveMax,
    availableHeight,
    isInsufficientHeight,
  };
}

/**
 * 校验并将提交面板高度比例钳位至安全区间：
 * - 非有限值回退默认比例 0.28；
 * - 基础区间始终受限于 [0.15, 0.75]；
 * - 当提供有效容器高度时，扣除分隔条高度并同时守住 minComposerHeight 与 minFilesHeight。
 */
export function clampComposerRatio(
  ratio: number,
  containerHeight?: number,
  minComposerHeight?: number,
  minFilesHeight?: number,
  splitterHeight?: number,
): number {
  const base =
    typeof ratio === 'number' && Number.isFinite(ratio)
      ? ratio
      : DEFAULT_COMPOSER_RATIO;

  const bounds = resolveComposerRatioBounds(
    containerHeight,
    minComposerHeight,
    minFilesHeight,
    splitterHeight,
  );
  return clampInterval(base, bounds.minRatio, bounds.maxRatio);
}

/** 将比例转换为 ARIA 规范的整数百分比值 */
export function ratioToAriaPercent(
  ratio: number,
  containerHeight?: number,
  minComposerHeight?: number,
  minFilesHeight?: number,
  splitterHeight?: number,
): number {
  return Math.round(
    clampComposerRatio(
      ratio,
      containerHeight,
      minComposerHeight,
      minFilesHeight,
      splitterHeight,
    ) * 100,
  );
}

/** 根据指针垂直位移计算新的提交面板高度比例（向下拖增大提交面板，向上拖减小；扣除分隔条高度后计算） */
export function computeComposerRatioFromPointerDelta(
  startRatio: number,
  deltaY: number,
  containerHeight: number,
  minComposerHeight?: number,
  minFilesHeight?: number,
  splitterHeight?: number,
): number {
  const safeStart = clampComposerRatio(
    startRatio,
    containerHeight,
    minComposerHeight,
    minFilesHeight,
    splitterHeight,
  );
  const bounds = resolveComposerRatioBounds(
    containerHeight,
    minComposerHeight,
    minFilesHeight,
    splitterHeight,
  );
  if (
    !isPositiveFinite(bounds.availableHeight) ||
    typeof deltaY !== 'number' ||
    !Number.isFinite(deltaY)
  ) {
    return safeStart;
  }
  const rawNext = safeStart + deltaY / bounds.availableHeight;
  return clampComposerRatio(
    rawNext,
    containerHeight,
    minComposerHeight,
    minFilesHeight,
    splitterHeight,
  );
}

/**
 * 解析分隔条键盘交互产生的新比例：
 * - ArrowUp：上移分隔条，减小提交面板比例；
 * - ArrowDown：下移分隔条，增大提交面板比例；
 * - Home：调整至最小安全比例；
 * - End：调整至最大安全比例；
 * - 带有 Alt/Ctrl/Meta 修饰键或无关按键时返回 null，不拦截全局快捷键。
 */
export function resolveSplitterKeyRatio(
  currentRatio: number,
  event: SplitterKeyEventLike,
  options?: {
    step?: number;
    containerHeight?: number;
    splitterHeight?: number;
    minComposerHeight?: number;
    minFilesHeight?: number;
  },
): number | null {
  if (
    event.defaultPrevented ||
    event.altKey === true ||
    event.ctrlKey === true ||
    event.metaKey === true
  ) {
    return null;
  }

  const safeStep = isPositiveFinite(options?.step)
    ? options.step
    : DEFAULT_KEYBOARD_STEP;
  const containerHeight = options?.containerHeight;
  const splitterHeight = options?.splitterHeight;
  const minComposerHeight = options?.minComposerHeight;
  const minFilesHeight = options?.minFilesHeight;

  const currentClamped = clampComposerRatio(
    currentRatio,
    containerHeight,
    minComposerHeight,
    minFilesHeight,
    splitterHeight,
  );

  switch (event.key) {
    case 'ArrowUp':
      return clampComposerRatio(
        currentClamped - safeStep,
        containerHeight,
        minComposerHeight,
        minFilesHeight,
        splitterHeight,
      );
    case 'ArrowDown':
      return clampComposerRatio(
        currentClamped + safeStep,
        containerHeight,
        minComposerHeight,
        minFilesHeight,
        splitterHeight,
      );
    case 'Home':
      return clampComposerRatio(
        MIN_COMPOSER_RATIO,
        containerHeight,
        minComposerHeight,
        minFilesHeight,
        splitterHeight,
      );
    case 'End':
      return clampComposerRatio(
        MAX_COMPOSER_RATIO,
        containerHeight,
        minComposerHeight,
        minFilesHeight,
        splitterHeight,
      );
    default:
      return null;
  }
}
