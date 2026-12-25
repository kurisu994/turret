// 响应式三栏焦点 Store 装配协调层（组装焦点归属状态机、仓库选区上下文与快捷键路由分发器）

import type { ActionRuntimeContext, FocusScope } from '$lib/actions';
import { CURRENT_DELIVERED_WAVES, actionsStore } from '$stores/actions.svelte';
import { resolveCopyTargetFromState } from './copy-target';
import { createPaneFocusController } from './pane-focus.svelte';
import { createRepoFocusContext } from './repo-context.svelte';
import { createShortcutRouter } from './shortcut-router.svelte';
import type { CopyTarget, CreateFocusStoreOptions } from './types';

/**
 * 创建响应式三栏焦点管理、真实 DOM 焦点联动、统一动作派发与跨仓隔离 Store：
 * - 焦点归属、输入态恢复历史与三栏 DOM 聚焦目标注册/销毁委托给 `pane-focus.svelte.ts`；
 * - 仓库上下文快照同步、跨仓代际隔离与选区状态委托给 `repo-context.svelte.ts`；
 * - 快捷键路由裁决、在途动作互斥守卫与菜单可用性计算委托给 `shortcut-router.svelte.ts`；
 * - 装配层负责跨子域派生视图（`hasSelection`、`actionContext`、`copyTarget`）与全量重置协调。
 */
export function createFocusStore(options: CreateFocusStoreOptions = {}) {
  const linkedActions = options.actions ?? actionsStore;
  const initialScope: FocusScope = options.initialScope ?? 'working_copy';
  const defaultPlatform = options.platform;
  const hasExplicitStoreWaves = options.deliveredWaves !== undefined;
  const storeDeliveredWaves: ReadonlySet<string> = hasExplicitStoreWaves
    ? new Set<string>(options.deliveredWaves)
    : CURRENT_DELIVERED_WAVES;

  const paneFocus = createPaneFocusController({
    linkedActions,
    initialScope,
  });

  const repoContext = createRepoFocusContext({
    onInvalidateInFlight: () => shortcutRouter.clearInFlight(),
  });

  const hasSelection = $derived.by<boolean>(() => {
    if (paneFocus.isTextInputFocused) {
      return repoContext.selectedText.length > 0;
    }
    const scope = paneFocus.activeScope;
    if (scope === 'file_list' || scope === 'working_copy') {
      return repoContext.selectedFilePaths.length > 0;
    }
    if (scope === 'diff_viewer') {
      return repoContext.selectedDiffLines.length > 0;
    }
    if (scope === 'commit_list') {
      return repoContext.selectedCommitDetailsText.length > 0;
    }
    if (scope === 'sidebar') {
      return repoContext.selectedSidebarItem !== null;
    }
    return (
      repoContext.selectedFilePaths.length > 0 ||
      repoContext.selectedDiffLines.length > 0 ||
      repoContext.selectedCommitDetailsText.length > 0 ||
      repoContext.selectedSidebarItem !== null
    );
  });

  const actionContext = $derived<ActionRuntimeContext>({
    focusScope: paneFocus.activeScope,
    isTextInputFocused: paneFocus.isTextInputFocused,
    hasRepo: repoContext.hasRepo,
    hasSelection,
    hasStagedChanges: repoContext.hasStagedChanges,
    hasUnstagedChanges: repoContext.hasUnstagedChanges,
    hasActiveOperation: repoContext.hasActiveOperation,
    hasUpstream: repoContext.hasUpstream,
    isBusy: repoContext.isBusy,
  });

  const copyTarget = $derived<CopyTarget>(
    resolveCopyTargetFromState({
      activeScope: paneFocus.activeScope,
      isTextInputFocused: paneFocus.isTextInputFocused,
      selectedText: repoContext.selectedText,
      selectedDiffLines: repoContext.selectedDiffLines,
      selectedCommitDetailsText: repoContext.selectedCommitDetailsText,
    }),
  );

  /** 构建当前或覆盖后的标准 ActionRuntimeContext */
  function buildActionContext(
    overrides?: Partial<ActionRuntimeContext>,
  ): ActionRuntimeContext {
    if (!overrides) {
      return { ...actionContext };
    }
    return {
      ...actionContext,
      ...overrides,
    };
  }

  /** 获取当前焦点对应的精确复制目标（严格遵循 edit.copy 作用域） */
  function resolveCopyTarget(): CopyTarget {
    return copyTarget;
  }

  const shortcutRouter = createShortcutRouter({
    linkedActions,
    defaultPlatform,
    hasExplicitStoreWaves,
    storeDeliveredWaves,
    getActiveRepoId: () => repoContext.repoId,
    getSelectionGeneration: () => repoContext.selectionGeneration,
    getSelectedFilePaths: () => repoContext.selectedFilePaths,
    getActionCapabilities: () => repoContext.actionCapabilities,
    buildActionContext,
  });

  /** 重置焦点、选择、仓库上下文、DOM 聚焦目标与在途状态至初始状态 */
  function reset(): void {
    repoContext.reset();
    shortcutRouter.reset();
    paneFocus.reset();
  }

  return {
    get activeScope() {
      return paneFocus.activeScope;
    },
    get lastNonInputScope() {
      return paneFocus.lastNonInputScope;
    },
    get activePane() {
      return paneFocus.activePane;
    },
    get isTextInputFocused() {
      return paneFocus.isTextInputFocused;
    },
    get repoId() {
      return repoContext.repoId;
    },
    get selectionGeneration() {
      return repoContext.selectionGeneration;
    },
    get headKind() {
      return repoContext.headKind;
    },
    get operationKind() {
      return repoContext.operationKind;
    },
    get operationStep() {
      return repoContext.operationStep;
    },
    get operationTotal() {
      return repoContext.operationTotal;
    },
    get conflictCount() {
      return repoContext.conflictCount;
    },
    get allowedActions() {
      return repoContext.allowedActions;
    },
    get selectedSidebarItem() {
      return repoContext.selectedSidebarItem;
    },
    get selectedFilePaths() {
      return repoContext.selectedFilePaths;
    },
    get selectedDiffLines() {
      return repoContext.selectedDiffLines;
    },
    get selectedCommitDetailsText() {
      return repoContext.selectedCommitDetailsText;
    },
    get selectedText() {
      return repoContext.selectedText;
    },
    get hasRepo() {
      return repoContext.hasRepo;
    },
    get hasSelection() {
      return hasSelection;
    },
    get hasStagedChanges() {
      return repoContext.hasStagedChanges;
    },
    get hasUnstagedChanges() {
      return repoContext.hasUnstagedChanges;
    },
    get hasActiveOperation() {
      return repoContext.hasActiveOperation;
    },
    get hasUpstream() {
      return repoContext.hasUpstream;
    },
    get isBusy() {
      return repoContext.isBusy;
    },
    get deliveredWaves() {
      return storeDeliveredWaves;
    },
    get lastKeyboardResolution() {
      return shortcutRouter.lastKeyboardResolution;
    },
    get actionContext() {
      return actionContext;
    },
    get actionCapabilities() {
      return repoContext.actionCapabilities;
    },
    get copyTarget() {
      return copyTarget;
    },
    get inFlightActions() {
      return shortcutRouter.inFlightActions;
    },
    registerPaneTarget: paneFocus.registerPaneTarget,
    unregisterPaneTarget: paneFocus.unregisterPaneTarget,
    getPaneTarget: paneFocus.getPaneTarget,
    focusPane: paneFocus.focusPane,
    setScope: paneFocus.setScope,
    setTextInputFocused: paneFocus.setTextInputFocused,
    enterTextInput: paneFocus.enterTextInput,
    leaveTextInput: paneFocus.leaveTextInput,
    focusNextPane: paneFocus.focusNextPane,
    focusPrevPane: paneFocus.focusPrevPane,
    setSelectedSidebarItem: repoContext.setSelectedSidebarItem,
    setSelectedFilePaths: repoContext.setSelectedFilePaths,
    setSelectedDiffLines: repoContext.setSelectedDiffLines,
    setSelectedCommitDetailsText: repoContext.setSelectedCommitDetailsText,
    setSelectedText: repoContext.setSelectedText,
    switchRepo: repoContext.switchRepo,
    setRepoState: repoContext.setRepoState,
    setBusy: repoContext.setBusy,
    syncFromRepoSnapshot: repoContext.syncFromRepoSnapshot,
    buildActionContext,
    resolveCopyTarget,
    getExplicitCopyableFilePaths: repoContext.getExplicitCopyableFilePaths,
    getExplicitCopyableSidebarRef: repoContext.getExplicitCopyableSidebarRef,
    resolveKeyboardAction: shortcutRouter.resolveKeyboardAction,
    registerActionHandler: shortcutRouter.registerActionHandler,
    isActionInFlight: shortcutRouter.isActionInFlight,
    dispatchKeyboardAction: shortcutRouter.dispatchKeyboardAction,
    handleKeyDown: shortcutRouter.handleKeyDown,
    getMenuAvailability: shortcutRouter.getMenuAvailability,
    getActionAvailability: shortcutRouter.getActionAvailability,
    reset,
  };
}

export type FocusStore = ReturnType<typeof createFocusStore>;

/** 全局三栏焦点与动作裁决 Store 单例 */
export const focusStore: FocusStore = createFocusStore();
