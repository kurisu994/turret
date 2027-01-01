<script module lang="ts">
  import type { ActionRuntimeContext } from '$lib/actions';
  import { normalizeCommandError, type CommandError } from '$lib/ipc';
  import { actionsStore, type ActionsStore } from '$stores/actions.svelte';
  import { detectKeyboardPlatform } from '$stores/focus.svelte';
  import { redactCommandError } from './Activity.redact';
  import {
    PUSH_ACTION_IDS,
    PUSH_DEFAULT_DELIVERED_WAVES,
    type PushUpstreamStatus,
    type PushProgressState,
    type PushUpstreamInfo,
    type PushTriggerPayload,
    type PushActionCapability,
    type PushProps,
  } from './Push.types';
  import {
    isPushAuthWaitingPhase,
    applyPushStreamFrame,
    derivePushUpstreamInfo,
    buildPushTriggerPayload,
    formatPushPhaseLabel,
    formatPushErrorMessage,
  } from './Push.helpers';
  import { evaluatePushActionCapability } from './Push.capability';
  import { formatCompactSyncDeltaCount } from './Sync.helpers';
  export {
    PUSH_ACTION_IDS, PUSH_DEFAULT_DELIVERED_WAVES, isPushAuthWaitingPhase,
    applyPushStreamFrame, derivePushUpstreamInfo, buildPushTriggerPayload,
    formatPushPhaseLabel, formatPushErrorMessage, evaluatePushActionCapability,
    type PushUpstreamStatus, type PushProgressState, type PushUpstreamInfo,
    type PushTriggerPayload, type PushActionCapability, type PushProps,
  };
</script>

<script lang="ts">
  // 工具栏 Push / 显式 Publish 控件实现（严格三态上游守卫 + 非快进拒推指引 + AuthWaiting + 取消与恢复）
  import { onDestroy, untrack } from 'svelte';
  import { isEventTargetInside } from './Sync.capability';
  import {
    evaluateForcePushEntryCapability,
    type ForcePushEntryCapability,
  } from './force-push-model';
  import {
    formatRefreshErrorForSyncOutcome,
    readSyncErrorIdentity,
  } from '../../app/sync-outcome';
  import { redactActivityText } from './Activity.redact';
  import PushStatusFeedback from './PushStatusFeedback.svelte';
  import {
    derivePushViewState,
    type PushDerivedViewState,
    type PushLocalNonFastForwardRecord,
  } from './Push.viewState';
  import type { SyncFeedbackDismissContext } from './Sync.types';

  let {
    snapshot = null,
    selectionGeneration = 0,
    refs = null,
    upstreamStatus = undefined,
    pushState = null,
    rejectedNonFastForward = false,
    nonFastForwardDetail = null,
    nonFastForwardRefreshFailed = false,
    nonFastForwardRefreshError = null,
    nonFastForwardRefreshStatus = undefined,
    actions = undefined,
    focusScope = undefined,
    isTextInputFocused = undefined,
    syncActionEnablementWithStore = undefined,
    deliveredWaves = undefined,
    deliveredActionIds = undefined,
    isBusy = false,
    canPush = undefined,
    pullAfterNffDisabled = false,
    pullAfterNffDisabledReason = null,
    canCancel = true,
    inlineFeedback = true,
    onLocalFeedbackChange = undefined,
    platform = detectKeyboardPlatform(),
    onPush = undefined,
    onCancel = undefined,
    onRequestPull = undefined,
    onDismissError = undefined,
    onOpenForcePushDialog = undefined,
    canForcePushWithLease = undefined,
    forcePushDisabledReason = null,
  }: PushProps = $props();

  let optionsMenuOpen = $state<boolean>(false);
  let optionsDropdownRootEl = $state<HTMLDivElement | null>(null);
  let optionsToggleBtnEl = $state<HTMLButtonElement | null>(null);

  const resolvedActions = $derived<ActionsStore>(actions ?? actionsStore);
  const shouldSyncWithActionsStore = $derived<boolean>(
    syncActionEnablementWithStore ??
      (actions !== undefined &&
        actions !== actionsStore &&
        deliveredWaves === undefined &&
        deliveredActionIds === undefined),
  );

  let pendingPush = $state<boolean>(false);
  let localCancelling = $state<boolean>(false);
  let localError = $state<CommandError | null>(null);
  let localErrorOperationId = $state<string | null>(null);
  let localErrorToken = $state<string | null>(null);
  let localNonFastForwardRecord = $state<PushLocalNonFastForwardRecord | null>(null);
  let dismissedExternalErrorRef = $state<CommandError | null>(null);
  let dismissedExternalErrorToken = $state<string | null>(null);
  let dismissedExternalNff = $state<boolean>(false);
  let componentDisposed = false;
  let localOpSeq = 0;
  let activeLocalOpToken: string | null = null;
  let lastObservedScope: { repoId: string | null; generation: number } | null = null;

  onDestroy(() => {
    componentDisposed = true;
  });

  /** 校验异步回调恢复时当前组件是否仍处于发起操作时的同一仓库、选择代次与操作令牌 */
  function isSameCurrentScope(
    capturedRepoId: string | null,
    capturedGen: number,
    capturedOpToken?: string | null,
  ): boolean {
    if (componentDisposed) {
      return false;
    }
    if ((snapshot?.repoId ?? null) !== capturedRepoId) {
      return false;
    }
    if (selectionGeneration !== capturedGen) {
      return false;
    }
    if (capturedOpToken !== undefined && activeLocalOpToken !== capturedOpToken) {
      return false;
    }
    return true;
  }

  /** 向父级外置反馈条同步带仓库、选择代次与操作令牌的本地推送反馈快照（旧会话与已卸载组件静默忽略） */
  function emitLocalFeedbackState(scope: {
    repoId: string | null;
    generation: number;
    operationToken: string | null;
  }): void {
    if (!isSameCurrentScope(scope.repoId, scope.generation, scope.operationToken)) {
      return;
    }
    onLocalFeedbackChange?.({
      repoId: scope.repoId,
      selectionGeneration: scope.generation,
      operationToken: scope.operationToken,
      pendingPush,
      localCancelling,
      localError,
      localErrorOperationId,
      localErrorToken,
      localNonFastForwardRecord,
    });
  }

  // 切仓或选择代次变化时立即复位本地推送反馈并递增操作序号，阻断旧会话迟到回写
  $effect(() => {
    const nextRepoId = snapshot?.repoId ?? null;
    const nextGen = selectionGeneration;
    const prev = lastObservedScope;
    if (prev === null) {
      lastObservedScope = { repoId: nextRepoId, generation: nextGen };
      return;
    }
    if (prev.repoId !== nextRepoId || prev.generation !== nextGen) {
      lastObservedScope = { repoId: nextRepoId, generation: nextGen };
      untrack(() => {
        localOpSeq += 1;
        activeLocalOpToken = null;
        pendingPush = false;
        localCancelling = false;
        localError = null;
        localErrorOperationId = null;
        localErrorToken = null;
        localNonFastForwardRecord = null;
        dismissedExternalErrorRef = null;
        dismissedExternalErrorToken = null;
        dismissedExternalNff = false;
        optionsMenuOpen = false;
      });
    }
  });

  const forcePushEntryCapability = $derived.by<ForcePushEntryCapability>(() => {
    const base = evaluateForcePushEntryCapability({
      snapshot,
      isBusy: isBusy || viewState.anyExternalSyncActive || pendingPush,
    });
    if (canForcePushWithLease === false) {
      return {
        enabled: false,
        disabledReason:
          forcePushDisabledReason ??
          base.disabledReason ??
          '当前状态不允许发起安全强制推送',
      };
    }
    return base;
  });

  // Push 高级选项下拉展开时监听 Escape 与外部点击自动关闭
  $effect(() => {
    if (!optionsMenuOpen || typeof window === 'undefined') {
      return undefined;
    }
    const handleWindowKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        optionsMenuOpen = false;
        optionsToggleBtnEl?.focus?.();
      }
    };
    const handleWindowPointerDown = (event: Event): void => {
      if (!isEventTargetInside(optionsDropdownRootEl, event.target)) {
        optionsMenuOpen = false;
      }
    };
    window.addEventListener('keydown', handleWindowKeyDown);
    window.addEventListener('pointerdown', handleWindowPointerDown);
    window.addEventListener('click', handleWindowPointerDown);
    return () => {
      window.removeEventListener('keydown', handleWindowKeyDown);
      window.removeEventListener('pointerdown', handleWindowPointerDown);
      window.removeEventListener('click', handleWindowPointerDown);
    };
  });

  // 过滤不属于当前仓库或属于旧选择代次的外部推送状态：A→B→A 回切后绝不保留旧代次进度、取消按钮或错误
  const scopedPushState = $derived.by<PushProgressState | null>(() => {
    if (pushState === null) {
      return null;
    }
    const activeRepoId = snapshot?.repoId ?? null;
    if (pushState.repoId !== null && pushState.repoId !== activeRepoId) {
      return null;
    }
    if (
      typeof pushState.selectionGeneration === 'number' &&
      pushState.selectionGeneration !== selectionGeneration
    ) {
      return null;
    }
    return pushState;
  });

  const currentNffBinding = $derived<{
    repoId: string | null;
    branchName: string | null;
    headOid: string | null;
  }>({
    repoId: snapshot?.repoId ?? null,
    branchName:
      snapshot !== null && snapshot.headKind === 'Normal'
        ? snapshot.headBranch
        : null,
    headOid: snapshot?.headOid ?? null,
  });

  // 修复 P2-03：外部受控 rejectedNonFastForward 从 true 变为 false（例如 Pull 之后）时，
  // 同步清除组件本地拒推标记与详情，确保状态来源统一且不残留过期提示
  let prevExternalRejectedNff: boolean = untrack(() => rejectedNonFastForward);
  $effect(() => {
    const extRejected = rejectedNonFastForward;
    const transitionedToCleared = prevExternalRejectedNff && !extRejected;
    prevExternalRejectedNff = extRejected;
    if (!extRejected) {
      untrack(() => {
        dismissedExternalNff = false;
        if (transitionedToCleared) {
          localNonFastForwardRecord = null;
        }
      });
    }
  });

  // 修复 P2-03：仅当 (repoId, branchName, headOid) 真正变化时才清除本地拒推状态与关闭标记，
  // 避免同分支仅刷新 stateVersion 时误重置已关闭的外部拒推提示
  let lastObservedNffBinding: {
    repoId: string | null;
    branchName: string | null;
    headOid: string | null;
  } | null = null;
  $effect(() => {
    const next = currentNffBinding;
    const prev = lastObservedNffBinding;
    const bindingChanged =
      prev !== null &&
      (prev.repoId !== next.repoId ||
        prev.branchName !== next.branchName ||
        prev.headOid !== next.headOid);
    lastObservedNffBinding = {
      repoId: next.repoId,
      branchName: next.branchName,
      headOid: next.headOid,
    };
    if (bindingChanged) {
      untrack(() => {
        localNonFastForwardRecord = null;
        dismissedExternalNff = false;
      });
    }
  });

  $effect(() => {
    const ext = scopedPushState;
    const extErr = ext?.lastError ?? null;
    const extErrToken = ext?.lastErrorToken ?? null;
    const extOpId = ext?.operationId ?? ext?.lastOperationId ?? null;
    const extMatchesChannel = ext !== null && (ext.kind === 'push' || ext.kind === null);
    untrack(() => {
      if (extErr === null && (dismissedExternalErrorRef !== null || dismissedExternalErrorToken !== null)) {
        dismissedExternalErrorRef = null;
        dismissedExternalErrorToken = null;
      }
      if (
        extMatchesChannel &&
        !pendingPush &&
        localError !== null &&
        (ext.active ||
          (extErrToken !== null && extErrToken !== localErrorToken) ||
          (extOpId !== null && extOpId !== localErrorOperationId))
      ) {
        localError = null;
        localErrorOperationId = null;
        localErrorToken = null;
      }
    });
  });

  const upstreamInfo = $derived<PushUpstreamInfo>(
    derivePushUpstreamInfo(snapshot, refs, upstreamStatus),
  );

  const viewState = $derived<PushDerivedViewState>(
    derivePushViewState({
      pushState: scopedPushState,
      rejectedNonFastForward,
      nonFastForwardDetail,
      nonFastForwardRefreshFailed,
      nonFastForwardRefreshError,
      nonFastForwardRefreshStatus,
      currentNffBinding,
      pendingPush,
      localCancelling,
      localError,
      localErrorOperationId,
      localErrorToken,
      localNonFastForwardRecord,
      dismissedExternalErrorRef,
      dismissedExternalErrorToken,
      dismissedExternalNff,
    }),
  );

  let lastTrackedPushOperationId: string | null = null;
  // 外部推送结束或切换至新 operationId 时复位本地取消中标志，避免影响下一次推送取消按钮
  $effect(() => {
    const running = viewState.isRunning;
    const currentOpId = viewState.activeOperationId;
    if (!running || currentOpId !== lastTrackedPushOperationId) {
      lastTrackedPushOperationId = currentOpId;
      untrack(() => {
        localCancelling = false;
      });
    }
  });

  const runtimeContext = $derived.by<ActionRuntimeContext>(() => {
    const snap = snapshot;
    return {
      focusScope: focusScope ?? resolvedActions.activeFocusScope,
      isTextInputFocused:
        isTextInputFocused ?? resolvedActions.isTextInputFocused,
      hasRepo: snap !== null,
      hasSelection: false,
      hasStagedChanges: snap !== null && snap.allowedActions.hasStagedChanges,
      hasUnstagedChanges: snap !== null && snap.allowedActions.canStage,
      hasActiveOperation: snap !== null && snap.operationKind !== 'None',
      hasUpstream: upstreamInfo.upstreamStatus === 'configured',
      isBusy: isBusy || viewState.anyExternalSyncActive || pendingPush,
    };
  });

  const pushCapability = $derived<PushActionCapability>(
    evaluatePushActionCapability(runtimeContext, {
      snapshot,
      upstreamInfo,
      syncActive: viewState.anyExternalSyncActive || pendingPush,
      actions: resolvedActions,
      syncWithStore: shouldSyncWithActionsStore,
      deliveredWaves,
      deliveredActionIds,
      explicitOverride: canPush,
      platform,
    }),
  );

  // Push 按钮紧凑展示待推送差值（超 999 折叠为 999+），完整精确数值保留在按钮与徽标的 title / aria-label 中（P2-03）
  const aheadDisplayText = $derived<string>(
    formatCompactSyncDeltaCount(upstreamInfo.ahead),
  );
  const pushAccessibleTitle = $derived<string>(
    upstreamInfo.ahead > 0
      ? `${pushCapability.title}（待推送 ${upstreamInfo.ahead} 个提交）`
      : pushCapability.title,
  );

  async function handlePushClick(): Promise<void> {
    if (
      !pushCapability.enabled ||
      snapshot === null ||
      snapshot.headKind === 'Detached'
    ) {
      return;
    }

    const capturedRepoId = snapshot.repoId;
    const capturedGen = selectionGeneration;
    const capturedBranchName =
      snapshot.headKind === 'Normal' ? snapshot.headBranch : null;
    const capturedHeadOid = snapshot.headOid;
    localOpSeq += 1;
    const opToken = `push-${capturedRepoId}-${capturedGen}-${localOpSeq}`;
    activeLocalOpToken = opToken;
    const scope = {
      repoId: capturedRepoId,
      generation: capturedGen,
      operationToken: opToken,
    };

    localError = null;
    localErrorOperationId = null;
    localErrorToken = null;
    localNonFastForwardRecord = null;
    localCancelling = false;
    pendingPush = true;
    emitLocalFeedbackState(scope);

    // 修复 C-R1-P0-03：普通 Push 未指定显式远端，由后端按 pushRemote -> pushDefault -> branch.remote -> origin 解析
    const payload = buildPushTriggerPayload({
      snapshot,
      upstreamInfo,
      authMode: 'foregroundInteractive',
    });

    try {
      if (onPush !== undefined) {
        const result = await onPush(payload);
        if (!isSameCurrentScope(capturedRepoId, capturedGen, opToken)) {
          return;
        }
        if (result !== undefined && result !== null && result.rejectedNonFastForward) {
          // 若外部控制器已经接管本次非快进拒推，则不再写入本地副本，避免覆盖外部清洗后的刷新文案与补偿刷新收口（P1-02 / P2-05 / P2-06）
          const latestBinding = currentNffBinding;
          if (
            !rejectedNonFastForward &&
            latestBinding.repoId === capturedRepoId &&
            latestBinding.branchName === capturedBranchName &&
            latestBinding.headOid === capturedHeadOid
          ) {
            const diag = result.diagnosticOutput.trim();
            const refreshFailed = result.refreshFailed === true;
            const rawRefreshErr =
              refreshFailed &&
              typeof result.refreshError === 'string' &&
              result.refreshError.trim().length > 0
                ? result.refreshError.trim()
                : null;
            const sanitizedRefreshErr =
              rawRefreshErr !== null
                ? formatRefreshErrorForSyncOutcome(
                    redactActivityText(rawRefreshErr),
                    'rejected_non_fast_forward',
                  )
                : null;
            localNonFastForwardRecord = {
              repoId: capturedRepoId,
              branchName: capturedBranchName,
              headOid: capturedHeadOid,
              detail: diag.length > 0 ? diag : null,
              refreshFailed,
              refreshError: sanitizedRefreshErr,
              refreshStatus: refreshFailed ? 'retrying' : 'idle',
            };
          }
        }
      } else if (resolvedActions.hasHandler(PUSH_ACTION_IDS.PUSH)) {
        const res = await resolvedActions.dispatchAction(
          PUSH_ACTION_IDS.PUSH,
          runtimeContext,
        );
        if (!isSameCurrentScope(capturedRepoId, capturedGen, opToken)) {
          return;
        }
        if (!res.executed && res.error) {
          const identity = readSyncErrorIdentity(res.error);
          localError = redactCommandError(res.error);
          localErrorOperationId = identity?.operationId ?? null;
          localErrorToken = identity?.errorToken ?? opToken;
        }
      }
    } catch (err) {
      if (!isSameCurrentScope(capturedRepoId, capturedGen, opToken)) {
        return;
      }
      const identity = readSyncErrorIdentity(err);
      const normalized = redactCommandError(normalizeCommandError(err));
      if (normalized.code !== 'Cancelled') {
        localError = normalized;
        localErrorOperationId = identity?.operationId ?? null;
        localErrorToken = identity?.errorToken ?? opToken;
      }
    } finally {
      if (isSameCurrentScope(capturedRepoId, capturedGen, opToken)) {
        pendingPush = false;
        localCancelling = false;
        emitLocalFeedbackState(scope);
      }
    }
  }

  async function handleCancelClick(): Promise<void> {
    if (
      !viewState.isRunning ||
      viewState.isCancelling ||
      !canCancel ||
      onCancel === undefined
    ) {
      return;
    }
    const capturedRepoId = snapshot?.repoId ?? null;
    const capturedGen = selectionGeneration;
    const capturedOpToken = activeLocalOpToken;
    const scope = {
      repoId: capturedRepoId,
      generation: capturedGen,
      operationToken: capturedOpToken,
    };
    const targetOpId = viewState.activeOperationId;
    localCancelling = true;
    emitLocalFeedbackState(scope);
    try {
      const accepted = await onCancel(targetOpId);
      if (!isSameCurrentScope(capturedRepoId, capturedGen, capturedOpToken)) {
        return;
      }
      // 修复 P2-02：取消回调返回 false 时立即复位 localCancelling，允许用户在同一次操作中重新点击取消
      if (accepted === false && viewState.activeOperationId === targetOpId) {
        localCancelling = false;
      }
    } catch (err) {
      if (
        !isSameCurrentScope(capturedRepoId, capturedGen, capturedOpToken) ||
        (targetOpId !== null && scopedPushState?.operationId !== targetOpId)
      ) {
        return;
      }
      localOpSeq += 1;
      localError = redactCommandError(normalizeCommandError(err));
      localErrorOperationId = targetOpId;
      localErrorToken = `push-cancel-err-${capturedRepoId ?? 'none'}-${capturedGen}-${localOpSeq}`;
      if (viewState.activeOperationId === targetOpId) {
        localCancelling = false;
      }
    } finally {
      if (isSameCurrentScope(capturedRepoId, capturedGen, capturedOpToken)) {
        emitLocalFeedbackState(scope);
      }
    }
  }

  function handleDismissError(): void {
    const visibleError = viewState.effectiveError;
    if (visibleError === null) {
      return;
    }
    const currentRepoId = snapshot?.repoId ?? null;
    const currentGen = selectionGeneration;
    const currentOpToken = activeLocalOpToken;
    const visibleSource = viewState.effectiveErrorSource;
    const visibleErrorOpId = viewState.effectiveErrorOperationId;
    const visibleErrorToken = viewState.effectiveErrorToken;
    if (
      visibleSource === 'local' ||
      (localError !== null && localErrorToken === visibleErrorToken)
    ) {
      localError = null;
      localErrorOperationId = null;
      localErrorToken = null;
    }
    const ext = scopedPushState;
    const extMatchesPushChannel =
      ext !== null &&
      ext.lastError !== null &&
      (ext.kind === 'push' || ext.kind === null);
    const shouldDismissExternal =
      extMatchesPushChannel &&
      (visibleSource === 'external' ||
        (ext.lastErrorToken != null &&
          ext.lastErrorToken === visibleErrorToken) ||
        (ext.lastErrorToken == null &&
          visibleErrorToken === null &&
          ext.lastError === visibleError));
    if (shouldDismissExternal && ext !== null && ext.lastError !== null) {
      dismissedExternalErrorRef = ext.lastError;
      dismissedExternalErrorToken = ext.lastErrorToken ?? null;
    }
    emitLocalFeedbackState({
      repoId: currentRepoId,
      generation: currentGen,
      operationToken: currentOpToken,
    });
    const dismissContext: SyncFeedbackDismissContext = {
      repoId: currentRepoId,
      selectionGeneration: currentGen,
      channel: 'push',
      operationId: visibleErrorOpId,
      operationToken: currentOpToken,
      errorToken: visibleErrorToken,
      errorSource: visibleSource,
      error: visibleError,
    };
    onDismissError?.(dismissContext);
  }

  function handleDismissNonFastForward(): void {
    if (!viewState.showNonFastForward) {
      return;
    }
    const currentRepoId = snapshot?.repoId ?? null;
    const currentGen = selectionGeneration;
    const currentOpToken = activeLocalOpToken;
    localNonFastForwardRecord = null;
    dismissedExternalNff = true;
    emitLocalFeedbackState({
      repoId: currentRepoId,
      generation: currentGen,
      operationToken: currentOpToken,
    });
    const dismissContext: SyncFeedbackDismissContext = {
      repoId: currentRepoId,
      selectionGeneration: currentGen,
      channel: 'push_nff',
      operationId: scopedPushState?.operationId ?? null,
      operationToken: currentOpToken,
      error: null,
    };
    onDismissError?.(dismissContext);
  }
</script>

<div
  class={['toolbar-push-root', !inlineFeedback && 'toolbar-push-root-docked']}
  data-testid="toolbar-push-root"
  data-feedback-layout={inlineFeedback ? 'inline' : 'docked'}
  data-push-mode={upstreamInfo.isPublishMode ? 'publish' : 'push'}
  data-upstream-status={upstreamInfo.upstreamStatus}
  data-push-active={viewState.isRunning ? 'true' : 'false'}
>
  <div
    class={['push-split-group', onOpenForcePushDialog !== undefined && 'push-split-group-has-menu']}
    {@attach (node) => {
      optionsDropdownRootEl = node;
      return () => {
        optionsDropdownRootEl = null;
      };
    }}
  >
    <button
      type="button"
      class={[
        'push-btn',
        upstreamInfo.isPublishMode && 'push-btn-publish',
        onOpenForcePushDialog !== undefined && 'push-btn-split-main',
      ]}
      data-testid="toolbar-push-btn"
      data-action-id={PUSH_ACTION_IDS.PUSH}
      data-push-mode={upstreamInfo.isPublishMode ? 'publish' : 'push'}
      data-upstream-status={upstreamInfo.upstreamStatus}
      disabled={!pushCapability.enabled}
      aria-disabled={!pushCapability.enabled ? 'true' : undefined}
      aria-busy={viewState.isRunning ? 'true' : undefined}
      aria-label={pushAccessibleTitle}
      title={pushAccessibleTitle}
      onclick={() => void handlePushClick()}
    >
      <svg
        class="push-btn-icon"
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        stroke-width="1.5"
        stroke-linecap="round"
        stroke-linejoin="round"
        aria-hidden="true"
      >
        <path d="M8 13.5v-9" />
        <path d="M4.75 7.75 8 4.5l3.25 3.25" />
      </svg>
      <span class="push-btn-label" data-testid="push-btn-label">
        {upstreamInfo.isPublishMode ? 'Publish' : 'Push'}
      </span>
      {#if upstreamInfo.ahead > 0}
        <span
          class="push-ahead-badge"
          data-testid="push-ahead-badge"
          data-ahead-count={upstreamInfo.ahead}
          aria-label={`待推送 ${upstreamInfo.ahead} 个提交`}
          title={`待推送 ${upstreamInfo.ahead} 个提交`}
        >
          ↑{aheadDisplayText}
        </span>
      {/if}
    </button>

    {#if onOpenForcePushDialog !== undefined}
      <button
        {@attach (node) => {
          optionsToggleBtnEl = node;
          return () => {
            optionsToggleBtnEl = null;
          };
        }}
        type="button"
        class={[
          'push-btn',
          'push-options-toggle-btn',
          optionsMenuOpen && 'push-options-toggle-active',
        ]}
        data-testid="push-options-toggle"
        aria-label="更多推送选项（安全强制推送）"
        aria-haspopup="menu"
        aria-expanded={optionsMenuOpen}
        disabled={snapshot === null || viewState.isRunning}
        title="更多推送选项（包含安全强制推送 Force-Push with Lease）"
        onclick={() => {
          optionsMenuOpen = !optionsMenuOpen;
        }}
      >
        <svg
          class="push-caret-icon"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.6"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M4.5 6.25 8 9.75l3.5-3.5" />
        </svg>
      </button>

      {#if optionsMenuOpen}
        <div
          class="push-options-menu"
          role="menu"
          aria-label="高级推送选项"
          data-testid="push-options-menu"
        >
          <div class="push-options-menu-header">高级推送选项（独立于普通 Push）</div>
          <button
            type="button"
            role="menuitem"
            class="push-options-item push-options-item-danger"
            data-testid="push-force-with-lease-menu-item"
            disabled={!forcePushEntryCapability.enabled}
            aria-disabled={!forcePushEntryCapability.enabled ? 'true' : undefined}
            title={forcePushEntryCapability.disabledReason ?? '使用显式远端 OID 租约执行安全强制推送'}
            onclick={() => {
              if (!forcePushEntryCapability.enabled) {
                return;
              }
              optionsMenuOpen = false;
              onOpenForcePushDialog();
            }}
          >
            <span class="push-options-item-title">
              安全强制推送（Force-Push with Lease）…
            </span>
            <span class="push-options-item-desc">
              {forcePushEntryCapability.enabled
                ? '需显式核对预期远端 OID 并二次确认，绝不降级为裸 --force'
                : (forcePushEntryCapability.disabledReason ?? '当前不可用')}
            </span>
          </button>
        </div>
      {/if}
    {/if}
  </div>

  {#if inlineFeedback}
    <PushStatusFeedback
      isRunning={viewState.isRunning}
      activePhase={viewState.activePhase}
      activePercent={viewState.activePercent}
      isAuthWaiting={viewState.isAuthWaiting}
      authWaitingHint={viewState.authWaitingHint}
      activeProgressMessage={viewState.activeProgressMessage}
      {canCancel}
      isCancelling={viewState.isCancelling}
      showNonFastForward={viewState.showNonFastForward}
      effectiveNonFastForwardDetail={viewState.effectiveNonFastForwardDetail}
      nonFastForwardRefreshFailed={viewState.effectiveNonFastForwardRefreshFailed}
      nonFastForwardRefreshError={viewState.effectiveNonFastForwardRefreshError}
      nonFastForwardRefreshStatus={viewState.effectiveNonFastForwardRefreshStatus}
      effectiveError={viewState.effectiveError}
      pullDisabled={pullAfterNffDisabled || isBusy}
      pullDisabledReason={pullAfterNffDisabledReason}
      onCancel={() => void handleCancelClick()}
      {onRequestPull}
      onDismissNonFastForward={handleDismissNonFastForward}
      onDismissError={handleDismissError}
    />
  {/if}
</div>

<style>
  .toolbar-push-root {
    display: inline-flex;
    align-items: center;
    gap: var(--toolbar-group-gap);
    min-width: min-content;
    max-width: 100%;
    flex: 0 1 auto;
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    color: var(--text-primary);
  }

  /* 主工具栏外置反馈模式下内部仅有不可压缩的 Push/Publish 按钮，禁止外层收缩以防向右溢出覆盖 Stash（R2-P2-05） */
  .toolbar-push-root-docked {
    flex: 0 0 auto;
    flex-shrink: 0;
    min-width: max-content;
  }

  .push-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    height: var(--control-height);
    padding: 0 var(--toolbar-btn-pad-x);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .push-btn-icon {
    width: var(--toolbar-icon-size);
    height: var(--toolbar-icon-size);
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .push-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .push-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .push-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .push-btn-publish {
    border-color: var(--accent-primary);
    background: var(--bg-selected);
    font-weight: 600;
  }

  .push-btn-label {
    white-space: nowrap;
    flex-shrink: 0;
  }

  .push-ahead-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-half);
    border-radius: var(--radius-pill);
    background: var(--bg-selected);
    color: var(--accent-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .push-split-group {
    position: relative;
    display: inline-flex;
    align-items: stretch;
    flex-shrink: 0;
  }

  .push-btn-split-main {
    border-top-right-radius: 0;
    border-bottom-right-radius: 0;
  }

  .push-options-toggle-btn {
    border-top-left-radius: 0;
    border-bottom-left-radius: 0;
    border-left: none;
    padding: var(--space-1) var(--space-1);
  }

  .push-options-toggle-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .push-caret-icon {
    width: var(--toolbar-badge-icon-size);
    height: var(--toolbar-badge-icon-size);
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .push-options-menu {
    position: absolute;
    top: calc(100% + var(--space-1));
    right: 0;
    z-index: 44;
    min-width: 268px;
    padding: var(--space-1);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    box-shadow: var(--shadow-popover);
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .push-options-menu-header {
    padding: var(--space-half) var(--space-2);
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-muted);
    white-space: nowrap;
  }

  .push-options-item {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-half);
    width: 100%;
    padding: var(--space-1-5) var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    text-align: left;
    cursor: pointer;
    box-sizing: border-box;
  }

  .push-options-item-danger:not(:disabled) {
    color: var(--status-error-text);
  }

  .push-options-item-danger:hover:not(:disabled) {
    background: var(--status-error-bg);
    border-color: var(--branch-risk-high-border);
  }

  .push-options-item:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .push-options-item:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .push-options-item-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .push-options-item-desc {
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
    white-space: normal;
  }
</style>
