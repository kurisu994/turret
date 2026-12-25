// 三栏焦点归属状态机、文本输入态恢复历史与真实 DOM 聚焦目标注册/销毁管理

import type { FocusScope } from '$lib/actions';
import type { ActionsStore } from '$stores/actions.svelte';
import { isPrimaryPaneScope, mapScopeToPaneIndex } from './scope-utils';
import { PRIMARY_PANE_ORDER } from './types';
import type { FocusablePaneTarget, PrimaryPaneScope } from './types';

/** setScope 附加配置项 */
export interface SetScopeOptions {
  isTextInputFocused?: boolean;
  focusDom?: boolean;
}

/** setTextInputFocused 附加配置项 */
export interface SetTextInputFocusedOptions {
  scope?: FocusScope;
  focusDom?: boolean;
}

/** leaveTextInput 附加配置项 */
export interface LeaveTextInputOptions {
  focusDom?: boolean;
}

/** 焦点归属与三栏目标控制器创建入参 */
export interface PaneFocusControllerOptions {
  linkedActions: ActionsStore;
  initialScope: FocusScope;
}

/**
 * 创建三栏焦点归属状态机与 DOM 聚焦目标控制器：
 * - 维护当前焦点作用域 `activeScope`、文本输入态 `isTextInputFocused` 与上一个非输入恢复点 `lastNonInputScope`；
 * - 每次焦点状态变更实时同步至关联的 `actionsStore`，保证输入框聚焦时原生文本撤销（Cmd/Ctrl+Z）优先；
 * - 管理左/中/右三栏真实 DOM 聚焦目标的注册与幂等注销，支持三栏循环切换与卸载清理。
 */
export function createPaneFocusController(options: PaneFocusControllerOptions) {
  const { linkedActions, initialScope } = options;
  const initialIsTextInput = initialScope === 'text_input';
  const initialLastNonInputScope: FocusScope = initialIsTextInput
    ? 'working_copy'
    : initialScope;

  let activeScope = $state<FocusScope>(initialScope);
  let lastNonInputScope = $state<FocusScope>(initialLastNonInputScope);
  let isTextInputFocused = $state<boolean>(initialIsTextInput);

  const paneTargets = new Map<PrimaryPaneScope, FocusablePaneTarget>();

  // 初始焦点立即同步到关联的 actionsStore（使用非响应式初始常量避免 state_referenced_locally 告警）
  linkedActions.setFocusState(initialScope, initialIsTextInput);

  const activePane = $derived.by<PrimaryPaneScope>(() => {
    const index = mapScopeToPaneIndex(activeScope, lastNonInputScope);
    return index >= 0 ? PRIMARY_PANE_ORDER[index] : 'file_list';
  });

  /** 将当前焦点作用域与文本输入态同步到关联的 actionsStore */
  function syncLinkedActionsFocus(): void {
    linkedActions.setFocusState(activeScope, isTextInputFocused);
  }

  /** 调用已注册主栏位的真实 DOM `.focus()` 方法 */
  function invokePaneDomFocus(pane: PrimaryPaneScope): boolean {
    const target = paneTargets.get(pane);
    if (!target) {
      return false;
    }
    target.focus();
    return true;
  }

  /** 注册三栏真实 DOM 聚焦目标，返回幂等注销函数以供组件卸载销毁时清理 */
  function registerPaneTarget(
    pane: PrimaryPaneScope,
    target: FocusablePaneTarget,
  ): () => void {
    paneTargets.set(pane, target);
    return () => {
      if (paneTargets.get(pane) === target) {
        paneTargets.delete(pane);
      }
    };
  }

  /** 注销指定主栏位的真实 DOM 聚焦目标（传入 target 时仅注销匹配引用） */
  function unregisterPaneTarget(
    pane: PrimaryPaneScope,
    target?: FocusablePaneTarget,
  ): void {
    if (target === undefined || paneTargets.get(pane) === target) {
      paneTargets.delete(pane);
    }
  }

  /** 查询指定主栏位已注册的聚焦目标 */
  function getPaneTarget(pane: PrimaryPaneScope): FocusablePaneTarget | null {
    return paneTargets.get(pane) ?? null;
  }

  /** 设置当前焦点作用域，并同步文本输入态、actionsStore 及按需移动真实 DOM 焦点 */
  function setScope(
    scope: FocusScope,
    scopeOptions?: SetScopeOptions,
  ): void {
    activeScope = scope;
    if (scope !== 'text_input') {
      lastNonInputScope = scope;
    }

    if (scopeOptions?.isTextInputFocused !== undefined) {
      isTextInputFocused = scopeOptions.isTextInputFocused;
    } else if (scope === 'text_input') {
      isTextInputFocused = true;
    } else {
      isTextInputFocused = false;
    }

    syncLinkedActionsFocus();

    if (scopeOptions?.focusDom && !isTextInputFocused && isPrimaryPaneScope(scope)) {
      invokePaneDomFocus(scope);
    }
  }

  /** 显式激活指定主栏位并调用其真实 DOM `.focus()` */
  function focusPane(pane: PrimaryPaneScope): PrimaryPaneScope {
    setScope(pane, { isTextInputFocused: false, focusDom: true });
    return pane;
  }

  /** 切换文本输入框聚焦态，退出输入态时若当前为 text_input 自动恢复上一个非输入作用域 */
  function setTextInputFocused(
    focused: boolean,
    focusOptions?: SetTextInputFocusedOptions,
  ): void {
    if (focusOptions?.scope !== undefined) {
      activeScope = focusOptions.scope;
      if (focusOptions.scope !== 'text_input') {
        lastNonInputScope = focusOptions.scope;
      }
    } else if (!focused && activeScope === 'text_input') {
      activeScope = lastNonInputScope;
    }

    isTextInputFocused = focused;
    syncLinkedActionsFocus();

    if (
      focusOptions?.focusDom &&
      !isTextInputFocused &&
      isPrimaryPaneScope(activeScope)
    ) {
      invokePaneDomFocus(activeScope);
    }
  }

  /** 快捷进入文本输入态（默认进入 composer 提交输入框） */
  function enterTextInput(scope: FocusScope = 'composer'): void {
    setScope(scope, { isTextInputFocused: true });
  }

  /** 快捷退出文本输入态并按需恢复焦点作用域与 DOM 焦点 */
  function leaveTextInput(
    restoreScope?: FocusScope,
    leaveOptions?: LeaveTextInputOptions,
  ): void {
    setTextInputFocused(false, {
      ...(restoreScope !== undefined ? { scope: restoreScope } : {}),
      focusDom: leaveOptions?.focusDom,
    });
  }

  /** 按三栏循环顺序向前切换焦点并同步移动真实 DOM 焦点（sidebar → file_list → diff_viewer → sidebar） */
  function focusNextPane(): PrimaryPaneScope {
    const currentIndex = mapScopeToPaneIndex(activeScope, lastNonInputScope);
    const nextIndex =
      currentIndex < 0 ? 0 : (currentIndex + 1) % PRIMARY_PANE_ORDER.length;
    const nextScope = PRIMARY_PANE_ORDER[nextIndex];
    setScope(nextScope, { isTextInputFocused: false, focusDom: true });
    return nextScope;
  }

  /** 按三栏循环顺序向后切换焦点并同步移动真实 DOM 焦点（sidebar ← file_list ← diff_viewer ← sidebar） */
  function focusPrevPane(): PrimaryPaneScope {
    const currentIndex = mapScopeToPaneIndex(activeScope, lastNonInputScope);
    const prevIndex =
      currentIndex < 0
        ? PRIMARY_PANE_ORDER.length - 1
        : (currentIndex - 1 + PRIMARY_PANE_ORDER.length) % PRIMARY_PANE_ORDER.length;
    const prevScope = PRIMARY_PANE_ORDER[prevIndex];
    setScope(prevScope, { isTextInputFocused: false, focusDom: true });
    return prevScope;
  }

  /** 重置焦点归属与恢复历史，清空全部已注册 DOM 聚焦目标并回写关联 actionsStore */
  function reset(): void {
    activeScope = initialScope;
    lastNonInputScope = initialLastNonInputScope;
    isTextInputFocused = initialIsTextInput;
    paneTargets.clear();
    syncLinkedActionsFocus();
  }

  return {
    get activeScope() {
      return activeScope;
    },
    get lastNonInputScope() {
      return lastNonInputScope;
    },
    get activePane() {
      return activePane;
    },
    get isTextInputFocused() {
      return isTextInputFocused;
    },
    registerPaneTarget,
    unregisterPaneTarget,
    getPaneTarget,
    focusPane,
    setScope,
    setTextInputFocused,
    enterTextInput,
    leaveTextInput,
    focusNextPane,
    focusPrevPane,
    reset,
  };
}

export type PaneFocusController = ReturnType<typeof createPaneFocusController>;
