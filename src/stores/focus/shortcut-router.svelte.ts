// 快捷键裁决与分发、在途动作并发互斥守卫及全量菜单可用性评估控制器

import {
  ACTION_CATALOG,
  getActionById,
  type ActionRuntimeContext,
} from '$lib/actions';
import type { ActionsStore, LocalActionHandler } from '$stores/actions.svelte';
import {
  isActionBlockedByInFlight,
  isActionInFlightInEntries,
} from './in-flight';
import { resolveKeyboardAction } from './keyboard';
import { evaluateMenuItemAvailability } from './menu';
import { resolveEffectiveScopeContext } from './scope-utils';
import type {
  ActionCapabilityContext,
  FocusKeyboardDispatchResult,
  InFlightActionSnapshot,
  InternalInFlightEntry,
  KeyboardActionResolution,
  KeyboardEventLike,
  KeyboardInput,
  KeyboardPlatform,
  MenuActionAvailability,
  MenuAvailabilityOptions,
  StoreResolveKeyboardOptions,
} from './types';
import { toWaveSet } from './wave-filter';

/** 快捷键路由与菜单评估控制器所需的最小显式依赖 */
export interface ShortcutRouterDeps {
  linkedActions: ActionsStore;
  defaultPlatform?: KeyboardPlatform;
  hasExplicitStoreWaves: boolean;
  storeDeliveredWaves: ReadonlySet<string>;
  getActiveRepoId: () => string | null;
  getSelectionGeneration: () => number;
  getSelectedFilePaths: () => readonly string[];
  getActionCapabilities: () => ActionCapabilityContext;
  buildActionContext: (
    overrides?: Partial<ActionRuntimeContext>,
  ) => ActionRuntimeContext;
}

/**
 * 创建快捷键路由、统一派发与菜单可用性控制器：
 * - 所有处理器注册与派发严格委托至 `linkedActions`（绝不在 focus store 内私建旁路处理器表）；
 * - 使用按唯一 `Symbol` token 标识的在途互斥表防止写动作重入与并发交叠，跨仓清理后旧异步回调不会误删新仓锁；
 * - 对齐 `ACTION_CATALOG` 与 `actionsStore.canExecute` 输出菜单项实时启用态与禁用原因。
 */
export function createShortcutRouter(deps: ShortcutRouterDeps) {
  const {
    linkedActions,
    defaultPlatform,
    hasExplicitStoreWaves,
    storeDeliveredWaves,
  } = deps;

  let lastKeyboardResolution = $state<KeyboardActionResolution | null>(null);
  let inFlightEntries = $state.raw<readonly InternalInFlightEntry[]>([]);

  const inFlightActions = $derived<readonly InFlightActionSnapshot[]>(
    inFlightEntries.map((entry) => ({
      actionId: entry.actionId,
      repoId: entry.repoId,
      paths: entry.paths,
      generation: entry.generation,
    })),
  );

  /** 委托 actionsStore 注册动作处理器（严禁在 focus store 内私建旁路处理器表） */
  function registerActionHandler(
    actionId: string,
    handler: LocalActionHandler,
  ): () => void {
    return linkedActions.registerHandler(actionId, handler);
  }

  /** 判断指定动作（或指定目标路径）当前是否处于在途执行态 */
  function isActionInFlight(actionId: string, targetPath?: string): boolean {
    return isActionInFlightInEntries(inFlightEntries, actionId, targetPath);
  }

  /** 清空全部在途动作互斥记录（切换/关闭仓库或重置时调用，既有 token 自动失效） */
  function clearInFlight(): void {
    inFlightEntries = [];
  }

  /** 为本次动作执行登记唯一 token 的在途互斥记录 */
  function acquireInFlight(
    actionId: string,
    targetPaths: readonly string[],
  ): InternalInFlightEntry {
    const entry: InternalInFlightEntry = {
      actionId,
      repoId: deps.getActiveRepoId(),
      paths: [...targetPaths],
      generation: deps.getSelectionGeneration(),
      token: Symbol(actionId),
    };
    inFlightEntries = [...inFlightEntries, entry];
    return entry;
  }

  /** 仅按精确 token 释放对应的在途记录，避免跨仓迟到回调误删新仓在途锁 */
  function releaseInFlight(token: symbol): void {
    if (!inFlightEntries.some((entry) => entry.token === token)) {
      return;
    }
    inFlightEntries = inFlightEntries.filter((entry) => entry.token !== token);
  }

  /** 基于当前焦点、仓库上下文与逐动作能力裁决快捷键动作 */
  function resolveKeyboardActionForStore(
    input: KeyboardInput,
    resolveOptions: StoreResolveKeyboardOptions = {},
  ): KeyboardActionResolution {
    const ctx = deps.buildActionContext(resolveOptions.contextOverride);
    const capabilities =
      resolveOptions.capabilities ??
      (ctx.hasRepo ? deps.getActionCapabilities() : undefined);
    const resolution = resolveKeyboardAction(input, ctx, {
      platform: resolveOptions.platform ?? defaultPlatform,
      deliveredWaves: resolveOptions.deliveredWaves ?? storeDeliveredWaves,
      capabilities,
      mapWorkingCopyToFileList: resolveOptions.mapWorkingCopyToFileList,
    });
    lastKeyboardResolution = resolution;
    return resolution;
  }

  /**
   * 裁决并通过统一的 actionsStore 派发键盘动作：
   * - 忽略 defaultPrevented === true 与非幂等写动作的 repeat === true；
   * - 持有 in-flight 互斥守卫，在上一次 toggle/写操作完成前拒绝重入与并发重复派发；
   * - 仅当 actionsStore.canExecute 为 true 时才调用 preventDefault 并委托 actionsStore.dispatchAction。
   */
  async function dispatchKeyboardAction(
    input: KeyboardInput,
    dispatchOptions: StoreResolveKeyboardOptions = {},
  ): Promise<FocusKeyboardDispatchResult> {
    const ctx = deps.buildActionContext(dispatchOptions.contextOverride);
    const resolution = resolveKeyboardActionForStore(input, dispatchOptions);

    if (
      resolution.outcome !== 'execute' ||
      resolution.actionId === null ||
      resolution.action === null
    ) {
      return {
        resolution,
        executed: false,
        handlerInvoked: false,
      };
    }

    const effectiveCtx = resolveEffectiveScopeContext(
      resolution.action,
      ctx,
      dispatchOptions.mapWorkingCopyToFileList ?? false,
    );

    const targetPaths =
      resolution.actionId === 'working_copy.toggle_stage_selected'
        ? deps.getSelectedFilePaths()
        : [];

    if (isActionBlockedByInFlight(inFlightEntries, resolution.actionId, targetPaths)) {
      const blockedResolution: KeyboardActionResolution = {
        ...resolution,
        outcome: 'in_flight',
        shouldPreventDefault: false,
        reason: 'action_in_flight',
      };
      lastKeyboardResolution = blockedResolution;
      return {
        resolution: blockedResolution,
        executed: false,
        handlerInvoked: false,
      };
    }

    // 统一委托 actionsStore.canExecute 核验交付波次与已注册处理器，绝不私建旁路
    if (!linkedActions.canExecute(resolution.actionId, effectiveCtx)) {
      return {
        resolution,
        executed: false,
        handlerInvoked: false,
      };
    }

    const inFlightEntry = acquireInFlight(resolution.actionId, targetPaths);
    if (typeof input !== 'string') {
      input.preventDefault?.();
    }

    try {
      const dispatchResult = await linkedActions.dispatchAction(
        resolution.actionId,
        effectiveCtx,
      );
      return {
        resolution,
        executed: dispatchResult.executed,
        handlerInvoked:
          dispatchResult.executed || dispatchResult.reason === 'handler_error',
        dispatchResult,
      };
    } finally {
      releaseInFlight(inFlightEntry.token);
    }
  }

  /** 键盘事件入口包装 */
  async function handleKeyDown(
    event: KeyboardEventLike,
    dispatchOptions: StoreResolveKeyboardOptions = {},
  ): Promise<FocusKeyboardDispatchResult> {
    return await dispatchKeyboardAction(event, dispatchOptions);
  }

  /** 归一化菜单项评估所需的上下文、能力、交付波次与焦点作用域门禁参数 */
  function resolveMenuEvaluationParams(menuOptions: MenuAvailabilityOptions) {
    const ctx = deps.buildActionContext(menuOptions.context);
    const capabilities =
      menuOptions.capabilities ??
      (ctx.hasRepo ? deps.getActionCapabilities() : undefined);
    const allowedWaves = toWaveSet(menuOptions.deliveredWaves, storeDeliveredWaves);
    const isUsingCustomWaves =
      hasExplicitStoreWaves ||
      (menuOptions.deliveredWaves !== undefined &&
        menuOptions.deliveredWaves !== 'current_baseline');
    const enforceFocusScope = menuOptions.enforceFocusScope ?? true;

    return {
      ctx,
      capabilities,
      allowedWaves,
      isUsingCustomWaves,
      enforceFocusScope,
    };
  }

  /** 遍历 ACTION_CATALOG 输出全量菜单项的实时启用态、选中态与禁用原因 */
  function getMenuAvailability(
    menuOptions: MenuAvailabilityOptions = {},
  ): MenuActionAvailability[] {
    const params = resolveMenuEvaluationParams(menuOptions);
    return ACTION_CATALOG.map((action) =>
      evaluateMenuItemAvailability(
        linkedActions,
        action,
        params.ctx,
        params.capabilities,
        params.allowedWaves,
        params.isUsingCustomWaves,
        params.enforceFocusScope,
      ),
    );
  }

  /** 查询单个动作的菜单可用性 */
  function getActionAvailability(
    actionId: string,
    menuOptions: MenuAvailabilityOptions = {},
  ): MenuActionAvailability | null {
    const action = getActionById(actionId);
    if (!action) {
      return null;
    }
    const params = resolveMenuEvaluationParams(menuOptions);
    return evaluateMenuItemAvailability(
      linkedActions,
      action,
      params.ctx,
      params.capabilities,
      params.allowedWaves,
      params.isUsingCustomWaves,
      params.enforceFocusScope,
    );
  }

  /** 清空快捷键最近裁决记录与全部在途动作状态 */
  function reset(): void {
    inFlightEntries = [];
    lastKeyboardResolution = null;
  }

  return {
    get lastKeyboardResolution() {
      return lastKeyboardResolution;
    },
    get inFlightActions() {
      return inFlightActions;
    },
    registerActionHandler,
    isActionInFlight,
    clearInFlight,
    resolveKeyboardAction: resolveKeyboardActionForStore,
    dispatchKeyboardAction,
    handleKeyDown,
    getMenuAvailability,
    getActionAvailability,
    reset,
  };
}

export type ShortcutRouter = ReturnType<typeof createShortcutRouter>;
