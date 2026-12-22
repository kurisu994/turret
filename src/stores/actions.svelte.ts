// 基于 Svelte 5 Runes 的双端动作分发、处理器强约束、视图互斥与快捷键裁决 Store

import {
  ACTION_CATALOG,
  PRODUCTION_EXTRA_DELIVERED_ACTION_IDS,
  getActionById,
  normalizeShortcut,
  type ActionDefinition,
  type ActionDispatchResult,
  type ActionRuntimeContext,
  type FocusScope,
} from '$lib/actions';
import { normalizeCommandError } from '$lib/ipc';

/** 10P 冻结基线波次集合（保持向后兼容 10P/10B.3 既有契约与单测默认行为） */
export const CURRENT_DELIVERED_WAVES: ReadonlySet<string> = new Set(['10P']);

/** 10F 生产应用已交付开放波次集合（覆盖 10P 至 10F.1 全部生产已实现动作，含 view.toggle_sidebar） */
export const PRODUCTION_DELIVERED_WAVES: ReadonlySet<string> = new Set([
  '10P',
  '10B.3',
  '10C.1',
  '10D.2',
  '10D.4',
  '10E.1',
  '10E.2',
  '10E.3',
  '10F.1',
]);

/** 动作 Store 创建选项（缺省保持 10P 基线以兼容契约单测，生产单例使用 PRODUCTION_DELIVERED_WAVES + 精准已交付动作白名单） */
export interface CreateActionsStoreOptions {
  deliveredWaves?: ReadonlySet<string> | readonly string[];
  deliveredActionIds?: ReadonlySet<string> | readonly string[];
}

/** 互斥主视图动作集合：重复点击已选视图不得取消选中 */
export const EXCLUSIVE_MAIN_VIEW_IDS: ReadonlySet<string> = new Set([
  'view.working_copy',
  'view.history',
  'view.stashes',
]);

/** 互斥 Diff 视图模式动作集合 */
export const EXCLUSIVE_DIFF_MODE_IDS: ReadonlySet<string> = new Set([
  'view.diff_unified',
  'view.diff_split',
]);

/** 判断动作在指定已交付波次集合（及精准动作白名单）中是否已真实实现（缺省按 CURRENT_DELIVERED_WAVES 评估） */
export function isActionImplemented(
  action: ActionDefinition,
  deliveredWaves: ReadonlySet<string> = CURRENT_DELIVERED_WAVES,
  deliveredActionIds?: ReadonlySet<string>,
): boolean {
  if (deliveredWaves.has(action.implementedInWave)) {
    return true;
  }
  if (deliveredActionIds !== undefined) {
    return deliveredActionIds.has(action.id);
  }
  return (
    deliveredWaves === PRODUCTION_DELIVERED_WAVES &&
    PRODUCTION_EXTRA_DELIVERED_ACTION_IDS.has(action.id)
  );
}

/** 判断动作在生产应用已交付波次及精准动作白名单中是否已开放 */
export function isActionDeliveredInProduction(action: ActionDefinition): boolean {
  return isActionImplemented(
    action,
    PRODUCTION_DELIVERED_WAVES,
    PRODUCTION_EXTRA_DELIVERED_ACTION_IDS,
  );
}

/**
 * 判断快捷键是否应由应用拦截处理：
 * 当文本输入控件聚焦时，仅 textInputPriority === 'app_handles' 的动作允许接管，
 * native_first（如 Cmd/Ctrl+Z 文本撤销）与 disabled_in_text_input 均不拦截。
 */
export function shouldInterceptShortcut(
  action: ActionDefinition,
  ctx: ActionRuntimeContext,
): boolean {
  if (ctx.isTextInputFocused && action.textInputPriority !== 'app_handles') {
    return false;
  }

  return (
    action.focusScopes.includes('global') ||
    action.focusScopes.includes(ctx.focusScope) ||
    (ctx.isTextInputFocused && action.focusScopes.includes('text_input'))
  );
}

/** 评估动作在当前运行时上下文中是否处于启用状态（缺省按 CURRENT_DELIVERED_WAVES 评估） */
export function evaluateActionEnablement(
  action: ActionDefinition,
  ctx: ActionRuntimeContext,
  deliveredWaves: ReadonlySet<string> = CURRENT_DELIVERED_WAVES,
  deliveredActionIds?: ReadonlySet<string>,
): boolean {
  if (!isActionImplemented(action, deliveredWaves, deliveredActionIds)) {
    return false;
  }

  const rule = action.enabledWhen;
  if (rule.disabledDuringBusy && ctx.isBusy) {
    return false;
  }
  if (rule.requiresRepo && !ctx.hasRepo) {
    return false;
  }
  if (rule.requiresNonEmptySelection && !ctx.hasSelection) {
    return false;
  }
  if (rule.requiresStagedChanges && !ctx.hasStagedChanges) {
    return false;
  }
  if (rule.requiresUnstagedChanges && !ctx.hasUnstagedChanges) {
    return false;
  }
  if (rule.requiresActiveOperation && !ctx.hasActiveOperation) {
    return false;
  }
  if (rule.requiresUpstream && !ctx.hasUpstream) {
    return false;
  }

  return true;
}

function detectPlatformFamily(): 'macos' | 'windows' {
  if (typeof navigator === 'undefined') {
    return 'macos';
  }
  const source = `${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`;
  return /Mac|iPhone|iPad|iPod/i.test(source) ? 'macos' : 'windows';
}

function formatKeyboardEventShortcut(
  event: KeyboardEvent,
  platform: 'macos' | 'windows',
): string | null {
  const ignoredKeys = new Set(['Meta', 'Control', 'Alt', 'Shift', 'CapsLock']);
  if (ignoredKeys.has(event.key)) {
    return null;
  }

  const parts: string[] = [];
  if (platform === 'macos') {
    if (event.metaKey) {
      parts.push('Cmd');
    }
    if (event.ctrlKey) {
      parts.push('Ctrl');
    }
  } else {
    if (event.ctrlKey) {
      parts.push('Ctrl');
    }
    if (event.metaKey) {
      parts.push('Meta');
    }
  }

  if (event.altKey) {
    parts.push('Alt');
  }
  if (event.shiftKey) {
    parts.push('Shift');
  }

  let keyToken = event.key === ' ' ? 'Space' : event.key;
  // macOS 下按住 Option(Alt) 时 event.key 会被映射为特殊字符（如 ß/∑/¡/Dead），优先从物理键位 code 还原字母与数字
  if (event.altKey && event.code) {
    const keyMatch = /^Key([A-Z])$/.exec(event.code);
    const digitMatch = /^Digit([0-9])$/.exec(event.code);
    if (keyMatch) {
      keyToken = keyMatch[1];
    } else if (digitMatch) {
      keyToken = digitMatch[1];
    }
  }
  parts.push(keyToken);
  return normalizeShortcut(parts.join('+'));
}

export type LocalActionHandler = (ctx: ActionRuntimeContext) => void | Promise<void>;

/** 创建响应式动作管理 Store 实例 */
export function createActionsStore(options?: CreateActionsStoreOptions) {
  const storeDeliveredWaves: ReadonlySet<string> =
    options?.deliveredWaves !== undefined
      ? options.deliveredWaves instanceof Set
        ? options.deliveredWaves
        : new Set(options.deliveredWaves)
      : CURRENT_DELIVERED_WAVES;
  const storeDeliveredActionIds: ReadonlySet<string> | undefined =
    options?.deliveredActionIds !== undefined
      ? options.deliveredActionIds instanceof Set
        ? options.deliveredActionIds
        : new Set(options.deliveredActionIds)
      : options?.deliveredWaves === PRODUCTION_DELIVERED_WAVES
        ? PRODUCTION_EXTRA_DELIVERED_ACTION_IDS
        : undefined;

  let activeFocusScope = $state<FocusScope>('working_copy');
  let isTextInputFocused = $state<boolean>(false);
  let checkedActionIds = $state<ReadonlySet<string>>(new Set(['view.working_copy']));
  let lastDispatchedAction = $state<string | null>(null);
  let lastDispatchResult = $state<ActionDispatchResult | null>(null);
  const localHandlers = new Map<string, LocalActionHandler>();

  const defaultContext = $derived<ActionRuntimeContext>({
    focusScope: activeFocusScope,
    isTextInputFocused,
    hasRepo: false,
    hasSelection: false,
    hasStagedChanges: false,
    hasUnstagedChanges: false,
    hasActiveOperation: false,
    hasUpstream: false,
    isBusy: false,
  });

  function setFocusState(scope: FocusScope, textInputFocused: boolean): void {
    activeFocusScope = scope;
    isTextInputFocused = textInputFocused;
  }

  function registerHandler(actionId: string, handler: LocalActionHandler): () => void {
    localHandlers.set(actionId, handler);
    return () => {
      if (localHandlers.get(actionId) === handler) {
        localHandlers.delete(actionId);
      }
    };
  }

  function hasHandler(actionId: string): boolean {
    return localHandlers.has(actionId);
  }

  function getHandler(actionId: string): LocalActionHandler | undefined {
    return localHandlers.get(actionId);
  }

  function getRegisteredActionIds(): readonly string[] {
    return Array.from(localHandlers.keys());
  }

  function canExecute(
    actionId: string,
    ctx: ActionRuntimeContext = defaultContext,
  ): boolean {
    const action = getActionById(actionId);
    if (!action) {
      return false;
    }
    return (
      evaluateActionEnablement(
        action,
        ctx,
        storeDeliveredWaves,
        storeDeliveredActionIds,
      ) && localHandlers.has(action.id)
    );
  }

  function isChecked(actionId: string): boolean {
    return checkedActionIds.has(actionId);
  }

  function setChecked(actionId: string, checked: boolean): void {
    const nextChecked = new Set(checkedActionIds);
    if (checked) {
      if (EXCLUSIVE_MAIN_VIEW_IDS.has(actionId)) {
        for (const viewId of EXCLUSIVE_MAIN_VIEW_IDS) {
          nextChecked.delete(viewId);
        }
      } else if (EXCLUSIVE_DIFF_MODE_IDS.has(actionId)) {
        for (const diffId of EXCLUSIVE_DIFF_MODE_IDS) {
          nextChecked.delete(diffId);
        }
      }
      nextChecked.add(actionId);
    } else {
      nextChecked.delete(actionId);
    }
    checkedActionIds = nextChecked;
  }

  function applyCheckedTransition(action: ActionDefinition): void {
    if (!action.checkable) {
      return;
    }

    const nextChecked = new Set(checkedActionIds);
    if (EXCLUSIVE_MAIN_VIEW_IDS.has(action.id)) {
      for (const viewId of EXCLUSIVE_MAIN_VIEW_IDS) {
        nextChecked.delete(viewId);
      }
      nextChecked.add(action.id);
    } else if (EXCLUSIVE_DIFF_MODE_IDS.has(action.id)) {
      for (const diffId of EXCLUSIVE_DIFF_MODE_IDS) {
        nextChecked.delete(diffId);
      }
      nextChecked.add(action.id);
    } else if (nextChecked.has(action.id)) {
      nextChecked.delete(action.id);
    } else {
      nextChecked.add(action.id);
    }
    checkedActionIds = nextChecked;
  }

  async function dispatchAction(
    actionId: string,
    ctx: ActionRuntimeContext = defaultContext,
  ): Promise<ActionDispatchResult> {
    const action = getActionById(actionId);
    if (!action) {
      const missingResult: ActionDispatchResult = {
        actionId,
        executed: false,
        reason: 'not_found',
        error: {
          code: 'NotImplemented',
          message: `Action "${actionId}" is not registered in ACTION_CATALOG.`,
          retryable: false,
          details: { actionId },
        },
      };
      lastDispatchResult = missingResult;
      return missingResult;
    }

    if (!isActionImplemented(action, storeDeliveredWaves, storeDeliveredActionIds)) {
      const unimplementedResult: ActionDispatchResult = {
        actionId,
        executed: false,
        reason: 'not_implemented',
        error: {
          code: 'NotImplemented',
          message: `Action "${actionId}" is not implemented in current wave (planned: ${action.implementedInWave}).`,
          retryable: false,
          details: {
            actionId,
            plannedWave: action.implementedInWave,
          },
        },
      };
      lastDispatchResult = unimplementedResult;
      return unimplementedResult;
    }

    if (
      !evaluateActionEnablement(
        action,
        ctx,
        storeDeliveredWaves,
        storeDeliveredActionIds,
      )
    ) {
      const disabledResult: ActionDispatchResult = {
        actionId,
        executed: false,
        reason: 'disabled',
        error: {
          code: 'InvalidInput',
          message: `Action "${actionId}" is disabled in current context.`,
          retryable: false,
          details: { actionId, focusScope: ctx.focusScope },
        },
      };
      lastDispatchResult = disabledResult;
      return disabledResult;
    }

    const handler = localHandlers.get(action.id);
    if (!handler) {
      const noHandlerResult: ActionDispatchResult = {
        actionId: action.id,
        executed: false,
        reason: 'no_handler',
        error: {
          code: 'NotImplemented',
          message: `Action "${action.id}" has no registered handler.`,
          retryable: false,
          details: { actionId: action.id },
        },
      };
      lastDispatchResult = noHandlerResult;
      return noHandlerResult;
    }

    try {
      await handler(ctx);
    } catch (err) {
      const handlerErrorResult: ActionDispatchResult = {
        actionId: action.id,
        executed: false,
        reason: 'handler_error',
        error: normalizeCommandError(err),
      };
      lastDispatchResult = handlerErrorResult;
      return handlerErrorResult;
    }

    applyCheckedTransition(action);
    lastDispatchedAction = action.id;
    const okResult: ActionDispatchResult = {
      actionId: action.id,
      executed: true,
    };
    lastDispatchResult = okResult;
    return okResult;
  }

  async function handleKeyDown(
    event: KeyboardEvent,
    ctxOverride?: Partial<ActionRuntimeContext>,
  ): Promise<ActionDispatchResult | null> {
    const platform = detectPlatformFamily();
    const pressedShortcut = formatKeyboardEventShortcut(event, platform);
    if (!pressedShortcut) {
      return null;
    }

    const ctx: ActionRuntimeContext = {
      ...defaultContext,
      ...ctxOverride,
    };

    for (const action of ACTION_CATALOG) {
      const rawShortcut =
        platform === 'macos' ? action.macosShortcut : action.windowsShortcut;
      if (!rawShortcut) {
        continue;
      }

      if (normalizeShortcut(rawShortcut) !== pressedShortcut) {
        continue;
      }

      if (!shouldInterceptShortcut(action, ctx)) {
        return {
          actionId: action.id,
          executed: false,
          reason: 'yielded_to_text_input',
        };
      }

      if (
        !evaluateActionEnablement(
          action,
          ctx,
          storeDeliveredWaves,
          storeDeliveredActionIds,
        )
      ) {
        continue;
      }

      // 未注册真实处理器时绝不拦截浏览器或系统默认快捷键行为
      if (!localHandlers.has(action.id)) {
        const skipped: ActionDispatchResult = {
          actionId: action.id,
          executed: false,
          reason: 'no_handler',
        };
        lastDispatchResult = skipped;
        return skipped;
      }

      event.preventDefault();
      return await dispatchAction(action.id, ctx);
    }

    return null;
  }

  return {
    get activeFocusScope() {
      return activeFocusScope;
    },
    get isTextInputFocused() {
      return isTextInputFocused;
    },
    get checkedActionIds() {
      return checkedActionIds;
    },
    get lastDispatchedAction() {
      return lastDispatchedAction;
    },
    get lastDispatchResult() {
      return lastDispatchResult;
    },
    setFocusState,
    registerHandler,
    hasHandler,
    getHandler,
    getRegisteredActionIds,
    canExecute,
    isChecked,
    setChecked,
    dispatchAction,
    handleKeyDown,
  };
}

export type ActionsStore = ReturnType<typeof createActionsStore>;

/** 全局动作管理 Store 单例（生产入口默认开放已交付动作波次及 11A 精准白名单动作） */
export const actionsStore: ActionsStore = createActionsStore({
  deliveredWaves: PRODUCTION_DELIVERED_WAVES,
  deliveredActionIds: PRODUCTION_EXTRA_DELIVERED_ACTION_IDS,
});

/** 生产主壳 Diff 展示模式 */
export type ProductionDiffViewMode = 'unified' | 'split';

/** 生产主壳可观测 UI 状态快照（供真实生产动作与 a14 验收测试共用） */
export interface ProductionShellUiStateSnapshot {
  activeView: 'working_copy';
  diffViewMode: ProductionDiffViewMode;
  ignoreWhitespace: boolean;
  sidebarVisible: boolean;
  settingsOpen: boolean;
  openQuicklyOpen?: boolean;
  shellNotice: string | null;
}

/** 生产主壳状态读写适配器（App.svelte 使用响应式 $state 接入，测试可使用独立状态容器） */
export interface ProductionShellActionState {
  getActiveView(): 'working_copy';
  setActiveView(view: 'working_copy'): void;
  getDiffViewMode(): ProductionDiffViewMode;
  setDiffViewMode(mode: ProductionDiffViewMode): void;
  getIgnoreWhitespace(): boolean;
  setIgnoreWhitespace(next: boolean): void;
  getSidebarVisible(): boolean;
  setSidebarVisible(visible: boolean): void;
  getSettingsOpen(): boolean;
  setSettingsOpen(open: boolean): void;
  getOpenQuicklyOpen?(): boolean;
  setOpenQuicklyOpen?(open: boolean): void;
  getShellNotice(): string | null;
  setShellNotice(notice: string | null): void;
}

/** 生产主壳动作真实副作用回调契约（杜绝任何空处理器） */
export interface ProductionShellActionEffects {
  onStageAll: () => void | Promise<void>;
  onUnstageAll: () => void | Promise<void>;
  onToggleStageSelected: () => void | Promise<void>;
  onCommit: () => void | Promise<void>;
  onOperationContinue: () => void | Promise<void>;
  onOperationSkip: () => void | Promise<void>;
  onOperationAbort: () => void | Promise<void>;
  /** 以下回调在 App.svelte 由 Toolbar/AiControls 或原生窗口桥接绑定，也可于统一入口显式注入 */
  onOpenQuickly?: () => void | Promise<void>;
  onOpenRepo?: () => void | Promise<void>;
  onRefreshRepo?: () => void | Promise<void>;
  onAiGenerate?: () => void | Promise<void>;
  onMinimizeWindow?: () => void | Promise<void>;
  onCloseWindow?: () => void | Promise<void>;
  onQuitApp?: () => void | Promise<void>;
}

/** 生产主壳动作注册句柄 */
export interface ProductionShellActionRegistration {
  readonly registeredActionIds: readonly string[];
  dispose(): void;
}

/** 创建独立可观测的生产主壳状态容器（供测试直接驱动真实生产动作注册链路） */
export function createStandaloneProductionShellState(
  initial?: Partial<ProductionShellUiStateSnapshot>,
): ProductionShellActionState & { snapshot(): ProductionShellUiStateSnapshot } {
  const current: ProductionShellUiStateSnapshot = {
    activeView: initial?.activeView ?? 'working_copy',
    diffViewMode: initial?.diffViewMode ?? 'unified',
    ignoreWhitespace: initial?.ignoreWhitespace ?? false,
    sidebarVisible: initial?.sidebarVisible ?? true,
    settingsOpen: initial?.settingsOpen ?? false,
    openQuicklyOpen: initial?.openQuicklyOpen ?? false,
    shellNotice: initial?.shellNotice ?? null,
  };

  return {
    getActiveView: () => current.activeView,
    setActiveView: (view) => {
      current.activeView = view;
    },
    getDiffViewMode: () => current.diffViewMode,
    setDiffViewMode: (mode) => {
      current.diffViewMode = mode;
    },
    getIgnoreWhitespace: () => current.ignoreWhitespace,
    setIgnoreWhitespace: (next) => {
      current.ignoreWhitespace = next;
    },
    getSidebarVisible: () => current.sidebarVisible,
    setSidebarVisible: (visible) => {
      current.sidebarVisible = visible;
    },
    getSettingsOpen: () => current.settingsOpen,
    setSettingsOpen: (open) => {
      current.settingsOpen = open;
    },
    getOpenQuicklyOpen: () => current.openQuicklyOpen === true,
    setOpenQuicklyOpen: (open) => {
      current.openQuicklyOpen = open;
    },
    getShellNotice: () => current.shellNotice,
    setShellNotice: (notice) => {
      current.shellNotice = notice;
    },
    snapshot: () => ({ ...current }),
  };
}

/**
 * 生产主壳唯一权威动作注册函数（App.svelte 与 a14 验收测试共同调用，彻底杜绝空处理器与伪绑定）：
 * - 统一接通视图切换、Unified Diff 模式切换、忽略空白、侧边栏显隐、设置面板、工作区暂存/提交与进行中操作 Continue/Skip/Abort；
 * - 同步初始化各 checkable 动作的勾选态，保证菜单勾选态与真实 UI 状态完全一致。
 */
export function registerProductionShellActions(
  store: ActionsStore,
  state: ProductionShellActionState,
  effects: ProductionShellActionEffects,
): ProductionShellActionRegistration {
  const registeredActionIds: string[] = [];
  const unregisters: Array<() => void> = [];

  const bind = (actionId: string, handler: LocalActionHandler): void => {
    registeredActionIds.push(actionId);
    unregisters.push(store.registerHandler(actionId, handler));
  };

  // 初始化所有可勾选动作的初始状态与当前 UI 对齐
  store.setChecked('view.working_copy', state.getActiveView() === 'working_copy');
  store.setChecked('view.diff_unified', state.getDiffViewMode() === 'unified');
  store.setChecked('view.ignore_whitespace', state.getIgnoreWhitespace());
  store.setChecked('view.toggle_sidebar', state.getSidebarVisible());

  bind('view.working_copy', () => {
    state.setActiveView('working_copy');
    state.setShellNotice(null);
  });

  bind('app.about', () => {
    state.setShellNotice(
      'Turret v0.1.0 — Cross-platform Git Client (10F Production Shell)',
    );
  });

  bind('help.documentation', () => {
    state.setShellNotice('Turret Documentation: Refer to docs/PROJECT_SPEC.md');
  });

  bind('app.settings', () => {
    state.setSettingsOpen(!state.getSettingsOpen());
  });

  bind('view.diff_unified', () => {
    state.setDiffViewMode('unified');
    state.setShellNotice(null);
  });

  bind('view.ignore_whitespace', () => {
    state.setIgnoreWhitespace(!state.getIgnoreWhitespace());
  });

  bind('view.toggle_sidebar', () => {
    state.setSidebarVisible(!state.getSidebarVisible());
  });

  bind('working_copy.stage_all', async () => {
    await effects.onStageAll();
  });

  bind('working_copy.unstage_all', async () => {
    await effects.onUnstageAll();
  });

  bind('working_copy.toggle_stage_selected', async () => {
    await effects.onToggleStageSelected();
  });

  bind('repo.commit', async () => {
    await effects.onCommit();
  });

  bind('repo.operation_continue', async () => {
    await effects.onOperationContinue();
  });

  bind('repo.operation_skip', async () => {
    await effects.onOperationSkip();
  });

  bind('repo.operation_abort', async () => {
    await effects.onOperationAbort();
  });

  if (effects.onOpenQuickly !== undefined) {
    const openQuickly = effects.onOpenQuickly;
    bind('repo.open_quickly', async () => {
      await openQuickly();
    });
  } else if (!store.hasHandler('repo.open_quickly')) {
    bind('repo.open_quickly', () => {
      if (
        state.getOpenQuicklyOpen !== undefined &&
        state.setOpenQuicklyOpen !== undefined
      ) {
        state.setOpenQuicklyOpen(!state.getOpenQuicklyOpen());
        return;
      }
      state.setShellNotice('Open Quickly...');
    });
  }

  if (effects.onOpenRepo !== undefined) {
    const openRepo = effects.onOpenRepo;
    bind('file.open_repo', async () => {
      await openRepo();
    });
  }

  if (effects.onRefreshRepo !== undefined) {
    const refreshRepo = effects.onRefreshRepo;
    bind('repo.refresh', async () => {
      await refreshRepo();
    });
  }

  if (effects.onAiGenerate !== undefined) {
    const aiGenerate = effects.onAiGenerate;
    bind('composer.ai_generate', async () => {
      await aiGenerate();
    });
  }

  if (effects.onMinimizeWindow !== undefined) {
    const minimizeWindow = effects.onMinimizeWindow;
    bind('window.minimize', async () => {
      await minimizeWindow();
    });
  }

  if (effects.onCloseWindow !== undefined) {
    const closeWindow = effects.onCloseWindow;
    bind('file.close_window', async () => {
      await closeWindow();
    });
  }

  if (effects.onQuitApp !== undefined) {
    const quitApp = effects.onQuitApp;
    bind('app.quit', async () => {
      await quitApp();
    });
  }

  return {
    registeredActionIds,
    dispose(): void {
      for (const unregister of unregisters) {
        unregister();
      }
    },
  };
}
