<script module lang="ts">
  // Working Copy 上下分割面板纯比例钳位、键盘步进与指针拖拽会话逻辑（供组件与单元测试共用）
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
    getCurrentRatio: () => number;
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

  function clampInterval(value: number, min: number, max: number): number {
    if (value < min) {
      return min;
    }
    if (value > max) {
      return max;
    }
    return value;
  }

  function isPositiveFinite(value: unknown): value is number {
    return typeof value === 'number' && Number.isFinite(value) && value > 0;
  }

  function normalizeDragScope(scope: WorkingCopyDragScope | undefined): WorkingCopyDragScope {
    const rawRepoId = scope?.repoId;
    const repoId =
      typeof rawRepoId === 'string' && rawRepoId.trim().length > 0 ? rawRepoId : null;
    const rawGen = scope?.selectionGeneration;
    const selectionGeneration =
      typeof rawGen === 'number' && Number.isFinite(rawGen) ? rawGen : 0;
    return { repoId, selectionGeneration };
  }

  function isDragScopeMatching(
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

  function wrapBrowserWindow(win: Window): SplitterWindowTargetLike {
    return {
      addEventListener(type, listener) {
        win.addEventListener(type, listener);
      },
      removeEventListener(type, listener) {
        win.removeEventListener(type, listener);
      },
    };
  }

  function isPointerEventPayload(value: unknown): value is SplitterPointerEventLike {
    if (value === null || typeof value !== 'object') {
      return false;
    }
    const pointerId: unknown = Reflect.get(value, 'pointerId');
    const clientY: unknown = Reflect.get(value, 'clientY');
    return (
      typeof pointerId === 'number' &&
      typeof clientY === 'number' &&
      Number.isFinite(clientY)
    );
  }

  /**
   * 创建可复用、绑定仓库/代次/指针作用域且保证监听释放的水平分隔条指针拖拽控制器：
   * - 仅响应主鼠标按键或触控/手写笔；
   * - 每次拖动绑定 `{ repoId, selectionGeneration, pointerId }`，切仓、失焦、pointercancel 或卸载时立即取消且绝不提交跨仓脏写；
   * - 松手提交前二次核对当前作用域匹配，彻底杜绝跨仓拖动污染。
   */
  export function createWorkingCopySplitDragController(
    options: WorkingCopySplitDragControllerOptions,
  ): WorkingCopySplitDragController {
    let dragging = false;
    let activeSession: WorkingCopyDragSessionMeta | null = null;
    let startY = 0;
    let startRatio = DEFAULT_COMPOSER_RATIO;
    let latestRatio = DEFAULT_COMPOSER_RATIO;
    let activeContainerHeight = 0;
    let activeSplitterHeight = 0;
    let moved = false;
    let detachListeners: (() => void) | null = null;

    function readScope(): WorkingCopyDragScope {
      return normalizeDragScope(options.getScope?.());
    }

    function releaseCaptureAndListeners(): void {
      const pointerId = activeSession?.pointerId ?? null;
      activeSession = null;

      if (detachListeners !== null) {
        const detach = detachListeners;
        detachListeners = null;
        detach();
      }

      if (pointerId !== null) {
        const captureEl = options.getCaptureElement?.() ?? null;
        try {
          captureEl?.releasePointerCapture?.(pointerId);
        } catch {
          // 忽略未持有捕获或非 DOM 测试环境抛出的释放异常
        }
      }

      if (dragging) {
        dragging = false;
        options.onDraggingChange?.(false);
      }
    }

    function cancel(reason: WorkingCopyDragCancelReason = 'repo_switch'): void {
      if (!dragging) {
        return;
      }
      const cancelledSession = activeSession ? { ...activeSession } : undefined;
      const initialRatio = startRatio;
      moved = false;
      releaseCaptureAndListeners();
      options.onCancelDrag?.(reason, cancelledSession, initialRatio);
    }

    function finishDrag(finalEvent: SplitterPointerEventLike): void {
      if (!dragging || activeSession === null) {
        return;
      }

      // 松手提交前首次校验作用域：切仓或代次变更则立即取消，绝不污染新仓库
      if (!isDragScopeMatching(activeSession, readScope())) {
        cancel('repo_switch');
        return;
      }

      const sessionSnapshot: WorkingCopyDragSessionMeta = { ...activeSession };

      if (finalEvent.clientY !== startY) {
        moved = true;
        latestRatio = computeComposerRatioFromPointerDelta(
          startRatio,
          finalEvent.clientY - startY,
          activeContainerHeight,
          options.getMinComposerHeight(),
          options.getMinFilesHeight(),
          activeSplitterHeight,
        );
        options.onRatioChange?.(latestRatio, sessionSnapshot);
      }

      const shouldCommit = moved;
      const committed = latestRatio;
      moved = false;
      releaseCaptureAndListeners();

      // 提交持久化前二次校验作用域匹配，防止 onRatioChange 期间发生同步切仓
      if (shouldCommit && isDragScopeMatching(sessionSnapshot, readScope())) {
        options.onCommitRatio?.(committed, sessionSnapshot);
      }
    }

    function start(event: SplitterPointerEventLike): boolean {
      const isMouse = event.pointerType === undefined || event.pointerType === 'mouse';
      if (isMouse && event.button !== undefined && event.button !== 0) {
        return false;
      }

      // 防止重复拖拽残留旧监听
      if (dragging) {
        cancel('repo_switch');
      }

      event.preventDefault?.();

      const containerHeight = options.getContainerHeight();
      const splitterHeight = options.getSplitterHeight?.() ?? 0;
      const minComposerHeight = options.getMinComposerHeight();
      const minFilesHeight = options.getMinFilesHeight();
      const scope = readScope();

      startRatio = clampComposerRatio(
        options.getCurrentRatio(),
        containerHeight,
        minComposerHeight,
        minFilesHeight,
        splitterHeight,
      );
      latestRatio = startRatio;
      startY = event.clientY;
      activeContainerHeight = containerHeight;
      activeSplitterHeight = splitterHeight;
      activeSession = {
        repoId: scope.repoId,
        selectionGeneration: scope.selectionGeneration,
        pointerId: event.pointerId,
      };
      moved = false;
      dragging = true;
      options.onDraggingChange?.(true);

      const captureEl = options.getCaptureElement?.() ?? null;
      try {
        captureEl?.setPointerCapture?.(event.pointerId);
      } catch {
        // 兼容模拟事件或不支持 setPointerCapture 的环境
      }

      const winTarget =
        options.getWindowTarget !== undefined
          ? options.getWindowTarget()
          : typeof window !== 'undefined'
            ? wrapBrowserWindow(window)
            : null;

      if (winTarget !== null) {
        const handleMove = (rawEvent: unknown): void => {
          if (!dragging || activeSession === null || !isPointerEventPayload(rawEvent)) {
            return;
          }
          if (rawEvent.pointerId !== activeSession.pointerId) {
            return;
          }
          if (!isDragScopeMatching(activeSession, readScope())) {
            cancel('repo_switch');
            return;
          }
          if (rawEvent.clientY !== startY) {
            moved = true;
          }
          latestRatio = computeComposerRatioFromPointerDelta(
            startRatio,
            rawEvent.clientY - startY,
            activeContainerHeight,
            options.getMinComposerHeight(),
            options.getMinFilesHeight(),
            activeSplitterHeight,
          );
          options.onRatioChange?.(latestRatio, { ...activeSession });
        };

        const handleUp = (rawEvent: unknown): void => {
          if (!dragging || activeSession === null || !isPointerEventPayload(rawEvent)) {
            return;
          }
          if (rawEvent.pointerId !== activeSession.pointerId) {
            return;
          }
          finishDrag(rawEvent);
        };

        const handleCancel = (rawEvent: unknown): void => {
          if (!dragging || activeSession === null) {
            return;
          }
          if (
            isPointerEventPayload(rawEvent) &&
            rawEvent.pointerId !== activeSession.pointerId
          ) {
            return;
          }
          cancel('pointercancel');
        };

        const handleBlur = (): void => {
          if (!dragging) {
            return;
          }
          cancel('blur');
        };

        winTarget.addEventListener('pointermove', handleMove);
        winTarget.addEventListener('pointerup', handleUp);
        winTarget.addEventListener('pointercancel', handleCancel);
        winTarget.addEventListener('blur', handleBlur);

        detachListeners = () => {
          winTarget.removeEventListener('pointermove', handleMove);
          winTarget.removeEventListener('pointerup', handleUp);
          winTarget.removeEventListener('pointercancel', handleCancel);
          winTarget.removeEventListener('blur', handleBlur);
        };
      }

      return true;
    }

    function dispose(): void {
      if (dragging) {
        cancel('dispose');
      } else {
        releaseCaptureAndListeners();
      }
    }

    return {
      get isDragging() {
        return dragging;
      },
      get activeSession() {
        return activeSession ? { ...activeSession } : null;
      },
      start,
      cancel,
      dispose,
    };
  }
</script>

<script lang="ts">
  // Working Copy 中栏上下可拖拽分割容器（顶部可选状态横幅 + 提交面板 + 水平分隔条 + 变更文件列表）
  import { onDestroy, untrack } from 'svelte';

  let {
    banner,
    files,
    composer,
    splitterGrip,
    ratio = DEFAULT_COMPOSER_RATIO,
    repoId = null,
    selectionGeneration = 0,
    minFilesHeight = DEFAULT_MIN_FILES_HEIGHT,
    minComposerHeight = DEFAULT_MIN_COMPOSER_HEIGHT,
    onRatioChange,
    onCommitRatio,
    onCancelDrag,
    keyboardStep = DEFAULT_KEYBOARD_STEP,
  }: WorkingCopySplitProps = $props();

  let overrideRatio = $state<number | null>(null);
  let isDragging = $state<boolean>(false);
  let splitBodyEl = $state<HTMLDivElement | null>(null);
  let splitterEl = $state<HTMLDivElement | null>(null);
  let measuredBodyHeight = $state<number>(0);
  let measuredSplitterHeight = $state<number>(0);

  let trackedPropRatio: number | undefined = undefined;
  let trackedScopeKey: string | undefined = undefined;

  const resolvedMinFilesHeight = $derived<number>(
    typeof minFilesHeight === 'number' &&
      Number.isFinite(minFilesHeight) &&
      minFilesHeight >= 0
      ? Math.round(minFilesHeight)
      : DEFAULT_MIN_FILES_HEIGHT,
  );

  const resolvedMinComposerHeight = $derived<number>(
    typeof minComposerHeight === 'number' &&
      Number.isFinite(minComposerHeight) &&
      minComposerHeight >= 0
      ? Math.round(minComposerHeight)
      : DEFAULT_MIN_COMPOSER_HEIGHT,
  );

  const currentScope = $derived<WorkingCopyDragScope>(
    normalizeDragScope({ repoId, selectionGeneration }),
  );

  const ratioBounds = $derived<ComposerRatioBounds>(
    resolveComposerRatioBounds(
      measuredBodyHeight,
      resolvedMinComposerHeight,
      resolvedMinFilesHeight,
      measuredSplitterHeight,
    ),
  );

  const isScrollableFallback = $derived<boolean>(ratioBounds.isInsufficientHeight);

  const clampedPropRatio = $derived<number>(
    clampComposerRatio(
      ratio,
      measuredBodyHeight,
      resolvedMinComposerHeight,
      resolvedMinFilesHeight,
      measuredSplitterHeight,
    ),
  );
  const effectiveRatio = $derived<number>(
    clampComposerRatio(
      overrideRatio ?? clampedPropRatio,
      measuredBodyHeight,
      resolvedMinComposerHeight,
      resolvedMinFilesHeight,
      measuredSplitterHeight,
    ),
  );
  const ariaValueNow = $derived<number>(Math.round(effectiveRatio * 100));
  const ariaValueMin = $derived<number>(Math.round(ratioBounds.minRatio * 100));
  const ariaValueMax = $derived<number>(Math.round(ratioBounds.maxRatio * 100));

  const splitBodyStyle = $derived<string>(
    measuredSplitterHeight > 0
      ? `--working-copy-composer-ratio: ${effectiveRatio}; --working-copy-composer-min-height: ${resolvedMinComposerHeight}px; --working-copy-files-min-height: ${resolvedMinFilesHeight}px; --working-copy-splitter-height: ${Math.round(measuredSplitterHeight)}px;`
      : `--working-copy-composer-ratio: ${effectiveRatio}; --working-copy-composer-min-height: ${resolvedMinComposerHeight}px; --working-copy-files-min-height: ${resolvedMinFilesHeight}px;`,
  );

  function readSplitBodyHeight(): number {
    if (splitBodyEl === null) {
      return 0;
    }
    const rect = splitBodyEl.getBoundingClientRect();
    return Number.isFinite(rect.height) && rect.height > 0 ? rect.height : 0;
  }

  function readSplitterHeight(): number {
    if (splitterEl === null) {
      return 0;
    }
    const rect = splitterEl.getBoundingClientRect();
    return Number.isFinite(rect.height) && rect.height > 0 ? rect.height : 0;
  }

  function syncMeasuredHeights(): void {
    measuredBodyHeight = readSplitBodyHeight();
    measuredSplitterHeight = readSplitterHeight();
  }

  // 实时监测容器与分隔条高度，窗口缩小或恢复比例时立即重算钳位并在高度不足时启用滚动退路
  $effect(() => {
    const body = splitBodyEl;
    const splitter = splitterEl;
    if (body === null) {
      return;
    }

    syncMeasuredHeights();

    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(() => {
        syncMeasuredHeights();
      });
      observer.observe(body);
      if (splitter !== null) {
        observer.observe(splitter);
      }
    }

    const handleWindowResize = (): void => {
      syncMeasuredHeights();
    };
    if (typeof window !== 'undefined') {
      window.addEventListener('resize', handleWindowResize);
    }

    return () => {
      observer?.disconnect();
      if (typeof window !== 'undefined') {
        window.removeEventListener('resize', handleWindowResize);
      }
    };
  });

  // 切仓或仓库选择代次变化时立即取消进行中的旧拖动会话并清零本地覆盖比例
  $effect(() => {
    const scope = currentScope;
    const incomingRatio = ratio;
    const nextScopeKey = `${scope.repoId ?? '__none__'}#${scope.selectionGeneration}`;
    untrack(() => {
      if (trackedScopeKey === undefined) {
        trackedScopeKey = nextScopeKey;
        return;
      }
      if (nextScopeKey !== trackedScopeKey) {
        trackedScopeKey = nextScopeKey;
        dragController.cancel('repo_switch');
        overrideRatio = null;
        trackedPropRatio = incomingRatio;
      }
    });
  });

  // 外部受控 ratio 变更（例如切仓恢复或重启还原）且当前不在拖拽中时，立即同步受控值
  $effect(() => {
    const incomingPropRatio = ratio;
    const draggingNow = isDragging;
    untrack(() => {
      if (trackedPropRatio === undefined) {
        trackedPropRatio = incomingPropRatio;
        return;
      }
      if (!draggingNow && incomingPropRatio !== trackedPropRatio) {
        trackedPropRatio = incomingPropRatio;
        overrideRatio = null;
      }
    });
  });

  const dragController = createWorkingCopySplitDragController({
    getCurrentRatio: () => effectiveRatio,
    getContainerHeight: () => readSplitBodyHeight(),
    getSplitterHeight: () => readSplitterHeight(),
    getMinComposerHeight: () => resolvedMinComposerHeight,
    getMinFilesHeight: () => resolvedMinFilesHeight,
    getScope: () => currentScope,
    getCaptureElement: () => splitterEl,
    onDraggingChange: (dragging) => {
      isDragging = dragging;
    },
    onRatioChange: (nextRatio, session) => {
      overrideRatio = nextRatio;
      onRatioChange?.(nextRatio, session);
    },
    onCommitRatio: (finalRatio, session) => {
      overrideRatio = finalRatio;
      onCommitRatio?.(finalRatio, session);
    },
    onCancelDrag: (reason, session, initialRatio) => {
      overrideRatio = null;
      onCancelDrag?.(reason, session, initialRatio);
    },
  });

  function handlePointerDown(event: PointerEvent): void {
    syncMeasuredHeights();
    dragController.start(event);
  }

  function handleKeyDown(event: KeyboardEvent): void {
    syncMeasuredHeights();
    const nextRatio = resolveSplitterKeyRatio(effectiveRatio, event, {
      step: keyboardStep,
      containerHeight: readSplitBodyHeight(),
      splitterHeight: readSplitterHeight(),
      minComposerHeight: resolvedMinComposerHeight,
      minFilesHeight: resolvedMinFilesHeight,
    });
    if (nextRatio === null) {
      return;
    }
    event.preventDefault();
    overrideRatio = nextRatio;
    const session: WorkingCopyDragSessionMeta = {
      ...currentScope,
      pointerId: -1,
    };
    onRatioChange?.(nextRatio, session);
    onCommitRatio?.(nextRatio, session);
  }

  function handleDoubleClick(): void {
    overrideRatio = DEFAULT_COMPOSER_RATIO;
    onRatioChange?.(DEFAULT_COMPOSER_RATIO);
    onCommitRatio?.(DEFAULT_COMPOSER_RATIO);
  }

  onDestroy(() => {
    dragController.dispose();
  });
</script>

<div class="working-copy-split" data-testid="working-copy-split">
  {#if banner}
    <section
      class="working-copy-banner-slot"
      data-testid="working-copy-banner-slot"
      aria-label="仓库状态横幅"
    >
      {@render banner()}
    </section>
  {/if}

  <div
    class={['working-copy-split-body', isScrollableFallback && 'is-scrollable-fallback']}
    data-testid="working-copy-split-body"
    data-scrollable-fallback={isScrollableFallback ? 'true' : 'false'}
    style={splitBodyStyle}
    {@attach (node) => { splitBodyEl = node; return () => { splitBodyEl = null; }; }}
  >
    <section
      class="working-copy-composer-slot"
      data-testid="working-copy-composer-slot"
      data-focus-scope="composer"
      aria-label="提交信息与 AI 生成面板"
    >
      {@render composer()}
    </section>

    <div
      {@attach (node) => { splitterEl = node; return () => { splitterEl = null; }; }}
      class={['working-copy-splitter', isDragging && 'is-dragging']}
      role="separator"
      aria-orientation="horizontal"
      aria-label="调整提交面板与变更文件列表高度比例"
      aria-valuenow={ariaValueNow}
      aria-valuemin={ariaValueMin}
      aria-valuemax={ariaValueMax}
      tabindex={0}
      data-testid="working-copy-splitter"
      onpointerdown={handlePointerDown}
      onkeydown={handleKeyDown}
      ondblclick={handleDoubleClick}
    >
      {@render splitterGrip?.()}
    </div>

    <section
      class="working-copy-files-slot"
      data-testid="working-copy-files-slot"
      data-focus-scope="file_list"
      aria-label="变更文件列表"
    >
      {@render files()}
    </section>
  </div>
</div>

<style>
  .working-copy-split {
    display: flex;
    flex-direction: column;
    height: 100%;
    width: 100%;
    min-height: 0;
    overflow: hidden;
    background: var(--bg-panel);
    color: var(--text-primary);
  }

  .working-copy-banner-slot {
    flex-shrink: 0;
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
  }

  .working-copy-split-body {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  .working-copy-split-body.is-scrollable-fallback {
    overflow-y: auto;
  }

  .working-copy-composer-slot {
    flex: 0 0
      calc(
        (100% - var(--working-copy-splitter-height, var(--splitter-size))) *
          var(--working-copy-composer-ratio)
      );
    min-height: var(--working-copy-composer-min-height, var(--composer-min-height));
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    background: var(--bg-panel);
  }

  .working-copy-split-body.is-scrollable-fallback .working-copy-composer-slot {
    flex: 0 0 var(--working-copy-composer-min-height, var(--composer-min-height));
  }

  .working-copy-splitter {
    position: relative;
    flex-shrink: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    min-height: var(--splitter-size);
    padding: var(--space-half) 0;
    background: var(--bg-surface);
    border-top: var(--space-hairline) solid var(--splitter-color);
    border-bottom: var(--space-hairline) solid var(--splitter-color);
    cursor: row-resize;
    touch-action: none;
    user-select: none;
    -webkit-user-select: none;
    outline: none;
  }

  .working-copy-splitter:hover,
  .working-copy-splitter.is-dragging {
    background: var(--bg-surface-hover);
    border-top-color: var(--accent-primary);
    border-bottom-color: var(--accent-primary);
  }

  .working-copy-splitter:focus-visible {
    box-shadow: var(--focus-ring);
    border-top-color: var(--accent-primary);
    border-bottom-color: var(--accent-primary);
  }

  .working-copy-files-slot {
    flex: 1 1 0%;
    min-height: var(--working-copy-files-min-height, 0);
    display: flex;
    flex-direction: column;
    overflow: hidden;
    background: var(--bg-panel);
  }

  .working-copy-split-body.is-scrollable-fallback .working-copy-files-slot {
    flex: 1 0 var(--working-copy-files-min-height, 0);
    overflow-y: auto;
  }
</style>
