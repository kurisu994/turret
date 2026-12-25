import type { VerticalSplitterKind } from '$stores/layout.svelte';

// 三栏垂直分隔线跨仓/代次隔离拖动控制器（P0-04）。

  /** 垂直分隔线拖动会话作用域（绑定仓库与选择代次，防跨仓污染） */
  export interface VerticalDragScope {
    repoId: string | null;
    selectionGeneration: number;
  }

  /** 单次垂直分隔线拖动会话完整元数据 */
  export interface VerticalDragSessionMeta extends VerticalDragScope {
    splitter: VerticalSplitterKind;
    pointerId: number;
  }

  /** 垂直分隔线拖动取消原因 */
  export type VerticalDragCancelReason =
    | 'repo_switch'
    | 'blur'
    | 'pointercancel'
    | 'dispose';

  /** 垂直分隔线指针事件最小抽象 */
  export interface VerticalPointerEventLike {
    pointerId: number;
    clientX: number;
    button?: number;
    pointerType?: string;
    preventDefault?: () => void;
  }

  /** 窗口级事件目标最小抽象 */
  export interface VerticalWindowTargetLike {
    addEventListener(type: string, listener: (event: unknown) => void): void;
    removeEventListener(type: string, listener: (event: unknown) => void): void;
  }

  /** 垂直分隔线拖动控制器配置 */
  export interface VerticalSplitterDragControllerOptions {
    getScope: () => VerticalDragScope;
    getViewportWidth: () => number;
    getWindowTarget?: () => VerticalWindowTargetLike | null;
    onActiveSplitterChange?: (splitter: VerticalSplitterKind | null) => void;
    onDragDelta: (
      splitter: VerticalSplitterKind,
      deltaX: number,
      viewportWidth: number,
      session: VerticalDragSessionMeta,
    ) => void;
    onCommit: (session: VerticalDragSessionMeta) => void;
    onCancel?: (
      reason: VerticalDragCancelReason,
      session: VerticalDragSessionMeta,
    ) => void;
  }

  /** 垂直分隔线拖动控制器接口 */
  export interface VerticalSplitterDragController {
    readonly activeSplitter: VerticalSplitterKind | null;
    readonly activeSession: VerticalDragSessionMeta | null;
    start(splitter: VerticalSplitterKind, event: VerticalPointerEventLike): boolean;
    cancel(reason?: VerticalDragCancelReason): void;
    dispose(): void;
  }

  function isVerticalPointerEventPayload(
    value: unknown,
  ): value is VerticalPointerEventLike {
    if (value === null || typeof value !== 'object') {
      return false;
    }
    const pointerId: unknown = Reflect.get(value, 'pointerId');
    const clientX: unknown = Reflect.get(value, 'clientX');
    return (
      typeof pointerId === 'number' &&
      typeof clientX === 'number' &&
      Number.isFinite(clientX)
    );
  }

  function wrapVerticalWindow(win: Window): VerticalWindowTargetLike {
    return {
      addEventListener(type, listener) {
        win.addEventListener(type, listener);
      },
      removeEventListener(type, listener) {
        win.removeEventListener(type, listener);
      },
    };
  }

  /**
   * 创建带跨仓/代次/pointerId 严格隔离的三栏垂直分隔线拖动控制器（P0-04）：
   * - 切仓、窗口 blur、pointercancel 或组件卸载时立即取消会话且绝不提交；
   * - 指针松手提交前二次核对当前作用域匹配，彻底杜绝跨仓拖动污染。
   */
  export function createVerticalSplitterDragController(
    options: VerticalSplitterDragControllerOptions,
  ): VerticalSplitterDragController {
    let activeSession: VerticalDragSessionMeta | null = null;
    let lastClientX = 0;
    let moved = false;
    let detachListeners: (() => void) | null = null;

    function normalizeScope(scope: VerticalDragScope): VerticalDragScope {
      const repoId =
        typeof scope.repoId === 'string' && scope.repoId.trim().length > 0
          ? scope.repoId
          : null;
      const selectionGeneration =
        typeof scope.selectionGeneration === 'number' &&
        Number.isFinite(scope.selectionGeneration)
          ? scope.selectionGeneration
          : 0;
      return { repoId, selectionGeneration };
    }

    function isScopeMatching(session: VerticalDragSessionMeta): boolean {
      const current = normalizeScope(options.getScope());
      return (
        session.repoId === current.repoId &&
        session.selectionGeneration === current.selectionGeneration
      );
    }

    function cleanupListeners(): void {
      if (detachListeners !== null) {
        const detach = detachListeners;
        detachListeners = null;
        detach();
      }
      if (activeSession !== null) {
        activeSession = null;
        options.onActiveSplitterChange?.(null);
      }
    }

    function cancel(reason: VerticalDragCancelReason = 'repo_switch'): void {
      if (activeSession === null) {
        return;
      }
      const cancelled = { ...activeSession };
      moved = false;
      cleanupListeners();
      options.onCancel?.(reason, cancelled);
    }

    function start(
      splitter: VerticalSplitterKind,
      event: VerticalPointerEventLike,
    ): boolean {
      const isMouse = event.pointerType === undefined || event.pointerType === 'mouse';
      if (isMouse && event.button !== undefined && event.button !== 0) {
        return false;
      }
      if (activeSession !== null) {
        cancel('repo_switch');
      }

      event.preventDefault?.();

      const scope = normalizeScope(options.getScope());
      activeSession = {
        splitter,
        repoId: scope.repoId,
        selectionGeneration: scope.selectionGeneration,
        pointerId: event.pointerId,
      };
      lastClientX = event.clientX;
      moved = false;
      options.onActiveSplitterChange?.(splitter);

      const winTarget =
        options.getWindowTarget !== undefined
          ? options.getWindowTarget()
          : typeof window !== 'undefined'
            ? wrapVerticalWindow(window)
            : null;

      if (winTarget !== null) {
        const handleMove = (rawEvent: unknown): void => {
          if (activeSession === null || !isVerticalPointerEventPayload(rawEvent)) {
            return;
          }
          if (rawEvent.pointerId !== activeSession.pointerId) {
            return;
          }
          if (!isScopeMatching(activeSession)) {
            cancel('repo_switch');
            return;
          }
          const deltaX = rawEvent.clientX - lastClientX;
          if (deltaX === 0) {
            return;
          }
          lastClientX = rawEvent.clientX;
          moved = true;
          options.onDragDelta(
            activeSession.splitter,
            deltaX,
            options.getViewportWidth(),
            { ...activeSession },
          );
        };

        const handleUp = (rawEvent: unknown): void => {
          if (activeSession === null || !isVerticalPointerEventPayload(rawEvent)) {
            return;
          }
          if (rawEvent.pointerId !== activeSession.pointerId) {
            return;
          }
          if (!isScopeMatching(activeSession)) {
            cancel('repo_switch');
            return;
          }
          const sessionSnapshot: VerticalDragSessionMeta = { ...activeSession };
          const deltaX = rawEvent.clientX - lastClientX;
          if (deltaX !== 0) {
            lastClientX = rawEvent.clientX;
            moved = true;
            options.onDragDelta(
              sessionSnapshot.splitter,
              deltaX,
              options.getViewportWidth(),
              sessionSnapshot,
            );
          }
          const shouldCommit = moved;
          moved = false;
          cleanupListeners();
          if (shouldCommit && isScopeMatching(sessionSnapshot)) {
            options.onCommit(sessionSnapshot);
          }
        };

        const handleCancel = (rawEvent: unknown): void => {
          if (activeSession === null) {
            return;
          }
          if (
            isVerticalPointerEventPayload(rawEvent) &&
            rawEvent.pointerId !== activeSession.pointerId
          ) {
            return;
          }
          cancel('pointercancel');
        };

        const handleBlur = (): void => {
          if (activeSession === null) {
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
      if (activeSession !== null) {
        cancel('dispose');
      } else {
        cleanupListeners();
      }
    }

    return {
      get activeSplitter() {
        return activeSession?.splitter ?? null;
      },
      get activeSession() {
        return activeSession ? { ...activeSession } : null;
      },
      start,
      cancel,
      dispose,
    };
  }
