import { getActionById, type ActionRuntimeContext } from '$lib/actions';
import {
  listenCurrentWindowIpcEvent,
  normalizeCommandError,
  type CommandError,
  type IpcEventEnvelope,
} from '$lib/ipc';
import { actionsStore } from '$stores/actions.svelte';
import type {
  DeliveredWavesOption,
  KeyboardEventLike,
  KeyboardPlatform,
} from '$stores/focus.svelte';
import {
  buildToolbarButtonDescriptors,
  evaluateToolbarActionEnablement,
} from './Toolbar.capability';
import {
  createToolbarExecutionGuard,
  normalizeToolbarScopeKey,
} from './Toolbar.dedup';
import {
  createToolbarHandlerRegistry,
  registerInitialToolbarHandlers,
} from './Toolbar.handlers';
import {
  handleToolbarKeyDown,
  type ToolbarKeyboardHost,
} from './Toolbar.keyboard';
import {
  createNativeMenuBindingManager,
  resolveNativeMenuEnvelope,
  validateNativeMenuDispatchMeta,
} from './Toolbar.nativeMenu';
import {
  DEFAULT_DEDUP_WINDOW_MS,
  sanitizeToolbarError,
  type ToolbarActionEnablement,
  type ToolbarActionSource,
  type ToolbarButtonDescriptor,
  type ToolbarController,
  type ToolbarControllerOptions,
  type ToolbarControllerState,
  type ToolbarDispatchMeta,
  type ToolbarDispatchOutcome,
  type ToolbarNativeMenuEventOptions,
} from './Toolbar.types';

/**
 * 创建工具栏同源动作控制器：
 * - 工具栏按钮、快捷键与原生菜单事件全部收口至同一分发器与同一套 actionsStore 处理器；
 * - 结合显式 invocationId 幂等、短窗跨入口防重与在途 in-flight 互斥三重保护，确保单次交互绝不双触发；
 * - 严格按 ACTION_CATALOG 校验焦点作用域、文本输入优先级、是否有仓库与忙碌状态。
 */
export function createToolbarController(
  options: ToolbarControllerOptions = {},
): ToolbarController {
  const getEffectiveDeliveredWaves = (): DeliveredWavesOption | undefined =>
    options.getDeliveredWaves ? options.getDeliveredWaves() : options.deliveredWaves;
  const getEffectiveDeliveredActionIds = ():
    | ReadonlySet<string>
    | readonly string[]
    | undefined =>
    options.getDeliveredActionIds
      ? options.getDeliveredActionIds()
      : options.deliveredActionIds;
  const dedupWindowMs = Math.max(0, options.dedupWindowMs ?? DEFAULT_DEDUP_WINDOW_MS);
  const now = options.now ?? (() => Date.now());
  const defaultPlatform = options.platform;
  const subscribeEventFn = options.subscribeEvent ?? listenCurrentWindowIpcEvent;

  const executionGuard = createToolbarExecutionGuard({ dedupWindowMs });
  const dispatchCountByAction = new Map<string, number>();
  const listeners = new Set<(state: ToolbarControllerState) => void>();

  let lastDispatch: ToolbarDispatchOutcome | null = null;
  let lastError: CommandError | null = null;
  let lastErrorScope: {
    repoId: string | null | undefined;
    generation: number | undefined;
    operationId: string | null;
  } | null = null;
  let dispatchSeq = 0;
  let clearErrorEpoch = 0;
  const latestDispatchSeqByAction = new Map<string, number>();
  let disposed = false;

  interface DispatchExecutionScope {
    actionId: string;
    scopeKey: string;
    repoId: string | null | undefined;
    generation: number | undefined;
    seq: number;
    startClearEpoch: number;
  }

  function getCurrentRepoId(): string | null | undefined {
    return options.getActiveRepoId ? options.getActiveRepoId() : undefined;
  }

  function getCurrentGeneration(): number | undefined {
    const getter = options.getSelectionEpoch ?? options.getRepoGeneration;
    return getter ? getter() : undefined;
  }

  /**
   * 计算指定动作应绑定的防重/在途作用域：
   * - 显式声明不依赖仓库的全局动作（如 repo.open_quickly / file.open_repo）统一返回 null（归入全局作用域）；
   * - 仅当控制器配置了 getActiveRepoId（启用多仓作用域隔离）时，仓库级动作才绑定至当前活跃仓库 ID；
   * - 未配置 getActiveRepoId 的单仓控制器所有入口统一归属全局作用域，避免原生菜单携带 repoId 与键盘/按钮/actionsStore 分裂。
   */
  function resolveActionScopeKey(
    actionId: string,
    explicitRepoId?: string | null,
  ): string | null {
    const actionDef = getActionById(actionId);
    if (actionDef !== undefined && actionDef.enabledWhen.requiresRepo === false) {
      return null;
    }
    if (explicitRepoId !== undefined) {
      if (typeof explicitRepoId === 'string') {
        const trimmed = explicitRepoId.trim();
        if (trimmed.length > 0) {
          return trimmed;
        }
      }
      return null;
    }
    if (options.getActiveRepoId === undefined) {
      return null;
    }
    const candidateRepoId = getCurrentRepoId();
    if (typeof candidateRepoId === 'string') {
      const trimmed = candidateRepoId.trim();
      if (trimmed.length > 0) {
        return trimmed;
      }
    }
    return null;
  }

  /** 读取当前活跃仓库可见的在途动作列表（未配置 getActiveRepoId 时保持单仓全量兼容） */
  function getVisibleInFlightActionIds(): string[] {
    if (options.getActiveRepoId !== undefined) {
      return executionGuard.getInFlightActionIds(getCurrentRepoId() ?? null);
    }
    return executionGuard.getInFlightActionIds();
  }

  function makeScopedSeqKey(scopeKey: string, actionId: string): string {
    return `${scopeKey}::${actionId}`;
  }

  function captureDispatchScope(
    actionId: string,
    rawScopeKey?: string | null,
  ): DispatchExecutionScope {
    dispatchSeq += 1;
    const seq = dispatchSeq;
    const normalizedScope = normalizeToolbarScopeKey(
      rawScopeKey !== undefined ? rawScopeKey : resolveActionScopeKey(actionId),
    );
    latestDispatchSeqByAction.set(makeScopedSeqKey(normalizedScope, actionId), seq);
    return {
      actionId,
      scopeKey: normalizedScope,
      repoId: getCurrentRepoId(),
      generation: getCurrentGeneration(),
      seq,
      startClearEpoch: clearErrorEpoch,
    };
  }

  /**
   * 统一校验异步动作失败回写是否仍归属当前活跃仓库、选择代次与有效操作：
   * 覆盖按钮、快捷键、原生菜单与 actionsStore 直调四类入口，防止旧仓/旧代次迟到失败污染当前通用错误条。
   */
  function canAcceptAsyncError(
    scope: DispatchExecutionScope,
    error: CommandError,
  ): boolean {
    if (disposed) {
      return false;
    }
    if (scope.repoId !== undefined && getCurrentRepoId() !== scope.repoId) {
      return false;
    }
    if (
      scope.generation !== undefined &&
      getCurrentGeneration() !== scope.generation
    ) {
      return false;
    }
    if (scope.startClearEpoch !== clearErrorEpoch) {
      return false;
    }
    if (
      latestDispatchSeqByAction.get(
        makeScopedSeqKey(scope.scopeKey, scope.actionId),
      ) !== scope.seq
    ) {
      return false;
    }
    const rawOpId =
      typeof error.operationId === 'string' && error.operationId.trim().length > 0
        ? error.operationId.trim()
        : null;
    if (
      rawOpId !== null &&
      options.isErrorOperationIdValid !== undefined &&
      !options.isErrorOperationIdValid(scope.actionId, rawOpId)
    ) {
      return false;
    }
    return true;
  }

  function recordScopedError(
    scope: DispatchExecutionScope,
    error: CommandError,
  ): void {
    if (!canAcceptAsyncError(scope, error)) {
      return;
    }
    lastError = error;
    lastErrorScope = {
      repoId: scope.repoId,
      generation: scope.generation,
      operationId: error.operationId ?? null,
    };
  }

  const handlerRegistry = createToolbarHandlerRegistry<DispatchExecutionScope>({
    initialActions: options.actions ?? actionsStore,
    bindStoreImmediately: options.bindStoreImmediately ?? true,
    executionGuard,
    resolveScopeKey: (actionId) => resolveActionScopeKey(actionId),
    isDisposed: () => disposed,
    now,
    onDirectStart: (actionId, scopeKey) => {
      const scope = captureDispatchScope(actionId, scopeKey);
      lastError = null;
      lastErrorScope = null;
      return scope;
    },
    onDirectSuccess: (actionId, outcome) => {
      dispatchCountByAction.set(
        actionId,
        (dispatchCountByAction.get(actionId) ?? 0) + 1,
      );
      lastDispatch = outcome;
    },
    onDirectError: (error, outcome, scope) => {
      recordScopedError(scope, error);
      lastDispatch = outcome;
    },
    onStateChange: () => {
      notify();
    },
  });

  registerInitialToolbarHandlers(handlerRegistry, options);

  const nativeMenuManager = createNativeMenuBindingManager({
    subscribeEvent: subscribeEventFn,
    isDisposed: () => disposed,
    onEnvelope: (envelope) => {
      void handleNativeMenuEvent(envelope);
    },
    onError: (error) => {
      lastError = error;
      lastErrorScope = null;
    },
    onStateChange: () => {
      notify();
    },
  });

  function getContext(override?: Partial<ActionRuntimeContext>): ActionRuntimeContext {
    const linkedActions = handlerRegistry.getLinkedActions();
    const base: ActionRuntimeContext = options.getContext
      ? options.getContext()
      : {
          focusScope: linkedActions.activeFocusScope,
          isTextInputFocused: linkedActions.isTextInputFocused,
          hasRepo: false,
          hasSelection: false,
          hasStagedChanges: false,
          hasUnstagedChanges: false,
          hasActiveOperation: false,
          hasUpstream: false,
          isBusy: false,
        };
    return override ? { ...base, ...override } : base;
  }

  function buildState(): ToolbarControllerState {
    const counts: Record<string, number> = {};
    for (const [id, count] of dispatchCountByAction.entries()) {
      counts[id] = count;
    }
    let visibleLastError = lastError;
    if (visibleLastError !== null && lastErrorScope !== null) {
      const currentRepoId = getCurrentRepoId();
      const currentGen = getCurrentGeneration();
      if (
        (lastErrorScope.repoId !== undefined &&
          currentRepoId !== lastErrorScope.repoId) ||
        (lastErrorScope.generation !== undefined &&
          currentGen !== lastErrorScope.generation)
      ) {
        visibleLastError = null;
      }
    }
    return {
      inFlightActionIds: getVisibleInFlightActionIds(),
      lastDispatch,
      lastError: visibleLastError,
      dispatchCountByAction: counts,
      nativeMenuBound: nativeMenuManager.isBound(),
      disposed,
    };
  }

  function notify(): void {
    const snapshot = buildState();
    for (const listener of [...listeners]) {
      listener(snapshot);
    }
  }

  function recordOutcome(outcome: ToolbarDispatchOutcome): void {
    lastDispatch = outcome;
    notify();
  }

  function applyHostCapabilityGuard(
    actionId: string,
    base: ToolbarActionEnablement,
  ): ToolbarActionEnablement {
    if (
      base.enabled &&
      options.isActionAllowedByHost !== undefined &&
      !options.isActionAllowedByHost(actionId)
    ) {
      return {
        enabled: false,
        implemented: base.implemented,
        reason: 'capability_disabled',
      };
    }
    return base;
  }

  function evaluateAction(
    actionId: string,
    evalOpts?: {
      contextOverride?: Partial<ActionRuntimeContext>;
      enforceFocusScope?: boolean;
      isShortcut?: boolean;
      source?: ToolbarActionSource;
    },
  ): ToolbarActionEnablement {
    const ctx = getContext(evalOpts?.contextOverride);
    return applyHostCapabilityGuard(
      actionId,
      evaluateToolbarActionEnablement(actionId, ctx, {
        deliveredWaves: getEffectiveDeliveredWaves(),
        deliveredActionIds: getEffectiveDeliveredActionIds(),
        inFlightActionIds: new Set(getVisibleInFlightActionIds()),
        hasHandler: handlerRegistry.hasHandler(actionId),
        enforceFocusScope: evalOpts?.enforceFocusScope ?? true,
        isShortcut: evalOpts?.isShortcut ?? false,
        source: evalOpts?.source,
      }),
    );
  }

  function getButtonDescriptors(
    descOpts?: {
      contextOverride?: Partial<ActionRuntimeContext>;
      platform?: KeyboardPlatform;
    },
  ): ToolbarButtonDescriptor[] {
    const ctx = getContext(descOpts?.contextOverride);
    const descriptors = buildToolbarButtonDescriptors(ctx, {
      deliveredWaves: getEffectiveDeliveredWaves(),
      deliveredActionIds: getEffectiveDeliveredActionIds(),
      inFlightActionIds: new Set(getVisibleInFlightActionIds()),
      hasHandler: handlerRegistry.hasHandler,
      platform: descOpts?.platform ?? defaultPlatform,
    });
    if (options.isActionAllowedByHost === undefined) {
      return descriptors;
    }
    return descriptors.map((item) => {
      if (item.enabled && !options.isActionAllowedByHost!(item.actionId)) {
        return {
          ...item,
          enabled: false,
          disabledReason: 'capability_disabled',
          disabledHint: '当前仓库状态下不可执行此操作',
        };
      }
      return item;
    });
  }

  async function dispatch(
    actionId: string,
    source: ToolbarActionSource,
    meta?: ToolbarDispatchMeta,
  ): Promise<ToolbarDispatchOutcome> {
    if (disposed) {
      return {
        actionId,
        source,
        executed: false,
        deduplicated: false,
        reason: 'disposed',
      };
    }

    const currentMs = now();

    // 原生菜单定向窗口标签、活动窗口、跨仓与选择代次前置守卫（10F P0-07）
    if (source === 'native_menu') {
      const guardReason = validateNativeMenuDispatchMeta(meta, options);
      if (guardReason !== null) {
        const rejectedOutcome: ToolbarDispatchOutcome = {
          actionId,
          source,
          executed: false,
          deduplicated: false,
          reason: guardReason,
        };
        recordOutcome(rejectedOutcome);
        return rejectedOutcome;
      }
    }

    const actionScopeKey = resolveActionScopeKey(actionId);
    const invocationToken = executionGuard.buildInvocationToken(
      actionId,
      meta,
      actionScopeKey,
    );

    // 优先执行按仓库作用域隔离的幂等与短窗防双触发守卫（即使因时间窗或 in-flight 被拦截，也必须立即登记 invocationToken）
    const duplicateReason = executionGuard.isDuplicate(
      actionId,
      invocationToken,
      currentMs,
      actionScopeKey,
    );
    if (duplicateReason !== null) {
      if (invocationToken !== null) {
        executionGuard.recordInvocationToken(invocationToken);
      }
      const dedupOutcome: ToolbarDispatchOutcome = {
        actionId,
        source,
        executed: false,
        deduplicated: true,
        reason: duplicateReason,
      };
      recordOutcome(dedupOutcome);
      return dedupOutcome;
    }

    const ctx = getContext(meta?.contextOverride);
    const actionDef = getActionById(actionId);
    // 原生菜单栏点击不依赖单面板焦点（非选区动作与 menu.sync 启用规则严格同源），文本输入保护仍无条件执行
    const enforceFocusScope =
      source === 'native_menu' &&
      actionDef !== undefined &&
      actionDef.enabledWhen.requiresNonEmptySelection !== true
        ? false
        : true;
    const scopedInFlightIds = new Set(getVisibleInFlightActionIds());
    if (executionGuard.isInFlight(actionId, actionScopeKey)) {
      scopedInFlightIds.add(actionId);
    }
    const enablement = applyHostCapabilityGuard(
      actionId,
      evaluateToolbarActionEnablement(actionId, ctx, {
        deliveredWaves: getEffectiveDeliveredWaves(),
        deliveredActionIds: getEffectiveDeliveredActionIds(),
        inFlightActionIds: scopedInFlightIds,
        hasHandler: handlerRegistry.hasHandler(actionId),
        enforceFocusScope,
        source,
        isShortcut: source === 'keyboard',
      }),
    );

    if (!enablement.enabled) {
      const skippedOutcome: ToolbarDispatchOutcome = {
        actionId,
        source,
        executed: false,
        deduplicated: false,
        reason: enablement.reason ?? 'not_implemented',
      };
      recordOutcome(skippedOutcome);
      return skippedOutcome;
    }

    const executionScope = captureDispatchScope(actionId, actionScopeKey);
    executionGuard.markStarted(
      actionId,
      invocationToken,
      currentMs,
      source,
      actionScopeKey,
    );
    lastError = null;
    lastErrorScope = null;
    notify();

    const linkedActions = handlerRegistry.getLinkedActions();
    try {
      // 当底层 actionsStore 已放行该动作波次且有处理器时，直接委托 actionsStore.dispatchAction 同源分发（不引入额外 async 跳数）
      if (linkedActions.canExecute(actionId, ctx)) {
        const handoffToken = executionGuard.beginHandoff(actionId, actionScopeKey);
        try {
          const storeResult = await linkedActions.dispatchAction(actionId, ctx);
          if (!storeResult.executed) {
            const failedError = storeResult.error
              ? sanitizeToolbarError(storeResult.error)
              : undefined;
            if (failedError) {
              recordScopedError(executionScope, failedError);
            }
            const failedOutcome: ToolbarDispatchOutcome = {
              actionId,
              source,
              executed: false,
              deduplicated: false,
              reason:
                storeResult.reason === 'handler_error'
                  ? 'handler_error'
                  : storeResult.reason === 'no_handler'
                    ? 'no_handler'
                    : 'not_implemented',
              error: failedError,
            };
            lastDispatch = failedOutcome;
            return failedOutcome;
          }
        } finally {
          executionGuard.endHandoff(actionId, handoffToken, actionScopeKey);
        }
      } else {
        // 11B 扩展动作及仅改说明 Amend 下的提交/AI 动作优先执行核心处理器，否则回退调用 actionsStore 已注册处理器
        const coreHandler = handlerRegistry.getCoreHandler(actionId);
        if (coreHandler) {
          await coreHandler(ctx);
        } else {
          const storeHandler = linkedActions.getHandler(actionId);
          if (!storeHandler) {
            const noHandlerOutcome: ToolbarDispatchOutcome = {
              actionId,
              source,
              executed: false,
              deduplicated: false,
              reason: 'no_handler',
            };
            lastDispatch = noHandlerOutcome;
            return noHandlerOutcome;
          }
          const handoffToken = executionGuard.beginHandoff(actionId, actionScopeKey);
          try {
            await storeHandler(ctx);
          } finally {
            executionGuard.endHandoff(actionId, handoffToken, actionScopeKey);
          }
        }
      }

      dispatchCountByAction.set(
        actionId,
        (dispatchCountByAction.get(actionId) ?? 0) + 1,
      );
      const okOutcome: ToolbarDispatchOutcome = {
        actionId,
        source,
        executed: true,
        deduplicated: false,
      };
      lastDispatch = okOutcome;
      return okOutcome;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      recordScopedError(executionScope, normalized);
      const errOutcome: ToolbarDispatchOutcome = {
        actionId,
        source,
        executed: false,
        deduplicated: false,
        reason: 'handler_error',
        error: normalized,
      };
      lastDispatch = errOutcome;
      return errOutcome;
    } finally {
      executionGuard.markFinished(actionId, actionScopeKey);
      notify();
    }
  }

  function triggerFromButton(
    actionId: string,
    meta?: ToolbarDispatchMeta,
  ): Promise<ToolbarDispatchOutcome> {
    return dispatch(actionId, 'toolbar_button', meta);
  }

  const keyboardHost: ToolbarKeyboardHost = {
    isDisposed: () => disposed,
    getDefaultPlatform: () => defaultPlatform,
    getContext,
    now,
    hasHandler: handlerRegistry.hasHandler,
    isDuplicateTrigger: (actionId, token, timestampMs) =>
      executionGuard.isDuplicate(
        actionId,
        token,
        timestampMs,
        resolveActionScopeKey(actionId),
      ),
    evaluateShortcutEnablement: (actionId, ctx) =>
      applyHostCapabilityGuard(
        actionId,
        evaluateToolbarActionEnablement(actionId, ctx, {
          deliveredWaves: getEffectiveDeliveredWaves(),
          deliveredActionIds: getEffectiveDeliveredActionIds(),
          inFlightActionIds: new Set(getVisibleInFlightActionIds()),
          hasHandler: handlerRegistry.hasHandler(actionId),
          enforceFocusScope: true,
          isShortcut: true,
        }),
      ),
    recordOutcome,
    dispatchKeyboard: (actionId, meta) => dispatch(actionId, 'keyboard', meta),
  };

  function handleKeyDown(
    event: KeyboardEventLike,
    keyOpts?: {
      platform?: KeyboardPlatform;
      contextOverride?: Partial<ActionRuntimeContext>;
    },
  ): Promise<ToolbarDispatchOutcome | null> {
    return handleToolbarKeyDown(keyboardHost, event, keyOpts);
  }

  function handleNativeMenuEvent(
    envelope: IpcEventEnvelope<unknown>,
    menuOpts?: ToolbarNativeMenuEventOptions,
  ): Promise<ToolbarDispatchOutcome | null> {
    if (disposed) {
      return Promise.resolve(null);
    }
    const resolved = resolveNativeMenuEnvelope(envelope, menuOpts, options);
    if (resolved === null) {
      return Promise.resolve(null);
    }
    if (resolved.kind === 'rejected') {
      recordOutcome(resolved.outcome);
      return Promise.resolve(resolved.outcome);
    }
    return dispatch(resolved.actionId, 'native_menu', resolved.meta);
  }

  function clearError(): void {
    clearErrorEpoch += 1;
    if (lastError === null && lastErrorScope === null) {
      return;
    }
    lastError = null;
    lastErrorScope = null;
    notify();
  }

  function dispose(): void {
    if (disposed) {
      return;
    }
    disposed = true;
    nativeMenuManager.unbind();
    handlerRegistry.clear();
    executionGuard.clearActiveLocks();
    notify();
    listeners.clear();
  }

  return {
    getState: buildState,
    getContext,
    getDispatchCount(actionId: string): number {
      return dispatchCountByAction.get(actionId) ?? 0;
    },
    isActionInFlight: (actionId: string, repoId?: string | null) =>
      executionGuard.isInFlight(actionId, resolveActionScopeKey(actionId, repoId)),
    hasHandler: handlerRegistry.hasHandler,
    subscribe(listener: (state: ToolbarControllerState) => void): () => void {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    registerActionHandler: handlerRegistry.registerActionHandler,
    bindActionsStore: handlerRegistry.bindActionsStore,
    evaluateAction,
    getButtonDescriptors,
    dispatch,
    triggerFromButton,
    handleKeyDown,
    handleNativeMenuEvent,
    isNativeMenuBound: () => nativeMenuManager.isBound(),
    bindNativeMenuEvents: (actionIds?: readonly string[]) =>
      nativeMenuManager.bind(actionIds),
    clearActionDedup(actionId: string): void {
      executionGuard.clearRecentExecution(
        actionId,
        resolveActionScopeKey(actionId),
      );
    },
    clearError,
    dispose,
  };
}
