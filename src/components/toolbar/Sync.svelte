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
    type SyncProgressState,
    type SyncBranchTrackingInfo, type SyncFetchTriggerPayload, type SyncPullTriggerPayload,
    type SyncActionCapability, type SyncProps,
  };
</script>

<script lang="ts">
  // 工具栏同步控件实现：Fetch（默认 prune: false）、Pull（Merge / Rebase 下拉）、分支与上游差值、AuthWaiting 提示、进度与取消
  import { untrack } from 'svelte';
  import {
    deriveSyncViewState,
    type SyncDerivedViewState,
  } from './Sync.viewState';
  import SyncPullSplitButton from './SyncPullSplitButton.svelte';
  import SyncStatusFeedback from './SyncStatusFeedback.svelte';
  import SyncTrackingSummary from './SyncTrackingSummary.svelte';

  let {
    snapshot = null,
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
  let dismissedExternalErrorRef = $state<CommandError | null>(null);

  // 受控 pullStrategy 变化时同步内部状态
  $effect(() => {
    const ext = pullStrategy;
    if (ext !== undefined) {
      untrack(() => {
        localPullStrategy = ext;
      });
    }
  });

  // 外部错误变更时清除旧的忽略标记
  $effect(() => {
    const extErr = syncState?.lastError ?? null;
    if (extErr !== dismissedExternalErrorRef && extErr === null) {
      untrack(() => {
        dismissedExternalErrorRef = null;
      });
    }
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
      syncState,
      pendingKind,
      localCancelling,
      localError,
      dismissedExternalErrorRef,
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
    pullMenuOpen = false;
    localError = null;
    localCancelling = false;
    pendingKind = 'fetch';

    // 修复 R2-P0-01：普通 Fetch 严禁默认强制 prune: true，显式传入 prune: DEFAULT_FETCH_PRUNE (false)
    const payload = buildFetchTriggerPayload({
      repoId: snapshot.repoId,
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
        if (!res.executed && res.error) {
          localError = redactCommandError(res.error);
        }
      }
    } catch (err) {
      const normalized = redactCommandError(normalizeCommandError(err));
      if (normalized.code !== 'Cancelled') {
        localError = normalized;
      }
    } finally {
      pendingKind = null;
      localCancelling = false;
    }
  }

  async function handlePullClick(
    strategyOverride?: PullStrategy,
  ): Promise<void> {
    if (!pullCapability.enabled || snapshot === null) {
      return;
    }
    const strategyToUse = strategyOverride ?? activePullStrategy;
    pullMenuOpen = false;
    localError = null;
    localCancelling = false;
    pendingKind = 'pull';

    // 修复 C-R1-P1-01：普通 Pull 不传 remoteName 与 branchName，绝不拼接本地分支短名，
    // 让 Git 完整尊重当前分支配置的上游跟踪关系（如本地 work 跟踪 upstream/main）。
    const payload = buildPullTriggerPayload({
      repoId: snapshot.repoId,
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
        if (!res.executed && res.error) {
          localError = redactCommandError(res.error);
        }
      }
    } catch (err) {
      const normalized = redactCommandError(normalizeCommandError(err));
      if (normalized.code !== 'Cancelled') {
        localError = normalized;
      }
    } finally {
      pendingKind = null;
      localCancelling = false;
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
    const targetOpId = viewState.activeOperationId;
    localCancelling = true;
    try {
      const accepted = await onCancel(targetOpId);
      // 修复 P2-02：取消回调返回 false 时立即复位 localCancelling，允许用户在同一次操作中重新点击取消
      if (accepted === false && viewState.activeOperationId === targetOpId) {
        localCancelling = false;
      }
    } catch (err) {
      localError = redactCommandError(normalizeCommandError(err));
      if (viewState.activeOperationId === targetOpId) {
        localCancelling = false;
      }
    }
  }

  function handleDismissError(): void {
    if (localError !== null) {
      localError = null;
    }
    if (syncState?.lastError) {
      dismissedExternalErrorRef = syncState.lastError;
    }
    onDismissError?.();
  }
</script>

<div
  class="toolbar-sync-root"
  data-testid="toolbar-sync-root"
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
</div>

<style>
  .toolbar-sync-root {
    display: inline-flex;
    align-items: center;
    gap: var(--toolbar-group-gap);
    min-width: 0;
    flex-shrink: 0;
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    color: var(--text-primary);
  }

  .sync-controls {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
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
