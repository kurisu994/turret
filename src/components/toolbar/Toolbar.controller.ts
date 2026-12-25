import {
  ACTION_CATALOG,
  TAURI_ACTION_EVENT_NAME,
  getActionById,
  normalizeShortcut,
  type ActionRuntimeContext,
} from '$lib/actions';
import {
  listenCurrentWindowIpcEvent,
  normalizeCommandError,
  type CommandError,
  type IpcEventEnvelope,
  type UnlistenFn,
} from '$lib/ipc';
import {
  actionsStore,
  shouldInterceptShortcut,
  type ActionsStore,
  type LocalActionHandler,
} from '$stores/actions.svelte';
import {
  detectKeyboardPlatform,
  formatKeyboardInputShortcut,
  type DeliveredWavesOption,
  type KeyboardEventLike,
  type KeyboardPlatform,
} from '$stores/focus.svelte';
import {
  type ToolbarControllerOptions,
  type ToolbarController,
  DEFAULT_DEDUP_WINDOW_MS,
  type ToolbarActionSource,
  type ToolbarControllerState,
  type ToolbarDispatchOutcome,
  MAX_INVOCATION_TOKENS,
  sanitizeToolbarError,
  TOOLBAR_ACTION_IDS,
  type ToolbarActionEnablement,
  type ToolbarButtonDescriptor,
  type ToolbarDispatchMeta,
  type ToolbarNativeMenuEventOptions,
} from './Toolbar.types';
import {
  evaluateToolbarActionEnablement,
  buildToolbarButtonDescriptors,
  parseNativeMenuActionPayload,
  extractPayloadRepoGeneration,
} from './Toolbar.capability';

/**
 * 创建工具栏同源动作控制器：
 * - 工具栏按钮、快捷键与原生菜单事件全部收口至同一分发器与同一套 actionsStore 处理器；
 * - 结合显式 invocationId 幂等、短窗跨入口防重与在途 in-flight 互斥三重保护，确保单次交互绝不双触发；
 * - 严格按 ACTION_CATALOG 校验焦点作用域、文本输入优先级、是否有仓库与忙碌状态。
 */
export function createToolbarController(
  options: ToolbarControllerOptions = {},
): ToolbarController {
  let linkedActions: ActionsStore = options.actions ?? actionsStore;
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
  let storeBindingActive = options.bindStoreImmediately ?? true;

  const coreHandlers = new Map<string, LocalActionHandler>();
  const wrappedHandlers = new Map<string, LocalActionHandler>();
  const actionsStoreUnregisters = new Map<string, () => void>();
  const inFlightActions = new Set<string>();
  // 一次性同步交接令牌：仅允许 dispatch -> linkedActions.dispatchAction 同步入口消费一次，
  // 绝不覆盖异步 await 周期，防止异步期间外部 dispatchAction 绕过 in-flight 互斥锁。
  const pendingControllerHandoff = new Map<string, symbol>();
  const recentExecutions = new Map<
    string,
    { atMs: number; source: ToolbarActionSource }
  >();
  const seenInvocationTokens = new Set<string>();
  const invocationTokenQueue: string[] = [];
  const dispatchCountByAction = new Map<string, number>();
  const listeners = new Set<(state: ToolbarControllerState) => void>();

  let nativeMenuUnlistens: UnlistenFn[] = [];
  let nativeMenuBound = false;
  let nativeMenuBindingGeneration = 0;
  let lastDispatch: ToolbarDispatchOutcome | null = null;
  let lastError: CommandError | null = null;
  let disposed = false;

  function getContext(override?: Partial<ActionRuntimeContext>): ActionRuntimeContext {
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
    return {
      inFlightActionIds: [...inFlightActions],
      lastDispatch,
      lastError,
      dispatchCountByAction: counts,
      nativeMenuBound,
      disposed,
    };
  }

  function notify(): void {
    const snapshot = buildState();
    for (const listener of [...listeners]) {
      listener(snapshot);
    }
  }

  function recordInvocationToken(token: string): void {
    if (seenInvocationTokens.has(token)) {
      return;
    }
    seenInvocationTokens.add(token);
    invocationTokenQueue.push(token);
    while (invocationTokenQueue.length > MAX_INVOCATION_TOKENS) {
      const evicted = invocationTokenQueue.shift();
      if (evicted !== undefined) {
        seenInvocationTokens.delete(evicted);
      }
    }
  }

  function isDuplicateTrigger(
    actionId: string,
    invocationToken: string | null,
    timestampMs: number,
  ): 'in_flight' | 'deduplicated' | null {
    if (inFlightActions.has(actionId)) {
      return 'in_flight';
    }
    if (invocationToken !== null && seenInvocationTokens.has(invocationToken)) {
      return 'deduplicated';
    }
    if (dedupWindowMs > 0) {
      const recent = recentExecutions.get(actionId);
      if (recent !== undefined && timestampMs - recent.atMs >= 0 && timestampMs - recent.atMs <= dedupWindowMs) {
        return 'deduplicated';
      }
    }
    return null;
  }

  function registerActionHandler(
    actionId: string,
    handler: LocalActionHandler,
  ): () => void {
    if (disposed) {
      return () => {};
    }

    // 替换旧处理器前先注销 actionsStore 中对应条目，避免多份并存
    actionsStoreUnregisters.get(actionId)?.();
    actionsStoreUnregisters.delete(actionId);
    coreHandlers.set(actionId, handler);

    // 注册到 actionsStore 的同源包装器：无论从外部 actionsStore.dispatchAction 直接进入，
    // 还是经本控制器 dispatch 进入，均共用同一去重与 in-flight 保护且仅执行核心业务一次。
    const wrappedForActionsStore: LocalActionHandler = async (ctx) => {
      if (disposed) {
        return;
      }
      const activeHandoff = pendingControllerHandoff.get(actionId);
      if (activeHandoff !== undefined) {
        // 同步入口立刻消费一次性豁免令牌，不再覆盖整个 await 周期
        pendingControllerHandoff.delete(actionId);
        await handler(ctx);
        return;
      }

      const currentMs = now();
      const dup = isDuplicateTrigger(actionId, null, currentMs);
      if (dup !== null) {
        return;
      }

      inFlightActions.add(actionId);
      recentExecutions.set(actionId, { atMs: currentMs, source: 'programmatic' });
      lastError = null;
      notify();

      try {
        await handler(ctx);
        dispatchCountByAction.set(
          actionId,
          (dispatchCountByAction.get(actionId) ?? 0) + 1,
        );
        lastDispatch = {
          actionId,
          source: 'programmatic',
          executed: true,
          deduplicated: false,
        };
      } catch (err) {
        lastError = sanitizeToolbarError(normalizeCommandError(err));
        lastDispatch = {
          actionId,
          source: 'programmatic',
          executed: false,
          deduplicated: false,
          reason: 'handler_error',
          error: lastError,
        };
        throw err;
      } finally {
        inFlightActions.delete(actionId);
        notify();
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

  /** 将本控制器全部已注册处理器绑定到指定 actionsStore，返回幂等解绑函数（供组件挂载/卸载使用） */
  function bindActionsStore(store: ActionsStore): () => void {
    if (disposed) {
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

  if (options.onOpenQuickly) {
    registerActionHandler(TOOLBAR_ACTION_IDS.OPEN_QUICKLY, options.onOpenQuickly);
  }
  if (options.onOpenRepo) {
    registerActionHandler(TOOLBAR_ACTION_IDS.OPEN_REPO, options.onOpenRepo);
  }
  if (options.onRefreshRepo) {
    registerActionHandler(TOOLBAR_ACTION_IDS.REFRESH, options.onRefreshRepo);
  }
  if (options.onFetchRepo) {
    registerActionHandler(TOOLBAR_ACTION_IDS.FETCH, options.onFetchRepo);
  }
  if (options.onPullRepo) {
    registerActionHandler(TOOLBAR_ACTION_IDS.PULL, options.onPullRepo);
  }
  if (options.onPushRepo) {
    registerActionHandler(TOOLBAR_ACTION_IDS.PUSH, options.onPushRepo);
  }
  if (options.onNewBranch) {
    registerActionHandler(TOOLBAR_ACTION_IDS.NEW_BRANCH, options.onNewBranch);
  }
  if (options.onCheckoutBranch) {
    registerActionHandler(
      TOOLBAR_ACTION_IDS.CHECKOUT_BRANCH,
      options.onCheckoutBranch,
    );
  }

  function hasHandler(actionId: string): boolean {
    return coreHandlers.has(actionId) || linkedActions.hasHandler(actionId);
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
        inFlightActionIds: inFlightActions,
        hasHandler: hasHandler(actionId),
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
    return buildToolbarButtonDescriptors(ctx, {
      deliveredWaves: getEffectiveDeliveredWaves(),
      deliveredActionIds: getEffectiveDeliveredActionIds(),
      inFlightActionIds: inFlightActions,
      hasHandler,
      platform: descOpts?.platform ?? defaultPlatform,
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
    const invocationToken =
      meta?.invocationId && meta.invocationId.trim().length > 0
        ? `inv:${actionId}:${meta.invocationId.trim()}`
        : meta?.eventKey && meta.eventKey.trim().length > 0
          ? `evt:${actionId}:${meta.eventKey.trim()}`
          : null;

    // 原生菜单定向窗口标签、活动窗口、跨仓与选择代次前置守卫（10F P0-07）
    if (source === 'native_menu') {
      const targetWindowLabel =
        typeof meta?.targetWindowLabel === 'string' &&
        meta.targetWindowLabel.trim().length > 0
          ? meta.targetWindowLabel.trim()
          : null;
      if (targetWindowLabel !== null) {
        const currentWindowLabel =
          meta?.currentWindowLabel !== undefined
            ? meta.currentWindowLabel
            : options.getWindowLabel
              ? options.getWindowLabel()
              : null;
        if (
          typeof currentWindowLabel === 'string' &&
          currentWindowLabel.trim().length > 0 &&
          currentWindowLabel.trim() !== targetWindowLabel
        ) {
          const windowMismatchOutcome: ToolbarDispatchOutcome = {
            actionId,
            source,
            executed: false,
            deduplicated: false,
            reason: 'window_mismatch',
          };
          lastDispatch = windowMismatchOutcome;
          notify();
          return windowMismatchOutcome;
        }
      }

      const windowActive =
        meta?.isWindowActive ?? (options.isWindowActive ? options.isWindowActive() : true);
      if (!windowActive) {
        const inactiveOutcome: ToolbarDispatchOutcome = {
          actionId,
          source,
          executed: false,
          deduplicated: false,
          reason: 'inactive_window',
        };
        lastDispatch = inactiveOutcome;
        notify();
        return inactiveOutcome;
      }
      if (
        options.getActiveRepoId &&
        meta?.targetRepoId !== undefined &&
        meta.targetRepoId !== null
      ) {
        const currentRepoId = options.getActiveRepoId();
        if (currentRepoId !== meta.targetRepoId) {
          const mismatchOutcome: ToolbarDispatchOutcome = {
            actionId,
            source,
            executed: false,
            deduplicated: false,
            reason: 'repo_mismatch',
          };
          lastDispatch = mismatchOutcome;
          notify();
          return mismatchOutcome;
        }
      }
      const expectedEpoch =
        meta?.expectedSelectionEpoch ?? meta?.expectedGeneration ?? null;
      const currentEpochGetter =
        options.getSelectionEpoch ?? options.getRepoGeneration;
      if (currentEpochGetter !== undefined && expectedEpoch !== null) {
        const currentGen = currentEpochGetter();
        if (currentGen !== expectedEpoch) {
          const staleOutcome: ToolbarDispatchOutcome = {
            actionId,
            source,
            executed: false,
            deduplicated: false,
            reason: 'stale_generation',
          };
          lastDispatch = staleOutcome;
          notify();
          return staleOutcome;
        }
      }
    }

    // 优先执行幂等与短窗防双触发守卫（即使因时间窗或 in-flight 被拦截，也必须立即登记 invocationToken，
    // 彻底杜绝 0ms 键盘 + 10ms 全局菜单(被短窗拦截) + 100ms 专属菜单(同 invocationId) 二次执行）
    const duplicateReason = isDuplicateTrigger(actionId, invocationToken, currentMs);
    if (duplicateReason !== null) {
      if (invocationToken !== null) {
        recordInvocationToken(invocationToken);
      }
      const dedupOutcome: ToolbarDispatchOutcome = {
        actionId,
        source,
        executed: false,
        deduplicated: true,
        reason: duplicateReason,
      };
      lastDispatch = dedupOutcome;
      notify();
      return dedupOutcome;
    }

    const ctx = getContext(meta?.contextOverride);
    const actionDef = getActionById(actionId);
    // 原生菜单栏点击不依赖单面板焦点（非选区动作与 menu.sync 启用规则严格同源），文本输入保护仍由 evaluateTextInputFocusGuard 无条件执行
    const enforceFocusScope =
      source === 'native_menu' &&
      actionDef !== undefined &&
      actionDef.enabledWhen.requiresNonEmptySelection !== true
        ? false
        : true;
    const enablement = applyHostCapabilityGuard(
      actionId,
      evaluateToolbarActionEnablement(actionId, ctx, {
        deliveredWaves: getEffectiveDeliveredWaves(),
        deliveredActionIds: getEffectiveDeliveredActionIds(),
        inFlightActionIds: inFlightActions,
        hasHandler: hasHandler(actionId),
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
      lastDispatch = skippedOutcome;
      notify();
      return skippedOutcome;
    }

    if (invocationToken !== null) {
      recordInvocationToken(invocationToken);
    }
    inFlightActions.add(actionId);
    recentExecutions.set(actionId, { atMs: currentMs, source });
    lastError = null;
    notify();

    try {
      // 当底层 actionsStore 已放行该动作波次且有处理器时，严格委托 actionsStore.dispatchAction 同源分发；
      // 使用一次性同步交接令牌，绝不在 await 期间豁免外部并发分发。
      if (linkedActions.canExecute(actionId, ctx)) {
        const handoffToken = Symbol(`toolbar-handoff:${actionId}`);
        pendingControllerHandoff.set(actionId, handoffToken);
        try {
          const storeResult = await linkedActions.dispatchAction(actionId, ctx);
          if (!storeResult.executed) {
            const failedError = storeResult.error
              ? sanitizeToolbarError(storeResult.error)
              : undefined;
            if (failedError) {
              lastError = failedError;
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
          if (pendingControllerHandoff.get(actionId) === handoffToken) {
            pendingControllerHandoff.delete(actionId);
          }
        }
      } else {
        // 11B 扩展动作（如 view.history / window.bookmarks / repo.amend_toggle / remote.*）及仅改说明 Amend 下的 repo.commit / composer.ai_generate
        // 已通过上方 evaluateToolbarActionEnablement 完整门禁；优先执行控制器核心处理器，否则回退调用 actionsStore 已注册处理器保持同源。
        const coreHandler = coreHandlers.get(actionId);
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
          const handoffToken = Symbol(`toolbar-handoff:${actionId}`);
          pendingControllerHandoff.set(actionId, handoffToken);
          try {
            await storeHandler(ctx);
          } finally {
            if (pendingControllerHandoff.get(actionId) === handoffToken) {
              pendingControllerHandoff.delete(actionId);
            }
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
      lastError = normalized;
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
      inFlightActions.delete(actionId);
      notify();
    }
  }

  async function triggerFromButton(
    actionId: string,
    meta?: ToolbarDispatchMeta,
  ): Promise<ToolbarDispatchOutcome> {
    return await dispatch(actionId, 'toolbar_button', meta);
  }

  async function handleKeyDown(
    event: KeyboardEventLike,
    keyOpts?: {
      platform?: KeyboardPlatform;
      contextOverride?: Partial<ActionRuntimeContext>;
    },
  ): Promise<ToolbarDispatchOutcome | null> {
    if (disposed || event.defaultPrevented === true || event.repeat === true) {
      return null;
    }

    const platform = keyOpts?.platform ?? defaultPlatform ?? detectKeyboardPlatform();
    const pressedShortcut = formatKeyboardInputShortcut(event, platform);
    if (!pressedShortcut) {
      return null;
    }

    const ctx = getContext(keyOpts?.contextOverride);
    const matchedActions = ACTION_CATALOG.filter((action) => {
      const raw =
        platform === 'macos' ? action.macosShortcut : action.windowsShortcut;
      return raw !== null && normalizeShortcut(raw) === pressedShortcut;
    });

    if (matchedActions.length === 0) {
      return null;
    }

    const action =
      matchedActions.find((candidate) => shouldInterceptShortcut(candidate, ctx)) ??
      matchedActions[0];

    // 文本输入焦点下，native_first 与 disabled_in_text_input 均不调用 preventDefault
    if (ctx.isTextInputFocused) {
      if (action.textInputPriority === 'native_first') {
        return {
          actionId: action.id,
          source: 'keyboard',
          executed: false,
          deduplicated: false,
          reason: 'yielded_to_text_input',
        };
      }
      if (action.textInputPriority === 'disabled_in_text_input') {
        return {
          actionId: action.id,
          source: 'keyboard',
          executed: false,
          deduplicated: false,
          reason: 'disabled_in_text_input',
        };
      }
    }

    // 若短窗内刚通过原生菜单或按钮执行过同一动作，阻止 WebView 默认重载/快捷键副作用并记为去重
    const preDup = isDuplicateTrigger(action.id, null, now());
    if (preDup !== null && hasHandler(action.id)) {
      event.preventDefault?.();
      const dedupOutcome: ToolbarDispatchOutcome = {
        actionId: action.id,
        source: 'keyboard',
        executed: false,
        deduplicated: true,
        reason: preDup,
      };
      lastDispatch = dedupOutcome;
      notify();
      return dedupOutcome;
    }

    const enablement = applyHostCapabilityGuard(
      action.id,
      evaluateToolbarActionEnablement(action.id, ctx, {
        deliveredWaves: getEffectiveDeliveredWaves(),
        deliveredActionIds: getEffectiveDeliveredActionIds(),
        inFlightActionIds: inFlightActions,
        hasHandler: hasHandler(action.id),
        enforceFocusScope: true,
        isShortcut: true,
      }),
    );

    // 不可执行或无处理器时绝不拦截浏览器/系统默认行为
    if (!enablement.enabled) {
      return {
        actionId: action.id,
        source: 'keyboard',
        executed: false,
        deduplicated: false,
        reason: enablement.reason ?? 'not_implemented',
      };
    }

    event.preventDefault?.();
    return await dispatch(action.id, 'keyboard', {
      contextOverride: keyOpts?.contextOverride,
      platform,
    });
  }

  async function handleNativeMenuEvent(
    envelope: IpcEventEnvelope<unknown>,
    menuOpts?: ToolbarNativeMenuEventOptions,
  ): Promise<ToolbarDispatchOutcome | null> {
    if (disposed) {
      return null;
    }
    const parsed = parseNativeMenuActionPayload(envelope.eventName, envelope.payload);
    if (!parsed) {
      return null;
    }

    // 1. 窗口标签定向校验：若载荷携带 windowLabel 且与当前窗口标签不符则直接丢弃（10F P0-07）
    const currentWindowLabel =
      menuOpts?.currentWindowLabel !== undefined
        ? menuOpts.currentWindowLabel
        : options.getWindowLabel
          ? options.getWindowLabel()
          : null;
    if (
      parsed.windowLabel !== null &&
      typeof currentWindowLabel === 'string' &&
      currentWindowLabel.trim().length > 0 &&
      parsed.windowLabel !== currentWindowLabel.trim()
    ) {
      const windowMismatchOutcome: ToolbarDispatchOutcome = {
        actionId: parsed.actionId,
        source: 'native_menu',
        executed: false,
        deduplicated: false,
        reason: 'window_mismatch',
      };
      lastDispatch = windowMismatchOutcome;
      notify();
      return windowMismatchOutcome;
    }

    // 2. 活动窗口校验：非活动窗口收到原生菜单事件直接丢弃不串窗
    const windowActive =
      menuOpts?.isWindowActive ??
      (options.isWindowActive ? options.isWindowActive() : true);
    if (!windowActive) {
      const inactiveOutcome: ToolbarDispatchOutcome = {
        actionId: parsed.actionId,
        source: 'native_menu',
        executed: false,
        deduplicated: false,
        reason: 'inactive_window',
      };
      lastDispatch = inactiveOutcome;
      notify();
      return inactiveOutcome;
    }

    // 3. 目标 repoId 校验：优先采用载荷 repoId，其次信封 repoId；不匹配当前活动仓库直接丢弃不串仓
    const targetRepoId =
      parsed.repoId ??
      (typeof envelope.repoId === 'string' && envelope.repoId.trim().length > 0
        ? envelope.repoId.trim()
        : null);
    const hasActiveRepoChecker =
      menuOpts?.activeRepoId !== undefined || options.getActiveRepoId !== undefined;
    if (hasActiveRepoChecker && targetRepoId !== null) {
      const currentRepoId =
        menuOpts?.activeRepoId !== undefined
          ? menuOpts.activeRepoId
          : options.getActiveRepoId
            ? options.getActiveRepoId()
            : null;
      if (currentRepoId !== targetRepoId) {
        const mismatchOutcome: ToolbarDispatchOutcome = {
          actionId: parsed.actionId,
          source: 'native_menu',
          executed: false,
          deduplicated: false,
          reason: 'repo_mismatch',
        };
        lastDispatch = mismatchOutcome;
        notify();
        return mismatchOutcome;
      }
    }

    // 4. 选择代次 selectionEpoch / repoGeneration 校验：事件携带代次与当前代次不符时直接丢弃
    const payloadEpoch =
      parsed.selectionEpoch ??
      extractPayloadRepoGeneration(envelope.payload) ??
      menuOpts?.expectedSelectionEpoch ??
      menuOpts?.expectedGeneration ??
      null;
    const currentEpochGetter =
      options.getSelectionEpoch ?? options.getRepoGeneration;
    if (payloadEpoch !== null && currentEpochGetter !== undefined) {
      const currentGeneration = currentEpochGetter();
      if (currentGeneration !== payloadEpoch) {
        const staleOutcome: ToolbarDispatchOutcome = {
          actionId: parsed.actionId,
          source: 'native_menu',
          executed: false,
          deduplicated: false,
          reason: 'stale_generation',
        };
        lastDispatch = staleOutcome;
        notify();
        return staleOutcome;
      }
    }

    const eventKey =
      parsed.invocationId === null && Number.isFinite(envelope.seq) && envelope.seq > 0
        ? `${envelope.eventName}#${envelope.seq}`
        : null;

    return await dispatch(parsed.actionId, 'native_menu', {
      invocationId: parsed.invocationId,
      eventKey,
      targetWindowLabel: parsed.windowLabel,
      currentWindowLabel,
      targetRepoId,
      expectedSelectionEpoch: payloadEpoch,
      expectedGeneration: payloadEpoch,
      isWindowActive: windowActive,
      contextOverride: menuOpts?.contextOverride,
    });
  }

  function unbindNativeMenuListeners(): void {
    nativeMenuBindingGeneration += 1;
    const toRelease = nativeMenuUnlistens;
    nativeMenuUnlistens = [];
    nativeMenuBound = false;
    for (const unlisten of toRelease) {
      try {
        unlisten();
      } catch {
        // 忽略单项解绑异常
      }
    }
  }

  /**
   * 幂等绑定原生菜单 IPC 监听（全局 `turret:action` 与指定动作的 `action.eventId`）：
   * - 即使后端同时派发全局事件与专属事件，也会经同一控制器去重保证仅触发一次；
   * - 任一监听注册失败时立即回滚并释放已取得的全部 unlisten，杜绝监听泄漏。
   */
  async function bindNativeMenuEvents(
    actionIds: readonly string[] = [
      TOOLBAR_ACTION_IDS.OPEN_QUICKLY,
      TOOLBAR_ACTION_IDS.OPEN_REPO,
      TOOLBAR_ACTION_IDS.REFRESH,
    ],
  ): Promise<() => void> {
    unbindNativeMenuListeners();
    if (disposed) {
      return () => {};
    }

    const generation = nativeMenuBindingGeneration;
    const eventNames = new Set<string>([TAURI_ACTION_EVENT_NAME]);
    for (const id of actionIds) {
      const def = getActionById(id);
      if (def) {
        eventNames.add(def.eventId);
      }
    }

    const acquired: UnlistenFn[] = [];
    const rollbackAcquired = (): void => {
      for (const prev of acquired) {
        try {
          prev();
        } catch {
          // 忽略单次解绑异常，确保后续句柄全部释放
        }
      }
      acquired.length = 0;
    };

    try {
      for (const eventName of eventNames) {
        const unlisten = await subscribeEventFn<unknown>(eventName, (envelope) => {
          if (disposed || generation !== nativeMenuBindingGeneration) {
            return;
          }
          void handleNativeMenuEvent(envelope);
        });

        if (disposed || generation !== nativeMenuBindingGeneration) {
          try {
            unlisten();
          } catch {
            // 忽略单次解绑异常
          }
          rollbackAcquired();
          return () => {};
        }
        acquired.push(unlisten);
      }
    } catch (err) {
      rollbackAcquired();
      if (generation === nativeMenuBindingGeneration) {
        nativeMenuBound = false;
        lastError = sanitizeToolbarError(normalizeCommandError(err));
        notify();
      }
      throw err;
    }

    nativeMenuUnlistens = acquired;
    nativeMenuBound = true;
    notify();

    return () => {
      if (generation === nativeMenuBindingGeneration) {
        unbindNativeMenuListeners();
        notify();
      }
    };
  }

  function clearError(): void {
    if (lastError === null) {
      return;
    }
    lastError = null;
    notify();
  }

  function dispose(): void {
    if (disposed) {
      return;
    }
    disposed = true;
    unbindNativeMenuListeners();
    for (const unregister of actionsStoreUnregisters.values()) {
      unregister();
    }
    actionsStoreUnregisters.clear();
    coreHandlers.clear();
    wrappedHandlers.clear();
    inFlightActions.clear();
    pendingControllerHandoff.clear();
    notify();
    listeners.clear();
  }

  return {
    getState: buildState,
    getContext,
    getDispatchCount(actionId: string): number {
      return dispatchCountByAction.get(actionId) ?? 0;
    },
    isActionInFlight(actionId: string): boolean {
      return inFlightActions.has(actionId);
    },
    hasHandler,
    subscribe(listener: (state: ToolbarControllerState) => void): () => void {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    registerActionHandler,
    bindActionsStore,
    evaluateAction,
    getButtonDescriptors,
    dispatch,
    triggerFromButton,
    handleKeyDown,
    handleNativeMenuEvent,
    bindNativeMenuEvents,
    clearError,
    dispose,
  };
}
