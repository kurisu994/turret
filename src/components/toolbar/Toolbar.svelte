<script module lang="ts">
  import type { ActionRuntimeContext } from '$lib/actions';
  import { actionsStore } from '$stores/actions.svelte';
  import {
    detectKeyboardPlatform,
    type DeliveredWavesOption,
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
    splitSlashedBranchDisplay,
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
    buildToolbarRepoSummary, splitSlashedBranchDisplay, formatToolbarShortcutLabel, evaluateToolbarActionEnablement,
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
  // 顶部工具栏入口：维护仓库代次与窗口活动态、装配同源动作控制器并组合摘要区/动作组/活动开关/反馈条
  import { onDestroy, untrack } from 'svelte';
  import ToolbarActionGroup from './ToolbarActionGroup.svelte';
  import ToolbarActivityToggle from './ToolbarActivityToggle.svelte';
  import ToolbarFeedbackBars from './ToolbarFeedbackBars.svelte';
  import ToolbarRepoSummaryView from './ToolbarRepoSummary.svelte';
  import { createToolbarDockedFeedbackState } from './Toolbar.feedbackState.svelte';
  import {
    executeToolbarOpenRepo,
    executeToolbarRefreshRepo,
    isToolbarActionAllowedByHost,
    resolvePushCanOverrideForChild,
  } from './Toolbar.host';
  import { createToolbarM11cSyncBridge } from './Toolbar.m11cBridge';
  import {
    TOOLBAR_M11C_REPLACED_ACTION_IDS,
    type ToolbarProps,
  } from './Toolbar.props';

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
    nonFastForwardRefreshFailed = false,
    nonFastForwardRefreshError = null,
    nonFastForwardRefreshStatus = undefined,
    branchCreateDialogOpen = undefined,
    branchCreateOpenToken = 0,
    branchDefaultStartPoint = null,
    branchDefaultStartPointKind = 'auto',
    branchDefaultName = null,
    branchDefaultTrackUpstream = false,
    branchDefaultUpstreamLabel = null,
    canFetch = undefined,
    canPull = undefined,
    canPush = undefined,
    canNewBranch = undefined,
    canCheckoutBranch = undefined,
    canUndo = undefined,
    undoDepth = 0,
    undoSummary = null,
    undoStateLoading = false,
    undoStateError = null,
    undoStateStatus = undefined,
    undoTooltip = null,
    isUndoPreviewOpen = false,
    isModalOpen = false,
    needsRecovery = false,
    allowFetchDuringRecovery = false,
    isWorkingCopyWriteBlocked = false,
    isSyncWriteBlocked = undefined,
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
    onStashSaveAction,
    onUndoAction,
    onRetryUndoState,
    onOpenForcePushDialog,
    canForcePushWithLease = undefined,
    forcePushDisabledReason = null,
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
    activeView = undefined,
    viewNavigation = undefined,
  }: ToolbarProps = $props();

  let stateTick = $state<number>(0);
  let repoPathPromptOpen = $state<boolean>(false);
  let repoPathDraft = $state<string>('');
  let internalRepoGeneration = $state<number>(1);
  let lastObservedRepoId: string | null | undefined = undefined;
  let lastObservedFeedbackScope: { repoId: string | null; generation: number } | null = null;
  let windowFocused = $state<boolean>(
    typeof document !== 'undefined' && typeof document.hasFocus === 'function'
      ? document.hasFocus()
      : true,
  );
  let componentDisposed = false;
  let openRepoRequestSeq = 0;

  const effectiveRepoGeneration = $derived<number>(
    selectionEpoch !== undefined
      ? selectionEpoch
      : repoGeneration !== undefined
        ? repoGeneration
        : internalRepoGeneration,
  );

  const m11cSyncBridge = createToolbarM11cSyncBridge();

  const dockedFeedback = createToolbarDockedFeedbackState({
    getEnabled: () => useM11cControls,
    getSnapshot: () => snapshot,
    getSelectionGeneration: () => effectiveRepoGeneration,
    getSyncState: () => syncState ?? null,
    getRejectedNonFastForward: () => rejectedNonFastForward,
    getNonFastForwardDetail: () => nonFastForwardDetail,
    getNonFastForwardRefreshFailed: () => nonFastForwardRefreshFailed,
    getNonFastForwardRefreshError: () => nonFastForwardRefreshError,
    getNonFastForwardRefreshStatus: () => nonFastForwardRefreshStatus,
    getOnCancelSync: () => onCancelSync,
    getOnDismissSyncError: () => onDismissSyncError,
  });

  // 客户端响应外部同步/拒推/错误状态变化，收敛外置反馈条的关闭与取消中标记（SSR 自动跳过）
  $effect(() => {
    dockedFeedback.syncExternalState();
  });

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

  // 仓库 ID 或有效选择代次（含 A→B→A 回到同名仓但代次递增）任一变化时，立即重置外置本地反馈并作废旧会话回写
  $effect(() => {
    const nextRepoId = snapshot?.repoId ?? null;
    const nextGen = effectiveRepoGeneration;
    if (lastObservedFeedbackScope === null) {
      lastObservedFeedbackScope = { repoId: nextRepoId, generation: nextGen };
      return;
    }
    if (
      lastObservedFeedbackScope.repoId !== nextRepoId ||
      lastObservedFeedbackScope.generation !== nextGen
    ) {
      lastObservedFeedbackScope = { repoId: nextRepoId, generation: nextGen };
      untrack(() => {
        dockedFeedback.resetOnRepoSwitch();
        if (controller === undefined) {
          fallbackController.clearError();
        }
        // 切仓或选择代次变化时强制刷新控制器快照派生，避免旧仓在途动作残留到新仓工具栏按钮状态
        stateTick += 1;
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

  const runtimeContext = $derived.by<ActionRuntimeContext>(() => {
    const currentSnapshot = snapshot;
    return {
      focusScope: focusScope ?? actions.activeFocusScope,
      isTextInputFocused: isTextInputFocused ?? actions.isTextInputFocused,
      hasRepo: currentSnapshot !== null,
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
    isActionAllowedByHost: (actionId) =>
      isToolbarActionAllowedByHost(actionId, {
        snapshot,
        canFetch,
        canPull,
        canPush,
        canNewBranch,
        canCheckoutBranch,
        canUndo,
        isUndoPreviewOpen,
        isModalOpen,
        needsRecovery,
        allowFetchDuringRecovery,
        isWorkingCopyWriteBlocked,
        isSyncWriteBlocked,
      }),
    isErrorOperationIdValid: (actionId, errorOperationId) => {
      if (
        actionId !== TOOLBAR_ACTION_IDS.FETCH &&
        actionId !== TOOLBAR_ACTION_IDS.PULL &&
        actionId !== TOOLBAR_ACTION_IDS.PUSH
      ) {
        return true;
      }
      const currentSync = syncState ?? null;
      if (currentSync === null) {
        return true;
      }
      const currentOpId =
        currentSync.operationId ?? currentSync.lastOperationId ?? null;
      return currentOpId === null || currentOpId === errorOperationId;
    },
    bindStoreImmediately: false,
    onOpenRepo: () => {
      if (isUndoPreviewOpen) {
        return;
      }
      return executeToolbarOpenRepo({
        getSnapshot: () => snapshot,
        getRepoGeneration: () => effectiveRepoGeneration,
        isDisposed: () => componentDisposed,
        getWindowLabel: () => windowLabel,
        getOpenWindowsByRepoId: () => openWindowsByRepoId,
        getRepoPathDraft: () => repoPathDraft,
        setRepoPathDraft: (next) => {
          repoPathDraft = next;
        },
        setRepoPathPromptOpen: (open) => {
          repoPathPromptOpen = open;
        },
        getDefaultRepoPath: () => defaultRepoPath,
        nextRequestSeq: () => {
          openRepoRequestSeq += 1;
          return openRepoRequestSeq;
        },
        onOpenRepo,
        onWindowFocusRepoResult,
        onSnapshotUpdated,
      });
    },
    onRefreshRepo: () =>
      executeToolbarRefreshRepo({
        getSnapshot: () => snapshot,
        getRepoGeneration: () => effectiveRepoGeneration,
        isDisposed: () => componentDisposed,
        onRefreshRepo,
        onSnapshotUpdated,
      }),
  });

  const activeController = $derived<ToolbarController>(controller ?? fallbackController);

  // 订阅控制器状态并在挂载期间绑定 actionsStore、可选 onOpenQuickly / 分支 / 同步动作，切换 props 或卸载时立即解绑
  $effect(() => {
    const target = activeController;
    const targetActions = actions;
    const isOwnedFallback = controller === undefined;
    const openQuicklyHandler = onOpenQuickly;
    const fetchHandler = onFetchRepo;
    const pullHandler = onPullRepo;
    const pushHandler = onPushRepo;
    const syncFetchHandler = onSyncFetch;
    const syncPullHandler = onSyncPull;
    const syncPushHandler = onSyncPush;
    const newBranchHandler = onNewBranchAction;
    const checkoutBranchHandler = onCheckoutBranchAction;
    const stashSaveHandler = onStashSaveAction;
    const undoHandler = onUndoAction;
    const readyCallback = onControllerReady;

    const unsubscribe = target.subscribe(() => {
      untrack(() => {
        stateTick += 1;
      });
    });
    const unregOpenQuickly =
      isOwnedFallback && openQuicklyHandler !== undefined
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.OPEN_QUICKLY, async () => {
            if (isModalOpen) {
              return;
            }
            await openQuicklyHandler();
          })
        : null;
    const unregSyncHandlers = isOwnedFallback
      ? m11cSyncBridge.registerOwnedHandlers({
          target,
          getSnapshot: () => snapshot,
          getPullStrategy: () => pullStrategy,
          fetchHandler,
          pullHandler,
          pushHandler,
          syncFetchHandler,
          syncPullHandler,
          syncPushHandler,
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
    const unregStashSave =
      isOwnedFallback && stashSaveHandler !== undefined
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.STASH_SAVE, async () => {
            await stashSaveHandler();
          })
        : null;
    const unregUndo =
      isOwnedFallback && undoHandler !== undefined
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.UNDO, () => {
            // W1B-R1-P2-01：同步发起打开撤销预览而不等待挂起预览 IPC，取消后立即可重新触发
            void undoHandler();
          })
        : null;
    const unbindStore = isOwnedFallback
      ? target.bindActionsStore(targetActions)
      : null;

    untrack(() => {
      readyCallback?.(target);
    });

    return () => {
      untrack(() => {
        readyCallback?.(null);
      });
      unsubscribe();
      unbindStore?.();
      unregOpenQuickly?.();
      unregSyncHandlers?.();
      unregNewBranch?.();
      unregCheckoutBranch?.();
      unregStashSave?.();
      unregUndo?.();
    };
  });

  // 独立维护原生菜单 IPC 监听生命周期：使用非响应式 isNativeMenuBound() + untrack()，
  // 彻底与仓库快照和业务回调解耦，确保切仓与高频快照更新不触发重复解绑或事件丢失窗口（R3-P2-08）
  $effect(() => {
    const target = activeController;
    const shouldBind = bindNativeMenu;
    const menuActionIds = nativeMenuActionIds;

    if (!shouldBind) {
      return;
    }

    const alreadyBound = untrack(() =>
      typeof target.isNativeMenuBound === 'function'
        ? target.isNativeMenuBound()
        : target.getState().nativeMenuBound,
    );
    if (alreadyBound) {
      return;
    }

    let active = true;
    let unbindMenu: (() => void) | null = null;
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

    return () => {
      active = false;
      unbindMenu?.();
      unbindMenu = null;
    };
  });

  // 仅在组件真正卸载时销毁内部自建控制器，避免 props 更新时提前 dispose
  onDestroy(() => {
    componentDisposed = true;
    fallbackController.dispose();
  });

  const controllerState = $derived.by<ToolbarControllerState>(() => {
    void stateTick;
    void (snapshot?.repoId ?? null);
    void effectiveRepoGeneration;
    return activeController.getState();
  });

  const buttonDescriptors = $derived.by<ToolbarButtonDescriptor[]>(() => {
    void stateTick;
    const hostGuardParams = {
      snapshot,
      canFetch,
      canPull,
      canPush,
      canNewBranch,
      canCheckoutBranch,
      canUndo,
      isUndoPreviewOpen,
      isModalOpen,
      needsRecovery,
      allowFetchDuringRecovery,
      isWorkingCopyWriteBlocked,
      isSyncWriteBlocked,
    };
    return buildToolbarButtonDescriptors(runtimeContext, {
      deliveredWaves: effectiveDeliveredWaves,
      deliveredActionIds,
      inFlightActionIds: new Set(controllerState.inFlightActionIds),
      hasHandler: (actionId) => activeController.hasHandler(actionId),
      isActionAllowedByHost: (actionId) =>
        isToolbarActionAllowedByHost(actionId, hostGuardParams),
      platform,
    });
  });

  const effectiveActivity = $derived<ToolbarActivitySummary>(
    activitySummary ?? {
      runningCount: isBusy ? 1 : 0,
      conflictCount: 0,
      failedCount: controllerState.lastError ? 1 : 0,
      activeTitle: isBusy ? 'Working...' : null,
      hasRunning: isBusy,
      hasConflict: false,
      hasFailure: controllerState.lastError !== null,
    },
  );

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
        !TOOLBAR_M11C_REPLACED_ACTION_IDS.has(btn.actionId),
    ),
  );

  // R3-P1-05 / W3B-R1-P1-05：恢复锁、工作副本危险确认模态（hunkDiscardDialogOpen / fileDiscardDialogOpen）或兼容写阻断生效期间，
  // 同步禁用 Pull / Push 及拒推横幅「先 Pull 整合」按钮，同时保持 Refresh 可用；
  // 仅在强推远端不确定态恢复锁（allowFetchDuringRecovery === true）且无模态/忙碌阻断时保持只读 Fetch 可用供远端核验。
  const effectiveSyncWriteBlocked = $derived<boolean>(
    isSyncWriteBlocked !== undefined
      ? isSyncWriteBlocked || needsRecovery
      : isWorkingCopyWriteBlocked || isModalOpen || needsRecovery,
  );

  const effectiveCanFetch = $derived<boolean | undefined>(
    allowFetchDuringRecovery && needsRecovery && !isModalOpen && !isBusy
      ? canFetch
      : effectiveSyncWriteBlocked
        ? false
        : canFetch,
  );

  const effectiveCanPull = $derived<boolean | undefined>(
    effectiveSyncWriteBlocked ? false : canPull,
  );

  const effectiveCanPush = $derived<boolean | undefined>(
    effectiveSyncWriteBlocked ? false : canPush,
  );

  const effectiveCanForcePushWithLease = $derived<boolean | undefined>(
    effectiveSyncWriteBlocked || needsRecovery
      ? false
      : canForcePushWithLease,
  );

  const effectiveForcePushDisabledReason = $derived<string | null>(
    needsRecovery
      ? '仓库处于写后待恢复状态，请先点击刷新核对后再执行安全强制推送'
      : effectiveSyncWriteBlocked
        ? '当前有同步/写操作进行中或危险确认框已打开，已暂停安全强制推送'
        : forcePushDisabledReason,
  );

  const pushCanOverrideForChild = $derived<boolean | undefined>(
    resolvePushCanOverrideForChild(effectiveCanPush, snapshot),
  );

  const pullAfterNffDisabled = $derived<boolean>(
    effectiveSyncWriteBlocked || isModalOpen || isBusy,
  );

  const pullAfterNffDisabledReason = $derived<string | null>(
    needsRecovery
      ? '仓库处于写后待恢复状态，请先点击刷新核对后再执行 Pull 整合'
      : isModalOpen
        ? '当前有确认对话框或模态面板处于打开状态，已暂停 Pull 整合'
        : effectiveSyncWriteBlocked
          ? '当前有仓库写操作进行中或写入口已锁定，请稍候'
          : isBusy
            ? '当前有仓库写操作进行中或写入口已锁定，请稍候'
            : null,
  );

  const undoButton = $derived.by(() => {
    if (onUndoAction === undefined) {
      return null;
    }
    const shortcutLabel = platform === 'macos' ? 'Cmd+Z' : 'Ctrl+Z';
    const inFlight = controllerState.inFlightActionIds.includes(
      TOOLBAR_ACTION_IDS.UNDO,
    );
    const state: 'loading' | 'error' | 'empty' | 'ready' =
      undoStateLoading || undoStateStatus === 'loading'
        ? 'loading'
        : undoStateError !== null || undoStateStatus === 'error'
          ? 'error'
          : canUndo === true
            ? 'ready'
            : 'empty';
    const enabled =
      state === 'ready' &&
      snapshot !== null &&
      !isBusy &&
      !isModalOpen &&
      !needsRecovery &&
      !isWorkingCopyWriteBlocked &&
      !inFlight;
    const retryableError =
      state === 'error' &&
      snapshot !== null &&
      !isBusy &&
      !isModalOpen &&
      !needsRecovery &&
      onRetryUndoState !== undefined;
    const fallbackTitle =
      state === 'loading'
        ? `撤销 (${shortcutLabel}) — 正在查询撤销栈状态…`
        : state === 'error'
          ? `撤销状态查询失败（${undoStateError?.code ?? 'Unknown'}）：${undoStateError?.message ?? '无法读取撤销栈状态'} — 点击重新查询`
          : enabled
            ? undoSummary
              ? `撤销：${undoSummary} (${shortcutLabel})`
              : `撤销 (${shortcutLabel})`
            : `撤销 (${shortcutLabel}) — 当前没有可撤销的本地操作`;
    return {
      state,
      enabled,
      retryableError,
      title: undoTooltip ?? fallbackTitle,
      depth: undoDepth,
      summary: undoSummary,
      inFlight,
      shortcutLabel,
    };
  });

  const openQuicklyShortcutLabel = $derived<string>(
    platform === 'macos' ? 'Cmd+Shift+O' : 'Ctrl+O',
  );

  const canTriggerQuickSwitch = $derived.by<boolean>(() => {
    void stateTick;
    return (
      onOpenQuickly !== undefined ||
      activeController.hasHandler(TOOLBAR_ACTION_IDS.OPEN_QUICKLY)
    );
  });

  function handleButtonClick(actionId: string): void {
    void activeController.triggerFromButton(actionId, {
      contextOverride: runtimeContext,
      platform,
    });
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
  data-active-view={activeView ?? undefined}
>
  <!-- 左区：当前仓库与分支/状态常驻摘要（点击仓库名称唤起快速切换面板） -->
  <ToolbarRepoSummaryView
    {repoSummary}
    relaxedWidth={activeView === 'bookmarks'}
    quickSwitchShortcutLabel={openQuicklyShortcutLabel}
    inert={branchCreateDialogOpen === true}
    onTriggerQuickSwitch={canTriggerQuickSwitch
      ? () => handleButtonClick(TOOLBAR_ACTION_IDS.OPEN_QUICKLY)
      : undefined}
  />

  <!-- 中左区：收拢至主工具栏内的主视图切换（Working Copy / History / Bookmarks） -->
  {#if viewNavigation}
    <span class="toolbar-divider" aria-hidden="true"></span>
    <div
      class="toolbar-view-nav-slot"
      data-testid="toolbar-view-nav-slot"
      inert={branchCreateDialogOpen === true ? true : undefined}
      aria-hidden={branchCreateDialogOpen === true ? 'true' : undefined}
    >
      {@render viewNavigation()}
    </div>
  {/if}

  <span class="toolbar-divider" aria-hidden="true"></span>

  <!-- 中右区：同源动作工具栏按钮组（11C 模式下挂接 Branch / Sync / Push 组合控件，保持 10E.3 按钮兼容） -->
  <ToolbarActionGroup
    {useM11cControls}
    {buttonDescriptors}
    {leadingButtonDescriptors}
    {trailingButtonDescriptors}
    {undoButton}
    onRetryUndoState={onRetryUndoState}
    {snapshot}
    refs={refs ?? null}
    {upstreamStatus}
    syncState={syncState ?? null}
    {pullStrategy}
    {rejectedNonFastForward}
    {nonFastForwardDetail}
    {nonFastForwardRefreshFailed}
    {nonFastForwardRefreshError}
    {nonFastForwardRefreshStatus}
    {actions}
    {runtimeContext}
    deliveredWaves={effectiveDeliveredWaves}
    {deliveredActionIds}
    {isBusy}
    {branchCreateDialogOpen}
    {branchCreateOpenToken}
    selectionGeneration={effectiveRepoGeneration}
    {branchDefaultStartPoint}
    {branchDefaultStartPointKind}
    {branchDefaultName}
    {branchDefaultTrackUpstream}
    {branchDefaultUpstreamLabel}
    canFetch={effectiveCanFetch}
    canPull={effectiveCanPull}
    {pushCanOverrideForChild}
    {platform}
    onButtonClick={handleButtonClick}
    onSyncFetch={(payload) =>
      m11cSyncBridge.triggerSyncFetch({
        payload,
        hasExternalController: controller !== undefined,
        onSyncFetch,
        activeController,
        runtimeContext,
        platform,
      })}
    onSyncPull={(payload) =>
      m11cSyncBridge.triggerSyncPull({
        payload,
        hasExternalController: controller !== undefined,
        onSyncPull,
        activeController,
        runtimeContext,
        platform,
      })}
    {onPullStrategyChange}
    onSyncPush={(payload) =>
      m11cSyncBridge.triggerSyncPush({
        payload,
        hasExternalController: controller !== undefined,
        onSyncPush,
        activeController,
        runtimeContext,
        platform,
      })}
    {onOpenForcePushDialog}
    canForcePushWithLease={effectiveCanForcePushWithLease}
    forcePushDisabledReason={effectiveForcePushDisabledReason}
    {onCancelSync}
    {onDismissSyncError}
    {onRequestPullAfterNff}
    {onCheckoutBranch}
    {onCreateBranch}
    {onBranchCreateDialogOpenChange}
    onSyncLocalFeedbackChange={dockedFeedback.setLocalSyncFeedback}
    onPushLocalFeedbackChange={dockedFeedback.setLocalPushFeedback}
  />

  <!-- 右侧：非阻塞活动输出面板开关与运行状态徽章 -->
  <ToolbarActivityToggle
    {activityOpen}
    {activityControlsId}
    {effectiveActivity}
    inert={branchCreateDialogOpen === true}
    onToggle={() => onToggleActivity?.(!activityOpen)}
  />
</header>

<ToolbarFeedbackBars
  {repoPathPromptOpen}
  {repoPathDraft}
  lastError={controllerState.lastError}
  syncFeedback={dockedFeedback.syncFeedback}
  pushFeedback={dockedFeedback.pushFeedback}
  {pullAfterNffDisabled}
  {pullAfterNffDisabledReason}
  inert={branchCreateDialogOpen === true}
  onDraftInput={(next) => {
    repoPathDraft = next;
  }}
  onPromptSubmit={handlePathPromptSubmit}
  onPromptCancel={() => {
    repoPathPromptOpen = false;
  }}
  onClearError={() => activeController.clearError()}
  onCancelSync={() => void dockedFeedback.cancelSync()}
  onDismissSyncError={dockedFeedback.dismissSyncError}
  onCancelPush={() => void dockedFeedback.cancelPush()}
  {onRequestPullAfterNff}
  onDismissPushNff={dockedFeedback.dismissPushNff}
  onDismissPushError={dockedFeedback.dismissPushError}
/>

<style>
  .turret-toolbar-root {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: var(--toolbar-wrap);
    row-gap: var(--space-1);
    column-gap: var(--toolbar-gap);
    min-height: var(--toolbar-height);
    min-width: 0;
    max-width: 100%;
    padding: var(--space-1) var(--toolbar-pad-x);
    background: var(--bg-toolbar);
    color: var(--text-primary);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    box-sizing: border-box;
    flex-shrink: 0;
  }

  .toolbar-divider {
    display: var(--toolbar-divider-display);
    width: var(--space-hairline);
    height: var(--toolbar-divider-height);
    background: var(--border-subtle);
    flex-shrink: 0;
  }

  .toolbar-view-nav-slot {
    display: inline-flex;
    align-items: center;
    min-width: min-content;
    max-width: 100%;
    flex: 0 1 auto;
  }
</style>
