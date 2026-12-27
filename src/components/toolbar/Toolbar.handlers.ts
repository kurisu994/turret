import { normalizeCommandError, type CommandError } from '$lib/ipc';
import type { ActionsStore, LocalActionHandler } from '$stores/actions.svelte';
import type { ToolbarExecutionGuard } from './Toolbar.dedup';
import {
  TOOLBAR_ACTION_IDS,
  sanitizeToolbarError,
  type ToolbarControllerOptions,
  type ToolbarDispatchOutcome,
} from './Toolbar.types';

/** 动作处理器注册表接口（统一管理核心处理器与 actionsStore 同步绑定） */
export interface ToolbarHandlerRegistry {
  registerActionHandler(actionId: string, handler: LocalActionHandler): () => void;
  bindActionsStore(store: ActionsStore): () => void;
  getLinkedActions(): ActionsStore;
  hasHandler(actionId: string): boolean;
  getCoreHandler(actionId: string): LocalActionHandler | undefined;
  clear(): void;
}

/**
 * 创建工具栏同源动作处理器注册表：
 * - 将处理器同时登记在本地核心表与 actionsStore 包装层；
 * - 外部直接调用 actionsStore.dispatchAction 时共用同一防重/互斥守卫；
 * - 本控制器 dispatch 进入时通过一次性同步交接令牌直达核心处理器，不增加额外微任务跳数。
 */
export function createToolbarHandlerRegistry<TScope = unknown>(params: {
  initialActions: ActionsStore;
  bindStoreImmediately: boolean;
  executionGuard: ToolbarExecutionGuard;
  resolveScopeKey?: (actionId: string) => string | null;
  isDisposed(): boolean;
  now(): number;
  onDirectStart(actionId: string, scopeKey: string | null): TScope;
  onDirectSuccess(actionId: string, outcome: ToolbarDispatchOutcome, scope: TScope): void;
  onDirectError(error: CommandError, outcome: ToolbarDispatchOutcome, scope: TScope): void;
  onStateChange(): void;
}): ToolbarHandlerRegistry {
  let linkedActions: ActionsStore = params.initialActions;
  let storeBindingActive = params.bindStoreImmediately;

  const coreHandlers = new Map<string, LocalActionHandler>();
  const wrappedHandlers = new Map<string, LocalActionHandler>();
  const actionsStoreUnregisters = new Map<string, () => void>();

  function registerActionHandler(
    actionId: string,
    handler: LocalActionHandler,
  ): () => void {
    if (params.isDisposed()) {
      return () => {};
    }

    // 替换旧处理器前先注销 actionsStore 中对应条目，避免多份并存
    actionsStoreUnregisters.get(actionId)?.();
    actionsStoreUnregisters.delete(actionId);
    coreHandlers.set(actionId, handler);

    // 注册到 actionsStore 的同源包装器：无论从外部 actionsStore.dispatchAction 直接进入，
    // 还是经本控制器 dispatch 进入，均共用同一按仓库作用域隔离的去重与 in-flight 保护且仅执行核心业务一次。
    const wrappedForActionsStore: LocalActionHandler = async (ctx) => {
      if (params.isDisposed()) {
        return;
      }
      const capturedScopeKey = params.resolveScopeKey
        ? params.resolveScopeKey(actionId)
        : null;
      if (params.executionGuard.consumeHandoff(actionId, capturedScopeKey)) {
        await handler(ctx);
        return;
      }

      const currentMs = params.now();
      const dup = params.executionGuard.isDuplicate(
        actionId,
        null,
        currentMs,
        capturedScopeKey,
      );
      if (dup !== null) {
        return;
      }

      params.executionGuard.markStarted(
        actionId,
        null,
        currentMs,
        'programmatic',
        capturedScopeKey,
      );
      const directScope = params.onDirectStart(actionId, capturedScopeKey);
      params.onStateChange();

      try {
        await handler(ctx);
        params.onDirectSuccess(
          actionId,
          {
            actionId,
            source: 'programmatic',
            executed: true,
            deduplicated: false,
          },
          directScope,
        );
      } catch (err) {
        const sanitized = sanitizeToolbarError(normalizeCommandError(err));
        params.onDirectError(
          sanitized,
          {
            actionId,
            source: 'programmatic',
            executed: false,
            deduplicated: false,
            reason: 'handler_error',
            error: sanitized,
          },
          directScope,
        );
        throw err;
      } finally {
        params.executionGuard.markFinished(actionId, capturedScopeKey);
        params.onStateChange();
      }
    };

    wrappedHandlers.set(actionId, wrappedForActionsStore);
    if (storeBindingActive) {
      const unregisterStore = linkedActions.registerHandler(
        actionId,
        wrappedForActionsStore,
      );
      actionsStoreUnregisters.set(actionId, unregisterStore);
    }

    return () => {
      if (coreHandlers.get(actionId) === handler) {
        coreHandlers.delete(actionId);
        wrappedHandlers.delete(actionId);
        actionsStoreUnregisters.get(actionId)?.();
        actionsStoreUnregisters.delete(actionId);
      }
    };
  }

  /** 将全部已注册处理器绑定到指定 actionsStore，返回幂等解绑函数（供组件挂载/卸载使用） */
  function bindActionsStore(store: ActionsStore): () => void {
    if (params.isDisposed()) {
      return () => {};
    }
    for (const unregister of actionsStoreUnregisters.values()) {
      unregister();
    }
    actionsStoreUnregisters.clear();

    linkedActions = store;
    storeBindingActive = true;

    const localUnregisters: Array<() => void> = [];
    for (const [actionId, wrapped] of wrappedHandlers.entries()) {
      const unreg = store.registerHandler(actionId, wrapped);
      actionsStoreUnregisters.set(actionId, unreg);
      localUnregisters.push(unreg);
    }

    let released = false;
    return () => {
      if (released) {
        return;
      }
      released = true;
      for (const unreg of localUnregisters) {
        unreg();
      }
      if (linkedActions === store) {
        actionsStoreUnregisters.clear();
        storeBindingActive = false;
      }
    };
  }

  function hasHandler(actionId: string): boolean {
    return coreHandlers.has(actionId) || linkedActions.hasHandler(actionId);
  }

  function clear(): void {
    for (const unregister of actionsStoreUnregisters.values()) {
      unregister();
    }
    actionsStoreUnregisters.clear();
    coreHandlers.clear();
    wrappedHandlers.clear();
  }

  return {
    registerActionHandler,
    bindActionsStore,
    getLinkedActions: () => linkedActions,
    hasHandler,
    getCoreHandler: (actionId) => coreHandlers.get(actionId),
    clear,
  };
}

/** 批量注册控制器构造选项中传入的初始动作处理器 */
export function registerInitialToolbarHandlers(
  registry: ToolbarHandlerRegistry,
  options: ToolbarControllerOptions,
): void {
  const entries: ReadonlyArray<readonly [string, LocalActionHandler | undefined]> = [
    [TOOLBAR_ACTION_IDS.OPEN_QUICKLY, options.onOpenQuickly],
    [TOOLBAR_ACTION_IDS.OPEN_REPO, options.onOpenRepo],
    [TOOLBAR_ACTION_IDS.REFRESH, options.onRefreshRepo],
    [TOOLBAR_ACTION_IDS.FETCH, options.onFetchRepo],
    [TOOLBAR_ACTION_IDS.PULL, options.onPullRepo],
    [TOOLBAR_ACTION_IDS.PUSH, options.onPushRepo],
    [TOOLBAR_ACTION_IDS.NEW_BRANCH, options.onNewBranch],
    [TOOLBAR_ACTION_IDS.CHECKOUT_BRANCH, options.onCheckoutBranch],
  ];
  for (const [actionId, handler] of entries) {
    if (handler) {
      registry.registerActionHandler(actionId, handler);
    }
  }
}
