// 响应式三栏焦点 Store 实现（委托纯逻辑模块完成裁决与菜单计算）

import {
  ACTION_CATALOG,
  getActionById,
  type ActionRuntimeContext,
  type FocusScope,
} from '$lib/actions';
import type {
  AllowedActions,
  HeadKind,
  RepoOperationKind,
  RepoSnapshot,
} from '$lib/ipc';
import {
  CURRENT_DELIVERED_WAVES,
  actionsStore,
  type LocalActionHandler,
} from '$stores/actions.svelte';
import { resolveCopyTargetFromState, resolveExplicitFilePathsCopy, resolveExplicitSidebarRefCopy } from './copy-target';
import { isActionBlockedByInFlight, isActionInFlightInEntries } from './in-flight';
import { resolveEffectiveScopeContext } from './scope-utils';
import { resolveKeyboardAction } from './keyboard';
import { evaluateMenuItemAvailability } from './menu';
import { isPrimaryPaneScope, mapScopeToPaneIndex } from './scope-utils';
import { toWaveSet } from './wave-filter';
import { EMPTY_ALLOWED_ACTIONS, PRIMARY_PANE_ORDER } from './types';
import type {
  ActionCapabilityContext,
  CopyTarget,
  CreateFocusStoreOptions,
  FocusKeyboardDispatchResult,
  FocusablePaneTarget,
  InFlightActionSnapshot,
  InternalInFlightEntry,
  KeyboardActionResolution,
  KeyboardEventLike,
  KeyboardInput,
  MenuActionAvailability,
  MenuAvailabilityOptions,
  PrimaryPaneScope,
  RepoFocusFlags,
  SidebarSelectionItem,
  StoreResolveKeyboardOptions,
  SyncRepoSnapshotOptions,
} from './types';

/** 创建响应式三栏焦点管理、真实 DOM 焦点联动、统一动作派发与跨仓隔离 Store */
export function createFocusStore(options: CreateFocusStoreOptions = {}) {
  const linkedActions = options.actions ?? actionsStore;
  const initialScope: FocusScope = options.initialScope ?? 'working_copy';
  const initialIsTextInput = initialScope === 'text_input';
  const initialLastNonInputScope: FocusScope = initialIsTextInput
    ? 'working_copy'
    : initialScope;
  const defaultPlatform = options.platform;
  const hasExplicitStoreWaves = options.deliveredWaves !== undefined;
  const storeDeliveredWaves: ReadonlySet<string> = hasExplicitStoreWaves
    ? new Set<string>(options.deliveredWaves)
    : CURRENT_DELIVERED_WAVES;

  let activeScope = $state<FocusScope>(initialScope);
  let lastNonInputScope = $state<FocusScope>(initialLastNonInputScope);
  let isTextInputFocused = $state<boolean>(initialIsTextInput);

  let activeRepoId = $state<string | null>(null);
  let selectionGeneration = $state<number>(1);

  let selectedSidebarItem = $state<SidebarSelectionItem | null>(null);
  let selectedFilePaths = $state<readonly string[]>([]);
  let selectedDiffLines = $state<readonly string[]>([]);
  let selectedCommitDetailsText = $state<string>('');
  let selectedText = $state<string>('');

  let hasRepo = $state<boolean>(false);
  let headKind = $state<HeadKind | null>(null);
  let operationKind = $state<RepoOperationKind>('None');
  let operationStep = $state<number | null>(null);
  let operationTotal = $state<number | null>(null);
  let conflictCount = $state<number>(0);
  let allowedActions = $state<AllowedActions>({ ...EMPTY_ALLOWED_ACTIONS });
  let hasUpstream = $state<boolean>(false);
  let isBusy = $state<boolean>(false);

  let lastKeyboardResolution = $state<KeyboardActionResolution | null>(null);
  let inFlightEntries = $state.raw<readonly InternalInFlightEntry[]>([]);

  const paneTargets = new Map<PrimaryPaneScope, FocusablePaneTarget>();

  // 初始焦点立即同步到关联的 actionsStore（使用非响应式初始常量避免 state_referenced_locally 告警）
  linkedActions.setFocusState(initialScope, initialIsTextInput);

  const hasStagedChanges = $derived<boolean>(
    hasRepo && allowedActions.hasStagedChanges,
  );
  const hasUnstagedChanges = $derived<boolean>(hasRepo && allowedActions.canStage);
  const hasActiveOperation = $derived<boolean>(hasRepo && operationKind !== 'None');

  const hasSelection = $derived.by<boolean>(() => {
    if (isTextInputFocused) {
      return selectedText.length > 0;
    }
    if (activeScope === 'file_list' || activeScope === 'working_copy') {
      return selectedFilePaths.length > 0;
    }
    if (activeScope === 'diff_viewer') {
      return selectedDiffLines.length > 0;
    }
    if (activeScope === 'commit_list') {
      return selectedCommitDetailsText.length > 0;
    }
    if (activeScope === 'sidebar') {
      return selectedSidebarItem !== null;
    }
    return (
      selectedFilePaths.length > 0 ||
      selectedDiffLines.length > 0 ||
      selectedCommitDetailsText.length > 0 ||
      selectedSidebarItem !== null
    );
  });

  const activePane = $derived.by<PrimaryPaneScope>(() => {
    const index = mapScopeToPaneIndex(activeScope, lastNonInputScope);
    return index >= 0 ? PRIMARY_PANE_ORDER[index] : 'file_list';
  });

  const actionContext = $derived<ActionRuntimeContext>({
    focusScope: activeScope,
    isTextInputFocused,
    hasRepo,
    hasSelection,
    hasStagedChanges,
    hasUnstagedChanges,
    hasActiveOperation,
    hasUpstream,
    isBusy,
  });

  const actionCapabilities = $derived<ActionCapabilityContext>({
    allowedActions,
    operationKind,
    conflictCount,
    headKind,
  });

  const copyTarget = $derived<CopyTarget>(
    resolveCopyTargetFromState({
      activeScope,
      isTextInputFocused,
      selectedText,
      selectedDiffLines,
      selectedCommitDetailsText,
    }),
  );

  const inFlightActions = $derived<readonly InFlightActionSnapshot[]>(
    inFlightEntries.map((entry) => ({
      actionId: entry.actionId,
      repoId: entry.repoId,
      paths: entry.paths,
      generation: entry.generation,
    })),
  );

  function syncLinkedActionsFocus(): void {
    linkedActions.setFocusState(activeScope, isTextInputFocused);
  }

  function clearRepoSelectionsAndInFlight(): void {
    selectedSidebarItem = null;
    selectedFilePaths = [];
    selectedDiffLines = [];
    selectedCommitDetailsText = '';
    selectedText = '';
    inFlightEntries = [];
  }

  /** 注册三栏真实 DOM 聚焦目标，返回幂等注销函数 */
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

  /** 注销指定主栏位的真实 DOM 聚焦目标 */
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

  function invokePaneDomFocus(pane: PrimaryPaneScope): boolean {
    const target = paneTargets.get(pane);
    if (!target) {
      return false;
    }
    target.focus();
    return true;
  }

  /** 设置当前焦点作用域，并同步文本输入态、actionsStore 及按需移动真实 DOM 焦点 */
  function setScope(
    scope: FocusScope,
    scopeOptions?: { isTextInputFocused?: boolean; focusDom?: boolean },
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
    focusOptions?: { scope?: FocusScope; focusDom?: boolean },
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

    if (focusOptions?.focusDom && !isTextInputFocused && isPrimaryPaneScope(activeScope)) {
      invokePaneDomFocus(activeScope);
    }
  }

  /** 快捷进入文本输入态（默认进入 composer 提交输入框） */
  function enterTextInput(scope: FocusScope = 'composer'): void {
    setScope(scope, { isTextInputFocused: true });
  }

  /** 快捷退出文本输入态 */
  function leaveTextInput(
    restoreScope?: FocusScope,
    leaveOptions?: { focusDom?: boolean },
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

  function setSelectedSidebarItem(item: SidebarSelectionItem | null): void {
    selectedSidebarItem = item;
  }

  function setSelectedFilePaths(paths: readonly string[]): void {
    selectedFilePaths = [...paths];
  }

  function setSelectedDiffLines(lines: readonly string[]): void {
    selectedDiffLines = [...lines];
  }

  function setSelectedCommitDetailsText(text: string): void {
    selectedCommitDetailsText = text;
  }

  function setSelectedText(text: string): void {
    selectedText = text;
  }

  /** 切换当前活跃仓库（或关闭为 null）：递增选择代际并立即清空旧仓所有选区与在途动作 */
  function switchRepo(nextRepoId: string | null): number {
    if (nextRepoId === activeRepoId) {
      return selectionGeneration;
    }

    selectionGeneration += 1;
    activeRepoId = nextRepoId;
    clearRepoSelectionsAndInFlight();
    hasRepo = false;
    headKind = null;
    operationKind = 'None';
    operationStep = null;
    operationTotal = null;
    conflictCount = 0;
    allowedActions = { ...EMPTY_ALLOWED_ACTIONS };
    hasUpstream = false;
    isBusy = false;
    return selectionGeneration;
  }

  function setRepoState(patch: Partial<RepoFocusFlags>): void {
    if (patch.hasRepo === false) {
      hasRepo = false;
      headKind = null;
      operationKind = 'None';
      operationStep = null;
      operationTotal = null;
      conflictCount = 0;
      allowedActions = { ...EMPTY_ALLOWED_ACTIONS };
      hasUpstream = patch.hasUpstream ?? false;
      if (patch.isBusy !== undefined) {
        isBusy = patch.isBusy;
      }
      return;
    }

    if (patch.hasRepo === true) {
      hasRepo = true;
    }
    if (patch.headKind !== undefined) {
      headKind = patch.headKind;
    }
    if (patch.operationKind !== undefined) {
      operationKind = patch.operationKind;
    } else if (patch.hasActiveOperation === false) {
      operationKind = 'None';
    }
    if (patch.conflictCount !== undefined) {
      conflictCount = Math.max(0, patch.conflictCount);
    }

    const nextAllowed: AllowedActions = {
      ...allowedActions,
      ...(patch.allowedActions ?? {}),
    };
    if (
      patch.hasStagedChanges !== undefined &&
      patch.allowedActions?.hasStagedChanges === undefined
    ) {
      nextAllowed.hasStagedChanges = patch.hasStagedChanges;
      if (patch.allowedActions?.canUnstage === undefined) {
        nextAllowed.canUnstage = patch.hasStagedChanges;
      }
    }
    if (
      patch.hasUnstagedChanges !== undefined &&
      patch.allowedActions?.canStage === undefined
    ) {
      nextAllowed.canStage = patch.hasUnstagedChanges;
    }
    allowedActions = nextAllowed;

    if (patch.hasUpstream !== undefined) {
      hasUpstream = patch.hasUpstream;
    }
    if (patch.isBusy !== undefined) {
      isBusy = patch.isBusy;
    }
  }

  function setBusy(busy: boolean): void {
    isBusy = busy;
  }

  /**
   * 从 RepoSnapshot 同步仓库级上下文与逐动作能力：
   * - snapshot 为 null 或 repoId 切换时：递增 selectionGeneration 并立即清空旧仓选区、侧栏选中与 in-flight 状态；
   * - 同仓刷新（repoId 相同）时：按快照最新文件清单做存在性校正，保留仍然有效的选中项。
   */
  function syncFromRepoSnapshot(
    snapshot: RepoSnapshot | null,
    syncOptions: SyncRepoSnapshotOptions = {},
  ): void {
    if (snapshot === null) {
      if (activeRepoId !== null || hasRepo) {
        selectionGeneration += 1;
      }
      activeRepoId = null;
      hasRepo = false;
      headKind = null;
      operationKind = 'None';
      operationStep = null;
      operationTotal = null;
      conflictCount = 0;
      allowedActions = { ...EMPTY_ALLOWED_ACTIONS };
      hasUpstream = syncOptions.hasUpstream ?? false;
      isBusy = syncOptions.isBusy ?? false;
      clearRepoSelectionsAndInFlight();
      return;
    }

    const isRepoSwitch = activeRepoId !== snapshot.repoId;
    if (isRepoSwitch) {
      selectionGeneration += 1;
      activeRepoId = snapshot.repoId;
      clearRepoSelectionsAndInFlight();
      hasUpstream = syncOptions.hasUpstream ?? false;
      isBusy = syncOptions.isBusy ?? false;
    } else {
      if (syncOptions.hasUpstream !== undefined) {
        hasUpstream = syncOptions.hasUpstream;
      }
      if (syncOptions.isBusy !== undefined) {
        isBusy = syncOptions.isBusy;
      }
    }

    hasRepo = true;
    headKind = snapshot.headKind;
    operationKind = snapshot.operationKind;
    operationStep = snapshot.operationStep;
    operationTotal = snapshot.operationTotal;
    conflictCount = snapshot.conflictCount;
    allowedActions = { ...snapshot.allowedActions };

    if (!isRepoSwitch && (syncOptions.pruneSelection ?? true)) {
      const validPaths = new Set(snapshot.files.map((file) => file.repoPath));
      const nextSelectedPaths = selectedFilePaths.filter((filePath) =>
        validPaths.has(filePath),
      );
      selectedFilePaths = nextSelectedPaths;
      if (nextSelectedPaths.length === 0) {
        selectedDiffLines = [];
      }
    }
  }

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

  /** 独立的当前选中文件路径复制读取方法（不劫持 edit.copy、不修改选中态） */
  function getExplicitCopyableFilePaths(): string | null {
    return resolveExplicitFilePathsCopy(selectedFilePaths);
  }

  /** 独立的侧边栏 Git 引用名复制读取方法（不劫持 edit.copy、不修改当前选中项） */
  function getExplicitCopyableSidebarRef(
    item: SidebarSelectionItem | null = selectedSidebarItem,
  ): string | null {
    return resolveExplicitSidebarRefCopy(item);
  }

  /** 委托 actionsStore 注册动作处理器（严禁在 focus store 内私建旁路处理器表） */
  function registerActionHandler(
    actionId: string,
    handler: LocalActionHandler,
  ): () => void {
    return linkedActions.registerHandler(actionId, handler);
  }

  function isActionInFlight(actionId: string, targetPath?: string): boolean {
    return isActionInFlightInEntries(inFlightEntries, actionId, targetPath);
  }

  function acquireInFlight(
    actionId: string,
    targetPaths: readonly string[],
  ): InternalInFlightEntry {
    const entry: InternalInFlightEntry = {
      actionId,
      repoId: activeRepoId,
      paths: [...targetPaths],
      generation: selectionGeneration,
      token: Symbol(actionId),
    };
    inFlightEntries = [...inFlightEntries, entry];
    return entry;
  }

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
    const ctx = buildActionContext(resolveOptions.contextOverride);
    const capabilities =
      resolveOptions.capabilities ?? (ctx.hasRepo ? actionCapabilities : undefined);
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
    const ctx = buildActionContext(dispatchOptions.contextOverride);
    const resolution = resolveKeyboardActionForStore(input, dispatchOptions);

    if (resolution.outcome !== 'execute' || resolution.actionId === null || resolution.action === null) {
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
        ? selectedFilePaths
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

  /** 遍历 ACTION_CATALOG 输出全量菜单项的实时启用态、选中态与禁用原因 */
  function getMenuAvailability(
    menuOptions: MenuAvailabilityOptions = {},
  ): MenuActionAvailability[] {
    const ctx = buildActionContext(menuOptions.context);
    const capabilities =
      menuOptions.capabilities ?? (ctx.hasRepo ? actionCapabilities : undefined);
    const allowedWaves = toWaveSet(menuOptions.deliveredWaves, storeDeliveredWaves);
    const isUsingCustomWaves =
      hasExplicitStoreWaves ||
      (menuOptions.deliveredWaves !== undefined &&
        menuOptions.deliveredWaves !== 'current_baseline');
    const enforceFocusScope = menuOptions.enforceFocusScope ?? true;

    return ACTION_CATALOG.map((action) =>
      evaluateMenuItemAvailability(
        linkedActions,
        action,
        ctx,
        capabilities,
        allowedWaves,
        isUsingCustomWaves,
        enforceFocusScope,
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
    const ctx = buildActionContext(menuOptions.context);
    const capabilities =
      menuOptions.capabilities ?? (ctx.hasRepo ? actionCapabilities : undefined);
    const allowedWaves = toWaveSet(menuOptions.deliveredWaves, storeDeliveredWaves);
    const isUsingCustomWaves =
      hasExplicitStoreWaves ||
      (menuOptions.deliveredWaves !== undefined &&
        menuOptions.deliveredWaves !== 'current_baseline');
    const enforceFocusScope = menuOptions.enforceFocusScope ?? true;
    return evaluateMenuItemAvailability(
      linkedActions,
      action,
      ctx,
      capabilities,
      allowedWaves,
      isUsingCustomWaves,
      enforceFocusScope,
    );
  }

  /** 重置焦点、选择、仓库上下文与在途状态至初始状态 */
  function reset(): void {
    activeScope = initialScope;
    lastNonInputScope = initialLastNonInputScope;
    isTextInputFocused = initialIsTextInput;
    selectionGeneration += 1;
    activeRepoId = null;
    clearRepoSelectionsAndInFlight();
    hasRepo = false;
    headKind = null;
    operationKind = 'None';
    operationStep = null;
    operationTotal = null;
    conflictCount = 0;
    allowedActions = { ...EMPTY_ALLOWED_ACTIONS };
    hasUpstream = false;
    isBusy = false;
    lastKeyboardResolution = null;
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
    get repoId() {
      return activeRepoId;
    },
    get selectionGeneration() {
      return selectionGeneration;
    },
    get headKind() {
      return headKind;
    },
    get operationKind() {
      return operationKind;
    },
    get operationStep() {
      return operationStep;
    },
    get operationTotal() {
      return operationTotal;
    },
    get conflictCount() {
      return conflictCount;
    },
    get allowedActions() {
      return allowedActions;
    },
    get selectedSidebarItem() {
      return selectedSidebarItem;
    },
    get selectedFilePaths() {
      return selectedFilePaths;
    },
    get selectedDiffLines() {
      return selectedDiffLines;
    },
    get selectedCommitDetailsText() {
      return selectedCommitDetailsText;
    },
    get selectedText() {
      return selectedText;
    },
    get hasRepo() {
      return hasRepo;
    },
    get hasSelection() {
      return hasSelection;
    },
    get hasStagedChanges() {
      return hasStagedChanges;
    },
    get hasUnstagedChanges() {
      return hasUnstagedChanges;
    },
    get hasActiveOperation() {
      return hasActiveOperation;
    },
    get hasUpstream() {
      return hasUpstream;
    },
    get isBusy() {
      return isBusy;
    },
    get deliveredWaves() {
      return storeDeliveredWaves;
    },
    get lastKeyboardResolution() {
      return lastKeyboardResolution;
    },
    get actionContext() {
      return actionContext;
    },
    get actionCapabilities() {
      return actionCapabilities;
    },
    get copyTarget() {
      return copyTarget;
    },
    get inFlightActions() {
      return inFlightActions;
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
    setSelectedSidebarItem,
    setSelectedFilePaths,
    setSelectedDiffLines,
    setSelectedCommitDetailsText,
    setSelectedText,
    switchRepo,
    setRepoState,
    setBusy,
    syncFromRepoSnapshot,
    buildActionContext,
    resolveCopyTarget,
    getExplicitCopyableFilePaths,
    getExplicitCopyableSidebarRef,
    resolveKeyboardAction: resolveKeyboardActionForStore,
    registerActionHandler,
    isActionInFlight,
    dispatchKeyboardAction,
    handleKeyDown,
    getMenuAvailability,
    getActionAvailability,
    reset,
  };
}

export type FocusStore = ReturnType<typeof createFocusStore>;

/** 全局三栏焦点与动作裁决 Store 单例 */
export const focusStore: FocusStore = createFocusStore();
