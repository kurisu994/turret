import {
  normalizeCommandError,
  type CommandError,
  type NativeWindowBridge,
  type NativeWindowCloseEvent,
} from '$lib/ipc';

// 原生窗口关闭生命周期防重入、布局落盘与失败恢复控制器（11A P1-06 / 11D P1-07）。

  /** 原生窗口关闭生命周期结果类型（11A P1-06 / 11D P1-07） */
  export type NativeWindowCloseOutcomeKind =
    | 'destroyed'
    | 'closed_fallback'
    | 'passthrough'
    | 'ignored_in_flight'
    | 'aborted'
    | 'failed';

  /** 原生窗口关闭生命周期结构化执行结果 */
  export interface NativeWindowCloseOutcome {
    outcome: NativeWindowCloseOutcomeKind;
    layoutFlushed: boolean;
    error: CommandError | null;
  }

  /** 原生窗口关闭防重入与失败恢复控制器选项（11A P1-06 / 11D P1-07） */
  export interface NativeWindowCloseControllerOptions {
    bridge: Pick<NativeWindowBridge, 'destroy' | 'close'>;
    prepareAndFlushLayout: () => Promise<void>;
    /** 落盘与销毁前异步协调钩子（如等待在途 Clone 取消并确认清理终态）；返回 false 时中止关闭并保持窗口打开 */
    beforeClose?: () => Promise<boolean>;
    onBeforeClose?: () => void;
    onCloseFailed?: (error: CommandError) => void;
    /** 销毁失败时是否尝试调用 close() 回退（默认 true） */
    allowCloseFallback?: boolean;
  }

  /** 原生窗口关闭控制器接口（供 App.svelte 生产运行与回归单测共用） */
  export interface NativeWindowCloseController {
    readonly isClosing: boolean;
    handleCloseRequested(event: NativeWindowCloseEvent): Promise<NativeWindowCloseOutcome>;
    requestProgrammaticClose(forceDestroy: boolean): Promise<NativeWindowCloseOutcome>;
    reset(): void;
  }

  /**
   * 创建原生窗口关闭生命周期控制器（11A P1-06）：
   * - `onCloseRequested` 仅执行布局落盘与必要准备，绝不提前释放或清空 `repoStore` 及仓库广播监听；
   * - 后端仓库资源仅在真正 `WindowEvent::Destroyed` 阶段回收；
   * - 若 `destroy()` / `close()` 失败或关闭被平台中止，安全重置关闭中标志并防止 `close()` 回退造成重入死循环，保证存活窗口保持可用。
   */
  export function createNativeWindowCloseController(
    options: NativeWindowCloseControllerOptions,
  ): NativeWindowCloseController {
    const allowCloseFallback = options.allowCloseFallback ?? true;
    let isClosing = false;
    let pendingFallbackClosePassthrough = false;

    async function flushLayoutSafely(): Promise<boolean> {
      try {
        options.onBeforeClose?.();
        await options.prepareAndFlushLayout();
        return true;
      } catch {
        // 布局落盘异常不阻断关闭尝试，也绝不破坏存活窗口仓库状态
        return false;
      }
    }

    async function executeFallbackClose(
      layoutFlushed: boolean,
      destroyError: CommandError,
    ): Promise<NativeWindowCloseOutcome> {
      if (!allowCloseFallback) {
        isClosing = false;
        pendingFallbackClosePassthrough = false;
        options.onCloseFailed?.(destroyError);
        return {
          outcome: 'failed',
          layoutFlushed,
          error: destroyError,
        };
      }

      pendingFallbackClosePassthrough = true;
      try {
        await options.bridge.close();
        return {
          outcome: 'closed_fallback',
          layoutFlushed,
          error: null,
        };
      } catch (closeErr) {
        const normalizedCloseErr = normalizeCommandError(closeErr);
        options.onCloseFailed?.(normalizedCloseErr);
        return {
          outcome: 'failed',
          layoutFlushed,
          error: normalizedCloseErr,
        };
      } finally {
        pendingFallbackClosePassthrough = false;
        isClosing = false;
      }
    }

    async function handleCloseRequested(
      event: NativeWindowCloseEvent,
    ): Promise<NativeWindowCloseOutcome> {
      // 回退调用 close() 再次触发 onCloseRequested 时放行原生关闭，杜绝重入死循环
      if (pendingFallbackClosePassthrough) {
        pendingFallbackClosePassthrough = false;
        return {
          outcome: 'passthrough',
          layoutFlushed: false,
          error: null,
        };
      }

      if (isClosing) {
        event.preventDefault();
        return {
          outcome: 'ignored_in_flight',
          layoutFlushed: false,
          error: null,
        };
      }

      event.preventDefault();
      isClosing = true;

      if (options.beforeClose !== undefined) {
        let shouldProceed = true;
        try {
          shouldProceed = await options.beforeClose();
        } catch {
          shouldProceed = false;
        }
        if (!shouldProceed) {
          isClosing = false;
          return {
            outcome: 'aborted',
            layoutFlushed: false,
            error: null,
          };
        }
      }

      const layoutFlushed = await flushLayoutSafely();

      try {
        await options.bridge.destroy();
        isClosing = false;
        return {
          outcome: 'destroyed',
          layoutFlushed,
          error: null,
        };
      } catch (destroyErr) {
        return await executeFallbackClose(
          layoutFlushed,
          normalizeCommandError(destroyErr),
        );
      }
    }

    async function requestProgrammaticClose(
      forceDestroy: boolean,
    ): Promise<NativeWindowCloseOutcome> {
      if (isClosing) {
        return {
          outcome: 'ignored_in_flight',
          layoutFlushed: false,
          error: null,
        };
      }

      isClosing = true;

      if (options.beforeClose !== undefined) {
        let shouldProceed = true;
        try {
          shouldProceed = await options.beforeClose();
        } catch {
          shouldProceed = false;
        }
        if (!shouldProceed) {
          isClosing = false;
          return {
            outcome: 'aborted',
            layoutFlushed: false,
            error: null,
          };
        }
      }

      const layoutFlushed = await flushLayoutSafely();

      if (forceDestroy) {
        try {
          await options.bridge.destroy();
          isClosing = false;
          return {
            outcome: 'destroyed',
            layoutFlushed,
            error: null,
          };
        } catch (destroyErr) {
          return await executeFallbackClose(
            layoutFlushed,
            normalizeCommandError(destroyErr),
          );
        }
      }

      pendingFallbackClosePassthrough = true;
      try {
        await options.bridge.close();
        return {
          outcome: 'closed_fallback',
          layoutFlushed,
          error: null,
        };
      } catch (closeErr) {
        const normalizedCloseErr = normalizeCommandError(closeErr);
        options.onCloseFailed?.(normalizedCloseErr);
        return {
          outcome: 'failed',
          layoutFlushed,
          error: normalizedCloseErr,
        };
      } finally {
        pendingFallbackClosePassthrough = false;
        isClosing = false;
      }
    }

    function reset(): void {
      isClosing = false;
      pendingFallbackClosePassthrough = false;
    }

    return {
      get isClosing() {
        return isClosing;
      },
      handleCloseRequested,
      requestProgrammaticClose,
      reset,
    };
  }
