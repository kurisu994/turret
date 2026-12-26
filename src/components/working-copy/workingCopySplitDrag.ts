import {
  DEFAULT_COMPOSER_RATIO,
  RATIO_CHANGE_EPSILON,
  hasEffectiveRatioChanged,
  normalizeDragScope,
  isDragScopeMatching,
  clampComposerRatio,
  computeComposerRatioFromPointerDelta,
} from './workingCopySplitModel';
import type {
  WorkingCopyDragScope,
  WorkingCopyDragSessionMeta,
  WorkingCopyDragCancelReason,
  SplitterPointerEventLike,
  SplitterWindowTargetLike,
  WorkingCopySplitDragControllerOptions,
  WorkingCopySplitDragController,
} from './workingCopySplitModel';

export function wrapBrowserWindow(win: Window): SplitterWindowTargetLike {
  return {
    addEventListener(type, listener) {
      win.addEventListener(type, listener);
    },
    removeEventListener(type, listener) {
      win.removeEventListener(type, listener);
    },
  };
}

export function isPointerEventPayload(value: unknown): value is SplitterPointerEventLike {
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
 * - 松手提交前始终依据最终坐标重算目标比例，并与起始渲染比例比较；无实际位移时仅清理预览并跳过持久化。
 */
export function createWorkingCopySplitDragController(
  options: WorkingCopySplitDragControllerOptions,
): WorkingCopySplitDragController {
  let dragging = false;
  let activeSession: WorkingCopyDragSessionMeta | null = null;
  let startY = 0;
  /** 拖拽开始时的实际渲染比例（受容器最小高度钳位），用于平滑计算位移增量与判定是否有真实变化 */
  let startEffectiveRatio = DEFAULT_COMPOSER_RATIO;
  /** 拖拽开始前的原始持久化比例（未经容器高度钳位），取消拖拽时严格回传此值 */
  let startPersistedRatio = DEFAULT_COMPOSER_RATIO;
  let latestRatio = DEFAULT_COMPOSER_RATIO;
  let activeContainerHeight = 0;
  let activeSplitterHeight = 0;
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
    const initialPersistedRatio = startPersistedRatio;
    releaseCaptureAndListeners();
    options.onCancelDrag?.(reason, cancelledSession, initialPersistedRatio);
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

    // 始终依据松手时的最终 clientY 重新计算目标渲染比例，并与拖拽起始实际渲染比例比较（P2-09）
    const finalRatio = computeComposerRatioFromPointerDelta(
      startEffectiveRatio,
      finalEvent.clientY - startY,
      activeContainerHeight,
      options.getMinComposerHeight(),
      options.getMinFilesHeight(),
      activeSplitterHeight,
    );
    const hasActualRatioChange = hasEffectiveRatioChanged(
      startEffectiveRatio,
      finalRatio,
      RATIO_CHANGE_EPSILON,
    );

    if (
      hasActualRatioChange &&
      hasEffectiveRatioChanged(latestRatio, finalRatio, RATIO_CHANGE_EPSILON)
    ) {
      latestRatio = finalRatio;
      options.onRatioChange?.(finalRatio, sessionSnapshot);
    } else {
      latestRatio = finalRatio;
    }

    releaseCaptureAndListeners();

    // 最终渲染比例与起始渲染比例无实际变化（撞下限、拖回原点或松手坐标回到起点）时，仅清理预览并跳过持久化写入
    if (!hasActualRatioChange) {
      return;
    }

    // 提交持久化前二次校验作用域匹配，防止 onRatioChange 期间发生同步切仓
    if (isDragScopeMatching(sessionSnapshot, readScope())) {
      options.onCommitRatio?.(finalRatio, sessionSnapshot);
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

    const rawPersisted = options.getPersistedRatio
      ? options.getPersistedRatio()
      : options.getCurrentRatio();
    startPersistedRatio =
      typeof rawPersisted === 'number' && Number.isFinite(rawPersisted)
        ? rawPersisted
        : DEFAULT_COMPOSER_RATIO;
    startEffectiveRatio = clampComposerRatio(
      options.getCurrentRatio(),
      containerHeight,
      minComposerHeight,
      minFilesHeight,
      splitterHeight,
    );
    latestRatio = startEffectiveRatio;
    startY = event.clientY;
    activeContainerHeight = containerHeight;
    activeSplitterHeight = splitterHeight;
    activeSession = {
      repoId: scope.repoId,
      selectionGeneration: scope.selectionGeneration,
      pointerId: event.pointerId,
    };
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
        latestRatio = computeComposerRatioFromPointerDelta(
          startEffectiveRatio,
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
