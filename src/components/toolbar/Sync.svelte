<script module lang="ts">
  import type { ActionRuntimeContext } from '$lib/actions';
  import { normalizeCommandError, type CommandError } from '$lib/ipc';
  import type { PullStrategy } from '$lib/ipc_m11';
  import { actionsStore, type ActionsStore } from '$stores/actions.svelte';
  import { detectKeyboardPlatform } from '$stores/focus.svelte';
  import { redactCommandError } from './Activity.redact';
  import {
    SYNC_ACTION_IDS,
    DEFAULT_FETCH_PRUNE,
    SYNC_DEFAULT_DELIVERED_WAVES,
    PULL_STRATEGY_OPTIONS,
    type PullStrategyOption,
    type SyncUpstreamStatus,
    type SyncOperationKind,
    type SyncTrackingSummaryMode,
    type SyncProgressState,
    type SyncLocalFeedbackState,
    type SyncFeedbackDismissContext,
    type SyncBranchTrackingInfo,
    type SyncFetchTriggerPayload,
    type SyncPullTriggerPayload,
    type SyncActionCapability,
    type SyncProps,
  } from './Sync.types';
  import {
    createIdleSyncProgressState,
    isSyncAuthWaitingPhase,
    applySyncStreamFrame,
    formatUpstreamDisplayName,
    deriveSyncBranchTrackingInfo,
    buildFetchTriggerPayload,
    buildPullTriggerPayload,
    formatSyncErrorMessage,
    formatSyncPhaseLabel,
  } from './Sync.helpers';
  import { evaluateSyncActionCapability } from './Sync.capability';
  export {
    SYNC_ACTION_IDS, DEFAULT_FETCH_PRUNE, SYNC_DEFAULT_DELIVERED_WAVES,
    PULL_STRATEGY_OPTIONS, createIdleSyncProgressState, isSyncAuthWaitingPhase,
    applySyncStreamFrame, formatUpstreamDisplayName, deriveSyncBranchTrackingInfo,
    buildFetchTriggerPayload, buildPullTriggerPayload, formatSyncErrorMessage,
    formatSyncPhaseLabel, evaluateSyncActionCapability, type PullStrategyOption,
    type SyncUpstreamStatus, type SyncOperationKind, type SyncTrackingSummaryMode,
    type SyncProgressState, type SyncLocalFeedbackState, type SyncFeedbackDismissContext,
    type SyncBranchTrackingInfo, type SyncFetchTriggerPayload, type SyncPullTriggerPayload,
    type SyncActionCapability, type SyncProps,
  };
</script>

<script lang="ts">
  // 工具栏同步控件实现：Fetch（默认 prune: false）、Pull（Merge / Rebase 下拉）、分支与上游差值、AuthWaiting 提示、进度与取消
  import { onDestroy, untrack } from 'svelte';
  import { readSyncErrorIdentity } from '../../app/sync-outcome';
  import {
    deriveSyncViewState,
    type SyncDerivedViewState,
  } from './Sync.viewState';
  import SyncPullSplitButton from './SyncPullSplitButton.svelte';
  import SyncStatusFeedback from './SyncStatusFeedback.svelte';
  import SyncTrackingSummary from './SyncTrackingSummary.svelte';

  let {
    snapshot = null,
    selectionGeneration = 0,
    refs = null,
    upstreamStatus = undefined,
    syncState = null,
    pullStrategy = undefined,
    actions = undefined,
    focusScope = undefined,
    isTextInputFocused = undefined,
    syncActionEnablementWithStore = undefined,
    deliveredWaves = undefined,
    deliveredActionIds = undefined,
    isBusy = false,
    canFetch = undefined,
    canPull = undefined,
    canCancel = true,
    showBranchSummary = true,
    inlineFeedback = true,
    onLocalFeedbackChange = undefined,
    trackingSummaryMode = 'full',
    platform = detectKeyboardPlatform(),
    onFetch = undefined,
    onPull = undefined,
    onPullStrategyChange = undefined,
    onCancel = undefined,
    onDismissError = undefined,
  }: SyncProps = $props();

  const resolvedActions = $derived<ActionsStore>(actions ?? actionsStore);
  const shouldSyncWithActionsStore = $derived<boolean>(
    syncActionEnablementWithStore ??
      (actions !== undefined &&
        actions !== actionsStore &&
        deliveredWaves === undefined &&
        deliveredActionIds === undefined),
  );

  let localPullStrategy = $state<PullStrategy>(
    untrack(() => pullStrategy ?? 'merge'),
  );
  let pullMenuOpen = $state<boolean>(false);
  let pendingKind = $state<'fetch' | 'pull' | null>(null);
  let localCancelling = $state<boolean>(false);
  let localError = $state<CommandError | null>(null);
  let localErrorOperationId = $state<string | null>(null);
  let localErrorToken = $state<string | null>(null);
  let dismissedExternalErrorRef = $state<CommandError | null>(null);
  let dismissedExternalErrorToken = $state<string | null>(null);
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

  /** 向父级外置反馈条同步带仓库、选择代次与操作令牌的本地反馈快照（旧会话与已卸载组件静默忽略） */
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
      pendingKind,
      localCancelling,
      localError,
      localErrorOperationId,
      localErrorToken,
    });
  }

  // 切仓或选择代次变化时立即复位本地反馈并递增操作序号，阻断旧会话迟到异步回写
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
        pullMenuOpen = false;
        pendingKind = null;
        localCancelling = false;
        localError = null;
        localErrorOperationId = null;
        localErrorToken = null;
        dismissedExternalErrorRef = null;
        dismissedExternalErrorToken = null;
      });
    }
  });

  // 过滤不属于当前仓库或属于旧选择代次的外部同步状态：A→B→A 回切后绝不保留旧代次进度、取消按钮或错误
  const scopedSyncState = $derived.by<SyncProgressState | null>(() => {
    if (syncState === null) {
      return null;
    }
    const activeRepoId = snapshot?.repoId ?? null;
    if (syncState.repoId !== null && syncState.repoId !== activeRepoId) {
      return null;
    }
    if (
      typeof syncState.selectionGeneration === 'number' &&
      syncState.selectionGeneration !== selectionGeneration
    ) {
      return null;
    }
    return syncState;
  });

  // 受控 pullStrategy 变化时同步内部状态
  $effect(() => {
    const ext = pullStrategy;
    if (ext !== undefined) {
      untrack(() => {
        localPullStrategy = ext;
      });
    }
  });

  // 外部错误清空时复位忽略标记；外部新同步操作启动或新错误到达时清除过期本地按钮错误
  $effect(() => {
    const ext = scopedSyncState;
    const extErr = ext?.lastError ?? null;
    const extErrToken = ext?.lastErrorToken ?? null;
    const extOpId = ext?.operationId ?? ext?.lastOperationId ?? null;
    const extMatchesChannel =
      ext !== null && (ext.kind === null || ext.kind === 'fetch' || ext.kind === 'pull');
    untrack(() => {
      if (extErr === null && (dismissedExternalErrorRef !== null || dismissedExternalErrorToken !== null)) {
        dismissedExternalErrorRef = null;
        dismissedExternalErrorToken = null;
      }
      if (
        extMatchesChannel &&
        pendingKind === null &&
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

  const activePullStrategy = $derived<PullStrategy>(
    pullStrategy ?? localPullStrategy,
  );

  const activePullOption = $derived<PullStrategyOption>(
    PULL_STRATEGY_OPTIONS.find((opt) => opt.value === activePullStrategy) ??
      PULL_STRATEGY_OPTIONS[0],
  );

  const tracking = $derived<SyncBranchTrackingInfo>(
    deriveSyncBranchTrackingInfo(snapshot, refs, upstreamStatus),
  );

  const viewState = $derived<SyncDerivedViewState>(
    deriveSyncViewState({
      syncState: scopedSyncState,
      pendingKind,
      localCancelling,
      localError,
      localErrorOperationId,
      localErrorToken,
      dismissedExternalErrorRef,
      dismissedExternalErrorToken,
    }),
  );

  let lastTrackedSyncOperationId: string | null = null;
  // 外部同步结束或切换至新 operationId 时复位本地取消中标志，避免影响下一次同步取消按钮
  $effect(() => {
    const running = viewState.isRunning;
    const currentOpId = viewState.activeOperationId;
    if (!running || currentOpId !== lastTrackedSyncOperationId) {
      lastTrackedSyncOperationId = currentOpId;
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
      hasUpstream: tracking.upstreamStatus === 'configured',
      isBusy: isBusy || viewState.anyExternalSyncActive || pendingKind !== null,
    };
  });

  const fetchCapability = $derived<SyncActionCapability>(
    evaluateSyncActionCapability(SYNC_ACTION_IDS.FETCH, runtimeContext, {
      snapshot,
      tracking,
      syncActive: viewState.anyExternalSyncActive || pendingKind !== null,
      actions: resolvedActions,
      syncWithStore: shouldSyncWithActionsStore,
      deliveredWaves,
      deliveredActionIds,
      explicitOverride: canFetch,
      platform,
    }),
  );

  const pullCapability = $derived<SyncActionCapability>(
    evaluateSyncActionCapability(SYNC_ACTION_IDS.PULL, runtimeContext, {
      snapshot,
      tracking,
      syncActive: viewState.anyExternalSyncActive || pendingKind !== null,
      actions: resolvedActions,
      syncWithStore: shouldSyncWithActionsStore,
      deliveredWaves,
      deliveredActionIds,
      explicitOverride: canPull,
      platform,
    }),
  );

  async function handleFetchClick(): Promise<void> {
    if (!fetchCapability.enabled || snapshot === null) {
      return;
    }
    const capturedRepoId = snapshot.repoId;
    const capturedGen = selectionGeneration;
    localOpSeq += 1;
    const opToken = `sync-fetch-${capturedRepoId}-${capturedGen}-${localOpSeq}`;
    activeLocalOpToken = opToken;
    const scope = {
      repoId: capturedRepoId,
      generation: capturedGen,
      operationToken: opToken,
    };

    pullMenuOpen = false;
    localError = null;
    localErrorOperationId = null;
    localErrorToken = null;
    localCancelling = false;
    pendingKind = 'fetch';
    emitLocalFeedbackState(scope);

    // 修复 R2-P0-01：普通 Fetch 严禁默认强制 prune: true，显式传入 prune: DEFAULT_FETCH_PRUNE (false)
    const payload = buildFetchTriggerPayload({
      repoId: capturedRepoId,
      remoteName: tracking.remoteName,
      prune: DEFAULT_FETCH_PRUNE,
      authMode: 'foregroundInteractive',
      expectedStateVersion: snapshot.stateVersion,
    });

    try {
      if (onFetch !== undefined) {
        await onFetch(payload);
      } else if (resolvedActions.hasHandler(SYNC_ACTION_IDS.FETCH)) {
        const res = await resolvedActions.dispatchAction(
          SYNC_ACTION_IDS.FETCH,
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
        pendingKind = null;
        localCancelling = false;
        emitLocalFeedbackState(scope);
      }
    }
  }

  async function handlePullClick(
    strategyOverride?: PullStrategy,
  ): Promise<void> {
    if (!pullCapability.enabled || snapshot === null) {
      return;
    }
    const capturedRepoId = snapshot.repoId;
    const capturedGen = selectionGeneration;
    localOpSeq += 1;
    const opToken = `sync-pull-${capturedRepoId}-${capturedGen}-${localOpSeq}`;
    activeLocalOpToken = opToken;
    const scope = {
      repoId: capturedRepoId,
      generation: capturedGen,
      operationToken: opToken,
    };

    const strategyToUse = strategyOverride ?? activePullStrategy;
    pullMenuOpen = false;
    localError = null;
    localErrorOperationId = null;
    localErrorToken = null;
    localCancelling = false;
    pendingKind = 'pull';
    emitLocalFeedbackState(scope);

    // 修复 C-R1-P1-01：普通 Pull 不传 remoteName 与 branchName，绝不拼接本地分支短名，
    // 让 Git 完整尊重当前分支配置的上游跟踪关系（如本地 work 跟踪 upstream/main）。
    const payload = buildPullTriggerPayload({
      repoId: capturedRepoId,
      remoteName: null,
      branchName: null,
      strategy: strategyToUse,
      authMode: 'foregroundInteractive',
      expectedStateVersion: snapshot.stateVersion,
    });

    try {
      if (onPull !== undefined) {
        await onPull(payload);
      } else if (resolvedActions.hasHandler(SYNC_ACTION_IDS.PULL)) {
        const res = await resolvedActions.dispatchAction(
          SYNC_ACTION_IDS.PULL,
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
        pendingKind = null;
        localCancelling = false;
        emitLocalFeedbackState(scope);
      }
    }
  }

  function handleSelectPullStrategy(strategy: PullStrategy): void {
    localPullStrategy = strategy;
    onPullStrategyChange?.(strategy);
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
        (targetOpId !== null && scopedSyncState?.operationId !== targetOpId)
      ) {
        return;
      }
      localOpSeq += 1;
      localError = redactCommandError(normalizeCommandError(err));
      localErrorOperationId = targetOpId;
      localErrorToken = `sync-cancel-err-${capturedRepoId ?? 'none'}-${capturedGen}-${localOpSeq}`;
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
    const ext = scopedSyncState;
    const extMatchesSyncChannel =
      ext !== null &&
      ext.lastError !== null &&
      (ext.kind === null || ext.kind === 'fetch' || ext.kind === 'pull');
    const shouldDismissExternal =
      extMatchesSyncChannel &&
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
      channel: 'sync',
      operationId: visibleErrorOpId,
      operationToken: currentOpToken,
      errorToken: visibleErrorToken,
      errorSource: visibleSource,
      error: visibleError,
    };
    onDismissError?.(dismissContext);
  }
</script>

<div
  class={[
    'toolbar-sync-root',
    !inlineFeedback &&
      trackingSummaryMode === 'compact' &&
      'toolbar-sync-root-compact',
  ]}
  data-testid="toolbar-sync-root"
  data-feedback-layout={inlineFeedback ? 'inline' : 'docked'}
  data-sync-active={viewState.isRunning ? 'true' : 'false'}
  data-sync-kind={viewState.activeKind ?? ''}
  data-pull-strategy={activePullStrategy}
  data-upstream-status={tracking.upstreamStatus}
>
  {#if showBranchSummary}
    <SyncTrackingSummary {tracking} mode={trackingSummaryMode} />
  {/if}

  <div class="sync-controls" role="group" aria-label="远端拉取操作">
    <!-- Fetch 按钮（普通 Fetch 严禁默认强制 prune: true） -->
    <button
      type="button"
      class="sync-btn"
      data-testid="sync-fetch-btn"
      data-action-id={SYNC_ACTION_IDS.FETCH}
      disabled={!fetchCapability.enabled}
      aria-disabled={!fetchCapability.enabled ? 'true' : undefined}
      aria-busy={viewState.isRunning && viewState.activeKind === 'fetch' ? 'true' : undefined}
      aria-label={fetchCapability.title}
      title={fetchCapability.title}
      onclick={() => void handleFetchClick()}
    >
      <svg
        class="sync-btn-icon"
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        stroke-width="1.5"
        stroke-linecap="round"
        stroke-linejoin="round"
        aria-hidden="true"
      >
        <path d="M8 2.5v8.25" />
        <path d="M4.75 7.75 8 11l3.25-3.25" />
        <path d="M3 13.25h10" />
      </svg>
      <span class="sync-btn-label">Fetch</span>
    </button>

    <!-- Pull 组合按钮：左侧主按钮按当前策略执行 Pull，右侧下拉切换 Merge / Rebase -->
    <SyncPullSplitButton
      {activePullStrategy}
      {activePullOption}
      {pullCapability}
      {tracking}
      isRunning={viewState.isRunning}
      activeKind={viewState.activeKind}
      menuOpen={pullMenuOpen}
      onPullClick={() => void handlePullClick()}
      onMenuOpenChange={(nextOpen) => {
        pullMenuOpen = nextOpen;
      }}
      onSelectStrategy={handleSelectPullStrategy}
    />
  </div>

  {#if inlineFeedback}
    <SyncStatusFeedback
      isRunning={viewState.isRunning}
      activePhase={viewState.activePhase}
      activeKind={viewState.activeKind}
      activePercent={viewState.activePercent}
      isAuthWaiting={viewState.isAuthWaiting}
      authWaitingHint={viewState.authWaitingHint}
      activeProgressMessage={viewState.activeProgressMessage}
      {canCancel}
      isCancelling={viewState.isCancelling}
      effectiveError={viewState.effectiveError}
      onCancel={() => void handleCancelClick()}
      onDismissError={handleDismissError}
    />
  {/if}
</div>

<style>
  .toolbar-sync-root {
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

  /* 主工具栏紧凑外置反馈模式下内部全为不可压缩按钮与差值徽标，禁止外层收缩以防 Pull 策略下拉溢出覆盖相邻按钮（R2-P2-05） */
  .toolbar-sync-root-compact {
    flex: 0 0 auto;
    flex-shrink: 0;
    min-width: max-content;
  }

  .sync-controls {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    min-width: max-content;
    flex-shrink: 0;
  }

  .sync-btn {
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

  .sync-btn-icon {
    width: var(--toolbar-icon-size);
    height: var(--toolbar-icon-size);
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .sync-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .sync-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .sync-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .sync-btn-label {
    white-space: nowrap;
    flex-shrink: 0;
  }
</style>
