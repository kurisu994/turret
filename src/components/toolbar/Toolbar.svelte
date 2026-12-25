<script module lang="ts">
  import type { ActionRuntimeContext } from '$lib/actions';
  import { normalizeCommandError, type RepoSnapshot, type WindowFocusResponse } from '$lib/ipc';
  import { actionsStore, type ActionsStore } from '$stores/actions.svelte';
  import {
    detectKeyboardPlatform,
    type DeliveredWavesOption,
    type KeyboardPlatform,
  } from '$stores/focus.svelte';
  import {
    TOOLBAR_ACTION_IDS,
    TOOLBAR_DISPLAY_ACTION_ORDER,
    TOOLBAR_DELIVERED_WAVES,
    TOOLBAR_M11C_DELIVERED_WAVES,
    DEFAULT_DEDUP_WINDOW_MS,
    sanitizeToolbarError,
    redactToolbarText,
    shouldAcceptAsyncRepoSnapshot,
    extractRepoNameFromPath,
    buildToolbarRepoSummary,
    formatToolbarShortcutLabel,
    type ToolbarActionSource,
    type ToolbarActionSkipReason,
    type ToolbarNativeMenuPayload,
    type ToolbarRepoSummary,
    type ToolbarActivitySummary,
    type ToolbarButtonDescriptor,
    type ToolbarActionEnablement,
    type ToolbarDispatchMeta,
    type ToolbarDispatchOutcome,
    type ToolbarControllerState,
    type ToolbarControllerOptions,
    type ToolbarNativeMenuEventOptions,
    type ToolbarController,
  } from './Toolbar.types';
  import {
    evaluateToolbarActionEnablement,
    describeToolbarDisableReason,
    buildToolbarButtonDescriptors,
    parseNativeMenuActionPayload,
  } from './Toolbar.capability';
  import { createToolbarController } from './Toolbar.controller';
  import {
    invokeOpenRepo,
    invokeFocusOrOpenRepo,
    isWindowFocusFallbackError,
    shouldConsumeWindowFocusSnapshot,
    invokeRefreshRepoSnapshot,
  } from './Toolbar.ipc';
  export {
    TOOLBAR_ACTION_IDS, TOOLBAR_DISPLAY_ACTION_ORDER, TOOLBAR_DELIVERED_WAVES,
    TOOLBAR_M11C_DELIVERED_WAVES, DEFAULT_DEDUP_WINDOW_MS, sanitizeToolbarError,
    redactToolbarText, shouldAcceptAsyncRepoSnapshot, extractRepoNameFromPath,
    buildToolbarRepoSummary, formatToolbarShortcutLabel, evaluateToolbarActionEnablement,
    describeToolbarDisableReason, buildToolbarButtonDescriptors, parseNativeMenuActionPayload,
    createToolbarController, invokeOpenRepo, invokeFocusOrOpenRepo,
    isWindowFocusFallbackError, shouldConsumeWindowFocusSnapshot, invokeRefreshRepoSnapshot,
    type ToolbarActionSource, type ToolbarActionSkipReason, type ToolbarNativeMenuPayload,
    type ToolbarRepoSummary, type ToolbarActivitySummary, type ToolbarButtonDescriptor,
    type ToolbarActionEnablement, type ToolbarDispatchMeta, type ToolbarDispatchOutcome,
    type ToolbarControllerState, type ToolbarControllerOptions, type ToolbarNativeMenuEventOptions,
    type ToolbarController,
  };
</script>

<script lang="ts">
  // 顶部工具栏：本地打开仓库、手动刷新、11C 分支/同步/推送控件、与原生菜单/快捷键同源且防双触发的动作按钮、仓库分支摘要与活动面板开关徽章
  import { onDestroy, untrack } from 'svelte';
  import type { FocusScope } from '$lib/actions';
  import type {
    BranchOperationResponse,
    PullStrategy,
    RefTreeSnapshot,
    SyncOperationResponse,
  } from '$lib/ipc_m11';
  import Sync from './Sync.svelte';
  import type {
    SyncFetchTriggerPayload,
    SyncProgressState,
    SyncPullTriggerPayload,
    SyncUpstreamStatus,
  } from './Sync.svelte';
  import Branch from './Branch.svelte';
  import type {
    BranchCheckoutTriggerPayload,
    BranchCreateTriggerPayload,
  } from './Branch.svelte';
  import Push from './Push.svelte';
  import type {
    PushTriggerPayload,
    PushUpstreamStatus,
  } from './Push.svelte';

  interface ToolbarProps {
    /** 可注入外部同源动作控制器实例；缺省时由工具栏内部自建并管理生命周期 */
    controller?: ToolbarController;
    /** 当前活跃仓库快照，用于驱动仓库/分支摘要与 hasRepo / hasStagedChanges 等上下文 */
    snapshot?: RepoSnapshot | null;
    /** 当前窗口标签（用于原生菜单信封 windowLabel 定向校验，默认 main） */
    windowLabel?: string | null;
    /** 外部选择代次 selectionEpoch（与 repoGeneration 对齐，用于丢弃过期原生菜单事件） */
    selectionEpoch?: number;
    /** 外部仓库切换代数（可选；缺省由工具栏依据 snapshot.repoId 切换自动递增维护） */
    repoGeneration?: number;
    /** 当前窗口是否为活动窗口（可选；缺省自动追踪浏览器窗口 focus/blur，非活动时忽略原生菜单事件） */
    isWindowActive?: boolean;
    /** 关联的动作 Store（缺省使用全局 actionsStore） */
    actions?: ActionsStore;
    /** 当前界面焦点作用域（缺省读取 actions.activeFocusScope） */
    focusScope?: FocusScope;
    /** 当前是否聚焦于文本输入框（缺省读取 actions.isTextInputFocused） */
    isTextInputFocused?: boolean;
    /** 当前焦点区域是否存在非空选中项 */
    hasSelection?: boolean;
    /** 当前分支是否已配置上游跟踪分支 */
    hasUpstream?: boolean;
    /** 是否处于已就绪且允许仅修改提交说明的 Amend 模式（与 App 侧菜单启用判定保持 100% 一致） */
    allowMessageOnlyAmend?: boolean;
    /** 外部全局忙碌态（控制 disabledDuringBusy 动作启用/禁用） */
    isBusy?: boolean;
    /** 快捷键展示与识别平台 */
    platform?: KeyboardPlatform;
    /** 可选交付波次覆盖（默认 PRODUCTION_DELIVERED_WAVES + 10E.3） */
    deliveredWaves?: DeliveredWavesOption;
    /** 可选额外放行的单个动作 ID 白名单（如 11B/11C 视图/Amend/分支/同步动作） */
    deliveredActionIds?: ReadonlySet<string> | readonly string[];
    /** 已知已打开仓库 ID 到窗口标签的映射（普通打开入口降级路径用于防跨窗错配） */
    openWindowsByRepoId?: Readonly<Record<string, string>>;
    /** 是否在工具栏中启用 11C Sync / Branch / Push 组合控件（缺省 false 以 100% 兼容既有 10E.3 单测） */
    enableM11cControls?: boolean;
    /** 当前仓库引用树快照（透传给 Sync / Branch / Push） */
    refs?: RefTreeSnapshot | null;
    /** 当前分支上游跟踪明确三态（'unknown' | 'configured' | 'none'，修复 R2-P1-01） */
    upstreamStatus?: SyncUpstreamStatus & PushUpstreamStatus;
    /** 实时同步活动状态快照（透传给 Sync 与 Push） */
    syncState?: SyncProgressState | null;
    /** 当前受控 Pull 策略（'merge' | 'rebase'） */
    pullStrategy?: PullStrategy;
    /** 最近一次推送是否被远端非快进拒绝 */
    rejectedNonFastForward?: boolean;
    /** 非快进拒推补充诊断信息 */
    nonFastForwardDetail?: string | null;
    /** 受控新建分支对话框显隐（供 Cmd/Ctrl+B、原生菜单或侧边栏 New Branch from… 触发） */
    branchCreateDialogOpen?: boolean;
    /** 新建分支对话框预填起点 */
    branchDefaultStartPoint?: string | null;
    /** 外层附加同步与分支能力覆盖（确保与原生菜单启用态 100% 同源） */
    canFetch?: boolean;
    canPull?: boolean;
    canPush?: boolean;
    canNewBranch?: boolean;
    canCheckoutBranch?: boolean;
    /** 活动输出面板当前展开状态 */
    activityOpen?: boolean;
    /** 活动输出面板 DOM ID（供 aria-controls 绑定） */
    activityControlsId?: string;
    /** 活动面板实时任务摘要（运行中计数、失败提示与当前任务标题） */
    activitySummary?: ToolbarActivitySummary | null;
    /** 默认待打开仓库路径（可选，供无系统文件对话框环境使用） */
    defaultRepoPath?: string;
    /** 是否在挂载时自动绑定原生菜单 IPC 事件（默认 true） */
    bindNativeMenu?: boolean;
    /** 绑定原生菜单监听的动作 ID 列表（缺省为 open_repo + refresh） */
    nativeMenuActionIds?: readonly string[];
    /** 自定义快速打开仓库入口处理器（绑定至 repo.open_quickly，11A P1-24） */
    onOpenQuickly?: () => void | Promise<void>;
    /** 自定义打开本地仓库处理器 */
    onOpenRepo?: (path?: string) => void | RepoSnapshot | Promise<void | RepoSnapshot>;
    /** 自定义手动刷新处理器 */
    onRefreshRepo?: (repoId: string) => void | RepoSnapshot | Promise<void | RepoSnapshot>;
    /** 自定义远端 Fetch 处理器（绑定至 remote.fetch，11B/11C 统一动作管线） */
    onFetchRepo?: () => void | Promise<void>;
    /** 自定义远端 Pull 处理器（绑定至 remote.pull，11B/11C 统一动作管线） */
    onPullRepo?: () => void | Promise<void>;
    /** 自定义远端 Push 处理器（绑定至 remote.push，11B/11C 统一动作管线） */
    onPushRepo?: () => void | Promise<void>;
    /** 原生菜单/快捷键触发 branch.new 动作处理器 */
    onNewBranchAction?: () => void | Promise<void>;
    /** 原生菜单/快捷键触发 branch.checkout 动作处理器 */
    onCheckoutBranchAction?: () => void | Promise<void>;
    /** 11C Sync 控件 Fetch 回调（普通 Fetch 恒传 prune: false） */
    onSyncFetch?: (
      payload: SyncFetchTriggerPayload,
    ) => void | SyncOperationResponse | null | Promise<void | SyncOperationResponse | null>;
    /** 11C Sync 控件 Pull 回调（透传 PullStrategy） */
    onSyncPull?: (
      payload: SyncPullTriggerPayload,
    ) => void | SyncOperationResponse | null | Promise<void | SyncOperationResponse | null>;
    /** 11C Sync 控件 Pull 策略切换回调 */
    onPullStrategyChange?: (strategy: PullStrategy) => void;
    /** 11C Push 控件 Push / 显式 Publish 回调 */
    onSyncPush?: (
      payload: PushTriggerPayload,
    ) => void | SyncOperationResponse | null | Promise<void | SyncOperationResponse | null>;
    /** 11C 同步/推送取消回调 */
    onCancelSync?: (operationId: string | null) => void | boolean | Promise<void | boolean>;
    /** 11C 同步/推送错误或非快进提示关闭回调 */
    onDismissSyncError?: () => void;
    /** 11C 非快进拒推提示内「先 Pull 整合」快捷回调 */
    onRequestPullAfterNff?: () => void | Promise<void>;
    /** 11C Branch 下拉 Checkout 回调 */
    onCheckoutBranch?: (
      payload: BranchCheckoutTriggerPayload,
    ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
    /** 11C Branch 新建分支对话框提交回调 */
    onCreateBranch?: (
      payload: BranchCreateTriggerPayload,
    ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
    /** 11C Branch 新建分支对话框开关同步回调 */
    onBranchCreateDialogOpenChange?: (open: boolean) => void;
    /** 暴露当前活动 ToolbarController 引用（供父壳快捷键与原生菜单共享同一防双触发管线） */
    onControllerReady?: (controller: ToolbarController | null) => void;
    /** 通过默认 windowFocusOrOpenRepo 完成聚焦/开窗时的结构化回调 */
    onWindowFocusRepoResult?: (response: WindowFocusResponse) => void;
    /** 通过默认 IPC 打开或刷新成功后回传最新快照 */
    onSnapshotUpdated?: (snapshot: RepoSnapshot) => void;
    /** 切换活动输出面板展开/收起回调 */
    onToggleActivity?: (nextOpen: boolean) => void;
  }

  let {
    controller,
    snapshot = null,
    windowLabel = 'main',
    selectionEpoch = undefined,
    repoGeneration = undefined,
    isWindowActive = undefined,
    actions = actionsStore,
    focusScope = undefined,
    isTextInputFocused = undefined,
    hasSelection = false,
    hasUpstream = false,
    allowMessageOnlyAmend = false,
    isBusy = false,
    platform = detectKeyboardPlatform(),
    deliveredWaves = undefined,
    deliveredActionIds = undefined,
    openWindowsByRepoId = undefined,
    enableM11cControls = false,
    refs = undefined,
    upstreamStatus = undefined,
    syncState = undefined,
    pullStrategy = undefined,
    rejectedNonFastForward = false,
    nonFastForwardDetail = null,
    branchCreateDialogOpen = undefined,
    branchDefaultStartPoint = null,
    canFetch = undefined,
    canPull = undefined,
    canPush = undefined,
    canNewBranch = undefined,
    canCheckoutBranch = undefined,
    activityOpen = false,
    activityControlsId = 'turret-activity-panel',
    activitySummary = null,
    defaultRepoPath = '',
    bindNativeMenu = true,
    nativeMenuActionIds = undefined,
    onOpenQuickly,
    onOpenRepo,
    onRefreshRepo,
    onFetchRepo,
    onPullRepo,
    onPushRepo,
    onNewBranchAction,
    onCheckoutBranchAction,
    onSyncFetch,
    onSyncPull,
    onPullStrategyChange,
    onSyncPush,
    onCancelSync,
    onDismissSyncError,
    onRequestPullAfterNff,
    onCheckoutBranch,
    onCreateBranch,
    onBranchCreateDialogOpenChange,
    onControllerReady,
    onWindowFocusRepoResult,
    onSnapshotUpdated,
    onToggleActivity,
  }: ToolbarProps = $props();

  let stateTick = $state<number>(0);
  let repoPathPromptOpen = $state<boolean>(false);
  let repoPathDraft = $state<string>('');
  let internalRepoGeneration = $state<number>(1);
  let lastObservedRepoId: string | null | undefined = undefined;
  let windowFocused = $state<boolean>(
    typeof document !== 'undefined' && typeof document.hasFocus === 'function'
      ? document.hasFocus()
      : true,
  );
  let componentDisposed = false;

  // 每次活动仓库 repoId 切换（含 A->B、A->null、null->A）递增内部切换代数，作废旧仓在途刷新与迟到菜单事件
  $effect(() => {
    const nextRepoId = snapshot?.repoId ?? null;
    if (lastObservedRepoId === undefined) {
      lastObservedRepoId = nextRepoId;
      return;
    }
    if (nextRepoId !== lastObservedRepoId) {
      lastObservedRepoId = nextRepoId;
      untrack(() => {
        internalRepoGeneration += 1;
      });
    }
  });

  // 追踪宿主窗口活动状态（仅客户端挂载有效，卸载立即解绑）
  $effect(() => {
    if (typeof window === 'undefined') {
      return;
    }
    const handleFocus = (): void => {
      windowFocused = true;
    };
    const handleBlur = (): void => {
      windowFocused = false;
    };
    window.addEventListener('focus', handleFocus);
    window.addEventListener('blur', handleBlur);
    return () => {
      window.removeEventListener('focus', handleFocus);
      window.removeEventListener('blur', handleBlur);
    };
  });

  const effectiveRepoGeneration = $derived<number>(
    selectionEpoch !== undefined
      ? selectionEpoch
      : repoGeneration !== undefined
        ? repoGeneration
        : internalRepoGeneration,
  );

  const effectiveWindowActive = $derived<boolean>(
    isWindowActive !== undefined ? isWindowActive : windowFocused,
  );

  const effectiveHasUpstream = $derived<boolean>(
    upstreamStatus !== undefined ? upstreamStatus === 'configured' : hasUpstream,
  );

  const useM11cControls = $derived<boolean>(
    enableM11cControls === true ||
      refs !== undefined ||
      upstreamStatus !== undefined ||
      syncState !== undefined ||
      onSyncFetch !== undefined ||
      onSyncPull !== undefined ||
      onSyncPush !== undefined ||
      onCheckoutBranch !== undefined ||
      onCreateBranch !== undefined,
  );

  const effectiveDeliveredWaves = $derived<DeliveredWavesOption | undefined>(
    deliveredWaves !== undefined
      ? deliveredWaves
      : useM11cControls
        ? TOOLBAR_M11C_DELIVERED_WAVES
        : undefined,
  );

  // 一次性 payload 交接槽：让 Sync / Push 工具栏按钮同样经 ToolbarController.triggerFromButton 执行，
  // 与原生菜单和快捷键共享 80ms 防双触发窗口与 in-flight 互斥锁
  let pendingSyncFetchPayload: SyncFetchTriggerPayload | null = null;
  let lastSyncFetchResult: SyncOperationResponse | null | void = undefined;
  let pendingSyncPullPayload: SyncPullTriggerPayload | null = null;
  let lastSyncPullResult: SyncOperationResponse | null | void = undefined;
  let pendingSyncPushPayload: PushTriggerPayload | null = null;
  let lastSyncPushResult: SyncOperationResponse | null | void = undefined;

  function isActionAllowedByToolbarHost(actionId: string): boolean {
    if (actionId === TOOLBAR_ACTION_IDS.FETCH) {
      return canFetch !== false;
    }
    if (actionId === TOOLBAR_ACTION_IDS.PULL) {
      if (canPull === false) {
        return false;
      }
      if (
        snapshot !== null &&
        (snapshot.operationKind !== 'None' ||
          snapshot.conflictCount > 0 ||
          snapshot.headKind === 'Detached')
      ) {
        return false;
      }
      return true;
    }
    if (actionId === TOOLBAR_ACTION_IDS.PUSH) {
      if (canPush === false) {
        return false;
      }
      if (
        snapshot !== null &&
        (snapshot.headKind === 'Unborn' ||
          snapshot.headKind === 'Detached' ||
          snapshot.headOid === null)
      ) {
        return false;
      }
      return true;
    }
    if (actionId === TOOLBAR_ACTION_IDS.NEW_BRANCH) {
      if (canNewBranch === false) {
        return false;
      }
      if (
        snapshot !== null &&
        snapshot.headKind === 'Unborn' &&
        !snapshot.allowedActions.canCreateBranchAtHead
      ) {
        return false;
      }
      return true;
    }
    if (actionId === TOOLBAR_ACTION_IDS.CHECKOUT_BRANCH) {
      if (canCheckoutBranch === false) {
        return false;
      }
      return true;
    }
    return true;
  }

  const runtimeContext = $derived.by<ActionRuntimeContext>(() => {
    const currentSnapshot = snapshot;
    const hasRepo = currentSnapshot !== null;
    return {
      focusScope: focusScope ?? actions.activeFocusScope,
      isTextInputFocused: isTextInputFocused ?? actions.isTextInputFocused,
      hasRepo,
      hasSelection,
      hasStagedChanges:
        currentSnapshot !== null && currentSnapshot.allowedActions.hasStagedChanges,
      hasUnstagedChanges:
        currentSnapshot !== null && currentSnapshot.allowedActions.canStage,
      hasActiveOperation:
        currentSnapshot !== null && currentSnapshot.operationKind !== 'None',
      hasUpstream: effectiveHasUpstream,
      isBusy,
      allowMessageOnlyAmend,
    };
  });

  const repoSummary = $derived<ToolbarRepoSummary>(buildToolbarRepoSummary(snapshot));
  let openRepoRequestSeq = 0;

  function isRepoOwnedByOtherWindow(repoId: string): boolean {
    if (!openWindowsByRepoId) {
      return false;
    }
    const owner = openWindowsByRepoId[repoId];
    if (typeof owner !== 'string' || owner.trim().length === 0) {
      return false;
    }
    const normalizedCurrent =
      typeof windowLabel === 'string' && windowLabel.trim().length > 0
        ? windowLabel.trim()
        : 'main';
    return owner.trim() !== normalizedCurrent;
  }

  async function executeOpenRepoAction(): Promise<void> {
    const capturedGeneration = effectiveRepoGeneration;
    const hasDraftInput = repoPathDraft.trim().length > 0;
    const hasDefaultInput = defaultRepoPath.trim().length > 0;
    // 保留合法前导/尾随空格路径原文（11A P1-10），仅用 trim 判空
    const candidatePath = hasDraftInput
      ? repoPathDraft
      : hasDefaultInput
        ? defaultRepoPath
        : '';

    if (onOpenRepo) {
      const result = await onOpenRepo(hasDraftInput ? repoPathDraft : undefined);
      if (
        !componentDisposed &&
        result &&
        effectiveRepoGeneration === capturedGeneration &&
        !isRepoOwnedByOtherWindow(result.repoId)
      ) {
        onSnapshotUpdated?.(result);
      }
      if (!componentDisposed) {
        repoPathPromptOpen = false;
        if (hasDraftInput) {
          repoPathDraft = '';
        }
      }
      return;
    }

    if (candidatePath.length === 0) {
      repoPathPromptOpen = true;
      return;
    }

    const normalizedWindowLabel =
      typeof windowLabel === 'string' && windowLabel.trim().length > 0
        ? windowLabel.trim()
        : 'main';
    openRepoRequestSeq += 1;
    const requestId = `toolbar-open-${Date.now()}-${openRepoRequestSeq}`;

    // 5.3 节修复：普通打开入口优先经 windowFocusOrOpenRepo 检查目标窗口归属，已归属他窗时仅聚焦原窗绝不串仓
    try {
      const response = await invokeFocusOrOpenRepo({
        path: candidatePath,
        preferredWindowLabel: snapshot === null ? normalizedWindowLabel : null,
        requestId,
      });
      if (componentDisposed) {
        return;
      }
      repoPathPromptOpen = false;
      repoPathDraft = '';
      if (onWindowFocusRepoResult) {
        // 当上层显式接管 WindowFocusResponse 时，由上层统一完成归属判定、提示与快照消费，避免重复触发 onSnapshotUpdated
        onWindowFocusRepoResult(response);
      } else if (
        effectiveRepoGeneration === capturedGeneration &&
        shouldConsumeWindowFocusSnapshot(response, normalizedWindowLabel) &&
        response.snapshot !== null
      ) {
        onSnapshotUpdated?.(response.snapshot);
      }
      return;
    } catch (focusErr) {
      const normalizedErr = normalizeCommandError(focusErr);
      if (!isWindowFocusFallbackError(normalizedErr)) {
        throw normalizedErr;
      }
    }

    // 仅在未实现 window_focus_or_open_repo 的 M1.0 历史测试桩环境回退至 repo_open，并仍校验外部窗口归属防串仓
    const opened = await invokeOpenRepo(candidatePath);
    if (componentDisposed || effectiveRepoGeneration !== capturedGeneration) {
      return;
    }
    repoPathPromptOpen = false;
    repoPathDraft = '';
    if (!isRepoOwnedByOtherWindow(opened.repoId)) {
      onSnapshotUpdated?.(opened);
    }
  }

  async function executeRefreshRepoAction(): Promise<void> {
    const targetRepoId = snapshot?.repoId ?? null;
    if (targetRepoId === null) {
      return;
    }
    const capturedGeneration = effectiveRepoGeneration;
    const capturedStateVersion = snapshot?.stateVersion ?? 0;

    const refreshed = onRefreshRepo
      ? await onRefreshRepo(targetRepoId)
      : await invokeRefreshRepoSnapshot(targetRepoId);
    if (!refreshed) {
      return;
    }

    // 异步刷新回调完成时再次严格核对当前 repoId 与切换代数，杜绝 A 仓迟到快照污染 B 仓
    if (
      !shouldAcceptAsyncRepoSnapshot({
        requestedRepoId: targetRepoId,
        currentRepoId: snapshot?.repoId ?? null,
        capturedGeneration,
        currentGeneration: effectiveRepoGeneration,
        capturedStateVersion,
        receivedSnapshot: refreshed,
        disposed: componentDisposed,
      })
    ) {
      return;
    }

    onSnapshotUpdated?.(refreshed);
  }

  // 自建默认控制器（仅在未外部传入 controller 时消费；延迟至客户端挂载 $effect 再绑定 actionsStore 以确保 SSR 零全局副作用）
  const fallbackController = createToolbarController({
    getContext: () => runtimeContext,
    getWindowLabel: () => windowLabel ?? null,
    getActiveRepoId: () => snapshot?.repoId ?? null,
    getSelectionEpoch: () => effectiveRepoGeneration,
    getRepoGeneration: () => effectiveRepoGeneration,
    getDeliveredWaves: () => effectiveDeliveredWaves,
    getDeliveredActionIds: () => deliveredActionIds,
    isWindowActive: () => effectiveWindowActive,
    isActionAllowedByHost: isActionAllowedByToolbarHost,
    bindStoreImmediately: false,
    onOpenRepo: executeOpenRepoAction,
    onRefreshRepo: executeRefreshRepoAction,
  });

  const activeController = $derived<ToolbarController>(controller ?? fallbackController);

  // 订阅控制器状态并在挂载期间绑定 actionsStore、可选 onOpenQuickly / 分支 / 同步动作与原生菜单 IPC 事件，切换 props 或卸载时立即解绑
  $effect(() => {
    const target = activeController;
    const targetActions = actions;
    const isOwnedFallback = controller === undefined;
    const menuActionIds = nativeMenuActionIds;
    const openQuicklyHandler = onOpenQuickly;
    const fetchHandler = onFetchRepo;
    const pullHandler = onPullRepo;
    const pushHandler = onPushRepo;
    const syncFetchHandler = onSyncFetch;
    const syncPullHandler = onSyncPull;
    const syncPushHandler = onSyncPush;
    const newBranchHandler = onNewBranchAction;
    const checkoutBranchHandler = onCheckoutBranchAction;
    const readyCallback = onControllerReady;

    const unsubscribe = target.subscribe(() => {
      untrack(() => {
        stateTick += 1;
      });
    });
    const unregOpenQuickly =
      isOwnedFallback && openQuicklyHandler !== undefined
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.OPEN_QUICKLY, async () => {
            await openQuicklyHandler();
          })
        : null;
    const unregFetch =
      isOwnedFallback && (fetchHandler !== undefined || syncFetchHandler !== undefined)
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.FETCH, async () => {
            const payload = pendingSyncFetchPayload;
            pendingSyncFetchPayload = null;
            if (payload !== null && syncFetchHandler !== undefined) {
              lastSyncFetchResult = await syncFetchHandler(payload);
              return;
            }
            if (fetchHandler !== undefined) {
              await fetchHandler();
              return;
            }
            if (syncFetchHandler !== undefined && snapshot !== null) {
              lastSyncFetchResult = await syncFetchHandler({
                repoId: snapshot.repoId,
                remoteName: null,
                prune: false,
                authMode: 'foregroundInteractive',
                expectedStateVersion: snapshot.stateVersion,
              });
            }
          })
        : null;
    const unregPull =
      isOwnedFallback && (pullHandler !== undefined || syncPullHandler !== undefined)
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.PULL, async () => {
            const payload = pendingSyncPullPayload;
            pendingSyncPullPayload = null;
            if (payload !== null && syncPullHandler !== undefined) {
              lastSyncPullResult = await syncPullHandler(payload);
              return;
            }
            if (pullHandler !== undefined) {
              await pullHandler();
              return;
            }
            if (syncPullHandler !== undefined && snapshot !== null) {
              lastSyncPullResult = await syncPullHandler({
                repoId: snapshot.repoId,
                remoteName: null,
                // C-R1-P1-01：普通 Pull 绝不把本地分支短名拼入 branchName，保留无参上游解析以尊重异名跟踪分支
                branchName: null,
                strategy: pullStrategy ?? 'merge',
                authMode: 'foregroundInteractive',
                expectedStateVersion: snapshot.stateVersion,
              });
            }
          })
        : null;
    const unregPush =
      isOwnedFallback && (pushHandler !== undefined || syncPushHandler !== undefined)
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.PUSH, async () => {
            const payload = pendingSyncPushPayload;
            pendingSyncPushPayload = null;
            if (payload !== null && syncPushHandler !== undefined) {
              // C-R1-P0-03：普通 Push 未经用户显式选定远端时必须传递 remoteName: null，统一交由后端解析 pushRemote/pushDefault/remote
              lastSyncPushResult = await syncPushHandler({
                ...payload,
                remoteName: null,
              });
              return;
            }
            if (pushHandler !== undefined) {
              await pushHandler();
              return;
            }
            if (syncPushHandler !== undefined && snapshot !== null) {
              lastSyncPushResult = await syncPushHandler({
                repoId: snapshot.repoId,
                remoteName: null,
                branchName: null,
                setUpstream: false,
                publish: false,
                authMode: 'foregroundInteractive',
                expectedStateVersion: snapshot.stateVersion,
              });
            }
          })
        : null;
    const unregNewBranch =
      isOwnedFallback && newBranchHandler !== undefined
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.NEW_BRANCH, async () => {
            await newBranchHandler();
          })
        : null;
    const unregCheckoutBranch =
      isOwnedFallback && checkoutBranchHandler !== undefined
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.CHECKOUT_BRANCH, async () => {
            await checkoutBranchHandler();
          })
        : null;
    const unbindStore = isOwnedFallback
      ? target.bindActionsStore(targetActions)
      : null;

    untrack(() => {
      readyCallback?.(target);
    });

    let active = true;
    let unbindMenu: (() => void) | null = null;
    if (bindNativeMenu && !target.getState().nativeMenuBound) {
      void target
        .bindNativeMenuEvents(menuActionIds)
        .then((release) => {
          if (!active) {
            release();
            return;
          }
          unbindMenu = release;
        })
        .catch(() => {
          // 监听注册失败已由 bindNativeMenuEvents 回滚并记录脱敏错误，此处显式消化拒绝防未捕获异常
        });
    }

    return () => {
      active = false;
      untrack(() => {
        readyCallback?.(null);
      });
      unsubscribe();
      unbindMenu?.();
      unbindMenu = null;
      unbindStore?.();
      unregOpenQuickly?.();
      unregFetch?.();
      unregPull?.();
      unregPush?.();
      unregNewBranch?.();
      unregCheckoutBranch?.();
    };
  });

  // 仅在组件真正卸载时销毁内部自建控制器，避免 props 更新时提前 dispose
  onDestroy(() => {
    componentDisposed = true;
    fallbackController.dispose();
  });

  const controllerState = $derived.by<ToolbarControllerState>(() => {
    void stateTick;
    return activeController.getState();
  });

  const buttonDescriptors = $derived.by<ToolbarButtonDescriptor[]>(() => {
    void stateTick;
    return buildToolbarButtonDescriptors(runtimeContext, {
      deliveredWaves: effectiveDeliveredWaves,
      deliveredActionIds,
      inFlightActionIds: new Set(controllerState.inFlightActionIds),
      hasHandler: (actionId) => activeController.hasHandler(actionId),
      platform,
    });
  });

  const effectiveActivity = $derived<ToolbarActivitySummary>(
    activitySummary ?? {
      runningCount: isBusy ? 1 : 0,
      failedCount: controllerState.lastError ? 1 : 0,
      activeTitle: isBusy ? 'Working...' : null,
      hasRunning: isBusy,
      hasFailure: controllerState.lastError !== null,
    },
  );

  const M11C_REPLACED_ACTION_IDS: ReadonlySet<string> = new Set([
    TOOLBAR_ACTION_IDS.FETCH,
    TOOLBAR_ACTION_IDS.PULL,
    TOOLBAR_ACTION_IDS.PUSH,
    TOOLBAR_ACTION_IDS.NEW_BRANCH,
  ]);

  const leadingButtonDescriptors = $derived<ToolbarButtonDescriptor[]>(
    buttonDescriptors.filter(
      (btn) =>
        btn.actionId === TOOLBAR_ACTION_IDS.OPEN_REPO ||
        btn.actionId === TOOLBAR_ACTION_IDS.REFRESH,
    ),
  );

  const trailingButtonDescriptors = $derived<ToolbarButtonDescriptor[]>(
    buttonDescriptors.filter(
      (btn) =>
        btn.actionId !== TOOLBAR_ACTION_IDS.OPEN_REPO &&
        btn.actionId !== TOOLBAR_ACTION_IDS.REFRESH &&
        !M11C_REPLACED_ACTION_IDS.has(btn.actionId),
    ),
  );

  async function handleM11cSyncFetch(
    payload: SyncFetchTriggerPayload,
  ): Promise<SyncOperationResponse | null | void> {
    if (controller !== undefined && onSyncFetch !== undefined) {
      return await onSyncFetch(payload);
    }
    pendingSyncFetchPayload = payload;
    lastSyncFetchResult = undefined;
    try {
      const outcome = await activeController.triggerFromButton(
        TOOLBAR_ACTION_IDS.FETCH,
        {
          contextOverride: runtimeContext,
          platform,
        },
      );
      if (!outcome.executed && outcome.error !== undefined) {
        // 错误交由 Sync.svelte 专属脱敏横幅展示，避免工具栏底部重复渲染双条错误
        activeController.clearError();
        throw outcome.error;
      }
      return lastSyncFetchResult;
    } finally {
      pendingSyncFetchPayload = null;
      lastSyncFetchResult = undefined;
    }
  }

  async function handleM11cSyncPull(
    payload: SyncPullTriggerPayload,
  ): Promise<SyncOperationResponse | null | void> {
    if (controller !== undefined && onSyncPull !== undefined) {
      return await onSyncPull(payload);
    }
    pendingSyncPullPayload = payload;
    lastSyncPullResult = undefined;
    try {
      const outcome = await activeController.triggerFromButton(
        TOOLBAR_ACTION_IDS.PULL,
        {
          contextOverride: runtimeContext,
          platform,
        },
      );
      if (!outcome.executed && outcome.error !== undefined) {
        activeController.clearError();
        throw outcome.error;
      }
      return lastSyncPullResult;
    } finally {
      pendingSyncPullPayload = null;
      lastSyncPullResult = undefined;
    }
  }

  // Unborn / Detached HEAD 时交由 Push.svelte 自身输出明确原因文案，避免被笼统的 canPush=false 提前覆盖（P2-04）
  const pushCanOverrideForChild = $derived<boolean | undefined>(
    canPush === false &&
      snapshot !== null &&
      (snapshot.headKind === 'Unborn' ||
        snapshot.headKind === 'Detached' ||
        snapshot.headOid === null)
      ? undefined
      : canPush,
  );

  async function handleM11cSyncPush(
    payload: PushTriggerPayload,
  ): Promise<SyncOperationResponse | null | void> {
    // C-R1-P0-03：工具栏普通 Push 未经用户明确选定远端时统一传递 remoteName: null，与菜单 Push 行为 100% 一致
    const normalizedPayload: PushTriggerPayload = {
      ...payload,
      remoteName: null,
    };
    if (controller !== undefined && onSyncPush !== undefined) {
      return await onSyncPush(normalizedPayload);
    }
    pendingSyncPushPayload = normalizedPayload;
    lastSyncPushResult = undefined;
    try {
      const outcome = await activeController.triggerFromButton(
        TOOLBAR_ACTION_IDS.PUSH,
        {
          contextOverride: runtimeContext,
          platform,
        },
      );
      if (!outcome.executed && outcome.error !== undefined) {
        activeController.clearError();
        throw outcome.error;
      }
      return lastSyncPushResult;
    } finally {
      pendingSyncPushPayload = null;
      lastSyncPushResult = undefined;
    }
  }

  function handleButtonClick(actionId: string): void {
    void activeController.triggerFromButton(actionId, {
      contextOverride: runtimeContext,
      platform,
    });
  }

  function handleActivityToggleClick(): void {
    onToggleActivity?.(!activityOpen);
  }

  function handlePathPromptSubmit(event: SubmitEvent): void {
    event.preventDefault();
    if (repoPathDraft.trim().length === 0) {
      return;
    }
    void activeController.triggerFromButton(TOOLBAR_ACTION_IDS.OPEN_REPO, {
      contextOverride: runtimeContext,
      platform,
    });
  }
</script>

<header
  class="turret-toolbar-root"
  data-testid="toolbar-root"
  data-has-repo={repoSummary.hasRepo ? 'true' : 'false'}
  data-busy={isBusy ? 'true' : 'false'}
  data-focus-scope={runtimeContext.focusScope}
>
  <!-- 左侧：应用标识与当前仓库/分支摘要 -->
  <div class="toolbar-repo-summary" data-testid="toolbar-repo-summary">
    <span class="toolbar-brand">Turret</span>
    <span
      class="repo-name"
      data-testid="toolbar-repo-name"
      title={repoSummary.worktreePath ?? '未打开本地仓库'}
    >
      {repoSummary.repoName}
    </span>

    {#if repoSummary.headLabel}
      <span
        class={[
          'repo-head-badge',
          repoSummary.headKind === 'Detached' && 'repo-head-badge-warning',
        ]}
        data-testid="toolbar-head-badge"
      >
        {repoSummary.headLabel}
      </span>
    {/if}

    {#if repoSummary.operationLabel}
      <span class="repo-op-badge" data-testid="toolbar-operation-badge">
        {repoSummary.operationLabel}
      </span>
    {/if}

    {#if repoSummary.conflictCount > 0}
      <span class="repo-conflict-badge" data-testid="toolbar-conflict-badge">
        冲突 {repoSummary.conflictCount}
      </span>
    {/if}
  </div>

  <!-- 中间：同源动作工具栏按钮组（11C 模式下挂接 Branch / Sync / Push 组合控件，保持 10E.3 按钮兼容） -->
  <div class="toolbar-action-group" role="toolbar" aria-label="仓库操作工具栏">
    {#if useM11cControls}
      {#each leadingButtonDescriptors as btn (btn.actionId)}
        <button
          type="button"
          class={[
            'toolbar-btn',
            btn.actionId === TOOLBAR_ACTION_IDS.OPEN_REPO && 'toolbar-btn-primary',
          ]}
          data-testid={btn.testId}
          data-action-id={btn.actionId}
          data-disabled-reason={btn.disabledReason ?? ''}
          disabled={!btn.enabled}
          aria-disabled={!btn.enabled ? 'true' : undefined}
          aria-busy={btn.inFlight ? 'true' : undefined}
          title={btn.title}
          onclick={() => handleButtonClick(btn.actionId)}
        >
          <span>{btn.label}</span>
          {#if btn.inFlight}
            <span class="btn-busy-dot" aria-hidden="true">…</span>
          {/if}
        </button>
      {/each}

      {#key snapshot?.repoId ?? '__no_repo__'}
        <div class="toolbar-m11c-controls" data-testid="toolbar-m11c-controls">
          <Branch
            {snapshot}
            refs={refs ?? null}
            {actions}
            focusScope={runtimeContext.focusScope}
            isTextInputFocused={runtimeContext.isTextInputFocused}
            deliveredWaves={effectiveDeliveredWaves}
            {deliveredActionIds}
            {isBusy}
            createDialogOpen={branchCreateDialogOpen}
            defaultStartPoint={branchDefaultStartPoint}
            {platform}
            {onCheckoutBranch}
            {onCreateBranch}
            onCreateDialogOpenChange={onBranchCreateDialogOpenChange}
          />

          <Sync
            {snapshot}
            refs={refs ?? null}
            {upstreamStatus}
            syncState={syncState ?? null}
            {pullStrategy}
            {actions}
            focusScope={runtimeContext.focusScope}
            isTextInputFocused={runtimeContext.isTextInputFocused}
            deliveredWaves={effectiveDeliveredWaves}
            {deliveredActionIds}
            {isBusy}
            {canFetch}
            {canPull}
            {platform}
            onFetch={handleM11cSyncFetch}
            onPull={handleM11cSyncPull}
            {onPullStrategyChange}
            onCancel={onCancelSync}
            onDismissError={onDismissSyncError}
          />

          <Push
            {snapshot}
            refs={refs ?? null}
            {upstreamStatus}
            pushState={syncState ?? null}
            {rejectedNonFastForward}
            {nonFastForwardDetail}
            {actions}
            focusScope={runtimeContext.focusScope}
            isTextInputFocused={runtimeContext.isTextInputFocused}
            deliveredWaves={effectiveDeliveredWaves}
            {deliveredActionIds}
            {isBusy}
            canPush={pushCanOverrideForChild}
            {platform}
            onPush={handleM11cSyncPush}
            onCancel={onCancelSync}
            onRequestPull={onRequestPullAfterNff}
            onDismissError={onDismissSyncError}
          />
        </div>
      {/key}

      {#each trailingButtonDescriptors as btn (btn.actionId)}
        <button
          type="button"
          class="toolbar-btn"
          data-testid={btn.testId}
          data-action-id={btn.actionId}
          data-disabled-reason={btn.disabledReason ?? ''}
          disabled={!btn.enabled}
          aria-disabled={!btn.enabled ? 'true' : undefined}
          aria-busy={btn.inFlight ? 'true' : undefined}
          title={btn.title}
          onclick={() => handleButtonClick(btn.actionId)}
        >
          <span>{btn.label}</span>
          {#if btn.inFlight}
            <span class="btn-busy-dot" aria-hidden="true">…</span>
          {/if}
        </button>
      {/each}
    {:else}
      {#each buttonDescriptors as btn (btn.actionId)}
        <button
          type="button"
          class={[
            'toolbar-btn',
            btn.actionId === TOOLBAR_ACTION_IDS.OPEN_REPO && 'toolbar-btn-primary',
          ]}
          data-testid={btn.testId}
          data-action-id={btn.actionId}
          data-disabled-reason={btn.disabledReason ?? ''}
          disabled={!btn.enabled}
          aria-disabled={!btn.enabled ? 'true' : undefined}
          aria-busy={btn.inFlight ? 'true' : undefined}
          title={btn.title}
          onclick={() => handleButtonClick(btn.actionId)}
        >
          <span>{btn.label}</span>
          {#if btn.inFlight}
            <span class="btn-busy-dot" aria-hidden="true">…</span>
          {/if}
        </button>
      {/each}
    {/if}
  </div>

  <!-- 右侧：非阻塞活动输出面板开关与运行状态徽章 -->
  <div class="toolbar-activity-area">
    <button
      type="button"
      class={[
        'activity-toggle-btn',
        activityOpen && 'activity-toggle-btn-open',
        effectiveActivity.hasRunning && 'activity-toggle-btn-running',
        !effectiveActivity.hasRunning &&
          effectiveActivity.hasFailure &&
          'activity-toggle-btn-failed',
      ]}
      data-testid="toolbar-activity-toggle"
      aria-expanded={activityOpen}
      aria-pressed={activityOpen}
      aria-controls={activityControlsId}
      title={activityOpen ? '收起活动输出面板' : '展开活动输出面板'}
      onclick={handleActivityToggleClick}
    >
      <span class="activity-toggle-label">Activity</span>
      {#if effectiveActivity.hasRunning}
        <span
          class="activity-count-badge activity-count-running"
          data-testid="toolbar-activity-running-badge"
          aria-live="polite"
        >
          运行中 {effectiveActivity.runningCount}
        </span>
      {:else if effectiveActivity.hasFailure}
        <span
          class="activity-count-badge activity-count-failed"
          data-testid="toolbar-activity-failed-badge"
          aria-live="polite"
        >
          失败 {effectiveActivity.failedCount}
        </span>
      {:else}
        <span class="activity-idle-label" data-testid="toolbar-activity-idle">
          Idle
        </span>
      {/if}
    </button>
  </div>
</header>

{#if repoPathPromptOpen}
  <form
    class="toolbar-path-prompt"
    data-testid="toolbar-open-repo-prompt"
    onsubmit={handlePathPromptSubmit}
  >
    <input
      type="text"
      class="toolbar-path-input"
      data-testid="toolbar-open-repo-input"
      aria-label="本地仓库目录路径"
      placeholder="输入本地 Git 仓库路径，例如 /path/to/repo"
      value={repoPathDraft}
      oninput={(e) => { repoPathDraft = e.currentTarget.value; }}
    />
    <button
      type="submit"
      class="toolbar-btn toolbar-btn-primary"
      data-testid="toolbar-open-repo-confirm"
      disabled={repoPathDraft.trim().length === 0}
    >
      打开
    </button>
    <button
      type="button"
      class="toolbar-btn"
      data-testid="toolbar-open-repo-cancel"
      onclick={() => {
        repoPathPromptOpen = false;
      }}
    >
      取消
    </button>
  </form>
{/if}

{#if controllerState.lastError}
  <div
    class="toolbar-error-strip"
    role="alert"
    data-testid="toolbar-error-banner"
    data-error-code={controllerState.lastError.code}
  >
    <span>[{controllerState.lastError.code}] {controllerState.lastError.message}</span>
    <button
      type="button"
      class="toolbar-btn"
      data-testid="toolbar-error-dismiss"
      onclick={() => activeController.clearError()}
    >
      关闭
    </button>
  </div>
{/if}

<style>
  .turret-toolbar-root {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--space-3);
    min-height: var(--toolbar-height);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    color: var(--text-primary);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    flex-shrink: 0;
  }

  .toolbar-repo-summary {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    flex: 1;
  }

  .toolbar-brand {
    font-size: var(--font-size-md);
    font-weight: 600;
    white-space: nowrap;
  }

  .repo-name {
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .repo-head-badge,
  .repo-op-badge,
  .repo-conflict-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .repo-head-badge {
    background: var(--bg-surface);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .repo-head-badge-warning,
  .repo-op-badge {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .repo-conflict-badge {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .toolbar-action-group {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .toolbar-m11c-controls {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-2);
    min-width: 0;
  }

  .toolbar-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .toolbar-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .toolbar-btn:focus-visible,
  .activity-toggle-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .toolbar-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .toolbar-btn-primary {
    border-color: var(--accent-primary);
  }

  .btn-busy-dot {
    font-family: var(--font-mono);
  }

  .toolbar-activity-area {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .activity-toggle-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .activity-toggle-btn:hover {
    background: var(--bg-surface-hover);
  }

  .activity-toggle-btn-open {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .activity-toggle-btn-running {
    border-color: var(--status-warning-text);
  }

  .activity-toggle-btn-failed {
    border-color: var(--status-error-text);
  }

  .activity-toggle-label {
    font-weight: 600;
  }

  .activity-count-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .activity-count-running {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .activity-count-failed {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .activity-idle-label {
    color: var(--text-muted);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .toolbar-path-prompt {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .toolbar-path-input {
    flex: 1;
    min-width: 0;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    user-select: text;
    -webkit-user-select: text;
  }

  .toolbar-path-input:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .toolbar-error-strip {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
  }
</style>
