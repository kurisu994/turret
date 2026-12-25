<script module lang="ts">
  import type { ActionRuntimeContext } from '$lib/actions';
  import { normalizeCommandError, type CommandError } from '$lib/ipc';
  import type { PullStrategy } from '$lib/ipc_m11';
  import { actionsStore, type ActionsStore } from '$stores/actions.svelte';
  import { detectKeyboardPlatform } from '$stores/focus.svelte';
  import { redactActivityText, redactCommandError } from './Activity.redact';
  import {
    SYNC_ACTION_IDS,
    DEFAULT_FETCH_PRUNE,
    SYNC_DEFAULT_DELIVERED_WAVES,
    PULL_STRATEGY_OPTIONS,
    type PullStrategyOption,
    type SyncUpstreamStatus,
    type SyncOperationKind,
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
  import {
    isEventTargetInside,
    evaluateSyncActionCapability,
  } from './Sync.capability';
  export {
    SYNC_ACTION_IDS, DEFAULT_FETCH_PRUNE, SYNC_DEFAULT_DELIVERED_WAVES,
    PULL_STRATEGY_OPTIONS, createIdleSyncProgressState, isSyncAuthWaitingPhase,
    applySyncStreamFrame, formatUpstreamDisplayName, deriveSyncBranchTrackingInfo,
    buildFetchTriggerPayload, buildPullTriggerPayload, formatSyncErrorMessage,
    formatSyncPhaseLabel, evaluateSyncActionCapability, type PullStrategyOption,
    type SyncUpstreamStatus, type SyncOperationKind, type SyncProgressState,
    type SyncBranchTrackingInfo, type SyncFetchTriggerPayload, type SyncPullTriggerPayload,
    type SyncActionCapability, type SyncProps,
  };
</script>

<script lang="ts">
  // 工具栏同步控件实现：Fetch（默认 prune: false）、Pull（Merge / Rebase 下拉）、分支与上游差值、AuthWaiting 提示、进度与取消
  import { untrack } from 'svelte';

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

  let pullDropdownRootEl = $state<HTMLDivElement | null>(null);
  let pullToggleBtnEl = $state<HTMLButtonElement | null>(null);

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

  const externalRelevantActive = $derived<boolean>(
    syncState !== null &&
      syncState.active &&
      (syncState.kind === null ||
        syncState.kind === 'fetch' ||
        syncState.kind === 'pull'),
  );

  const anyExternalSyncActive = $derived<boolean>(
    syncState !== null && syncState.active,
  );

  const isRunning = $derived<boolean>(
    externalRelevantActive || pendingKind !== null,
  );

  const activeKind = $derived<SyncOperationKind | null>(
    externalRelevantActive ? (syncState?.kind ?? pendingKind) : pendingKind,
  );

  const activeOperationId = $derived<string | null>(
    externalRelevantActive ? (syncState?.operationId ?? null) : null,
  );

  const activePhase = $derived<string | null>(
    externalRelevantActive
      ? (syncState?.phase ?? (activeKind === 'pull' ? 'Pulling' : 'Fetching'))
      : pendingKind === 'pull'
        ? 'Pulling'
        : pendingKind === 'fetch'
          ? 'Fetching'
          : null,
  );

  const activePercent = $derived<number | null>(
    externalRelevantActive &&
      typeof syncState?.percent === 'number' &&
      Number.isFinite(syncState.percent)
      ? Math.max(0, Math.min(100, Math.round(syncState.percent)))
      : null,
  );

  const isAuthWaiting = $derived<boolean>(
    externalRelevantActive &&
      (syncState?.authWaiting === true || isSyncAuthWaitingPhase(syncState?.phase)),
  );

  const authWaitingHint = $derived<string>(
    redactActivityText(
      syncState?.authPromptHint && syncState.authPromptHint.trim().length > 0
        ? syncState.authPromptHint
        : '正在等待系统凭据助手或 SSH 交互认证完成…',
    ),
  );

  const activeProgressMessage = $derived<string | null>(
    externalRelevantActive &&
      syncState?.message !== null &&
      syncState?.message !== undefined &&
      syncState.message.trim().length > 0
      ? redactActivityText(syncState.message.trim())
      : null,
  );

  const isCancelling = $derived<boolean>(
    (externalRelevantActive && syncState?.cancelling === true) || localCancelling,
  );

  let lastTrackedSyncOperationId: string | null = null;
  // 外部同步结束或切换至新 operationId 时复位本地取消中标志，避免影响下一次同步取消按钮
  $effect(() => {
    const running = isRunning;
    const currentOpId = activeOperationId;
    if (!running || currentOpId !== lastTrackedSyncOperationId) {
      lastTrackedSyncOperationId = currentOpId;
      untrack(() => {
        localCancelling = false;
      });
    }
  });

  const effectiveError = $derived<CommandError | null>(
    localError !== null
      ? localError
      : syncState?.lastError !== null &&
          syncState?.lastError !== undefined &&
          syncState.lastError !== dismissedExternalErrorRef &&
          (syncState.kind === null ||
            syncState.kind === 'fetch' ||
            syncState.kind === 'pull')
        ? redactCommandError(syncState.lastError)
        : null,
  );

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
      isBusy: isBusy || anyExternalSyncActive || pendingKind !== null,
    };
  });

  const fetchCapability = $derived<SyncActionCapability>(
    evaluateSyncActionCapability(SYNC_ACTION_IDS.FETCH, runtimeContext, {
      snapshot,
      tracking,
      syncActive: anyExternalSyncActive || pendingKind !== null,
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
      syncActive: anyExternalSyncActive || pendingKind !== null,
      actions: resolvedActions,
      syncWithStore: shouldSyncWithActionsStore,
      deliveredWaves,
      deliveredActionIds,
      explicitOverride: canPull,
      platform,
    }),
  );

  function closePullMenu(restoreFocus = false): void {
    if (!pullMenuOpen) {
      return;
    }
    pullMenuOpen = false;
    if (restoreFocus) {
      pullToggleBtnEl?.focus();
    }
  }

  // Pull 策略菜单展开时监听 Escape 与外部点击自动关闭
  $effect(() => {
    if (!pullMenuOpen || typeof window === 'undefined') {
      return undefined;
    }
    const handleWindowKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        closePullMenu(true);
      }
    };
    const handleWindowPointerDown = (event: Event): void => {
      if (!isEventTargetInside(pullDropdownRootEl, event.target)) {
        closePullMenu(false);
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

  async function handleFetchClick(): Promise<void> {
    if (!fetchCapability.enabled || snapshot === null) {
      return;
    }
    closePullMenu(false);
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
    closePullMenu(false);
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
    closePullMenu(true);
  }

  async function handleCancelClick(): Promise<void> {
    if (!isRunning || isCancelling || !canCancel || onCancel === undefined) {
      return;
    }
    const targetOpId = activeOperationId;
    localCancelling = true;
    try {
      const accepted = await onCancel(targetOpId);
      // 修复 P2-02：取消回调返回 false 时立即复位 localCancelling，允许用户在同一次操作中重新点击取消
      if (accepted === false && activeOperationId === targetOpId) {
        localCancelling = false;
      }
    } catch (err) {
      localError = redactCommandError(normalizeCommandError(err));
      if (activeOperationId === targetOpId) {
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
  data-sync-active={isRunning ? 'true' : 'false'}
  data-sync-kind={activeKind ?? ''}
  data-pull-strategy={activePullStrategy}
  data-upstream-status={tracking.upstreamStatus}
>
  {#if showBranchSummary}
    <div
      class="sync-tracking-summary"
      data-testid="sync-tracking-summary"
      title={tracking.upstreamDisplayName
        ? `${tracking.headDisplayLabel} ⇄ ${tracking.upstreamDisplayName}`
        : tracking.headDisplayLabel}
    >
      <span
        class={[
          'sync-branch-label',
          tracking.headKind === 'Detached' && 'sync-branch-detached',
        ]}
        data-testid="sync-current-branch"
      >
        {tracking.headDisplayLabel}
      </span>

      {#if tracking.hasRepo}
        <span class="sync-tracking-arrow" aria-hidden="true">⇄</span>
        {#if tracking.upstreamStatus === 'configured' && tracking.upstreamDisplayName}
          <span
            class="sync-upstream-label"
            data-testid="sync-upstream-name"
            title={tracking.upstreamFullName ?? tracking.upstreamDisplayName}
          >
            {tracking.upstreamDisplayName}
          </span>
        {:else if tracking.upstreamStatus === 'none'}
          <span
            class="sync-upstream-label sync-upstream-none"
            data-testid="sync-upstream-name"
          >
            未配置上游
          </span>
        {:else}
          <span
            class="sync-upstream-label sync-upstream-unknown"
            data-testid="sync-upstream-name"
          >
            上游待确认
          </span>
        {/if}

        {#if tracking.hasAheadBehind || tracking.ahead > 0 || tracking.behind > 0}
          <span
            class="sync-ahead-behind"
            data-testid="sync-ahead-behind"
            aria-label={`领先 ${tracking.ahead} 个提交，落后 ${tracking.behind} 个提交`}
          >
            <span
              class="sync-delta-badge sync-delta-ahead"
              data-testid="sync-ahead-count"
              title={`领先上游 ${tracking.ahead} 个提交`}
            >
              ↑{tracking.ahead}
            </span>
            <span
              class="sync-delta-badge sync-delta-behind"
              data-testid="sync-behind-count"
              title={`落后上游 ${tracking.behind} 个提交`}
            >
              ↓{tracking.behind}
            </span>
            {#if tracking.diverged}
              <span
                class="sync-delta-badge sync-delta-diverged"
                data-testid="sync-diverged-badge"
                title="本地与上游已分叉"
              >
                分叉
              </span>
            {/if}
          </span>
        {/if}
      {/if}
    </div>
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
      aria-busy={isRunning && activeKind === 'fetch' ? 'true' : undefined}
      title={fetchCapability.title}
      onclick={() => void handleFetchClick()}
    >
      <span class="sync-btn-label">Fetch</span>
    </button>

    <!-- Pull 组合按钮：左侧主按钮按当前策略执行 Pull，右侧下拉切换 Merge / Rebase -->
    <div
      class="sync-pull-split"
      data-testid="sync-pull-split"
      {@attach (node) => {
        pullDropdownRootEl = node;
        return () => {
          pullDropdownRootEl = null;
        };
      }}
    >
      <button
        type="button"
        class="sync-btn sync-pull-main-btn"
        data-testid="sync-pull-btn"
        data-action-id={SYNC_ACTION_IDS.PULL}
        data-pull-strategy={activePullStrategy}
        disabled={!pullCapability.enabled}
        aria-disabled={!pullCapability.enabled ? 'true' : undefined}
        aria-busy={isRunning && activeKind === 'pull' ? 'true' : undefined}
        title={`${pullCapability.title}（当前策略：${activePullOption.shortLabel}）`}
        onclick={() => void handlePullClick()}
      >
        <span class="sync-btn-label">Pull</span>
        <span
          class="sync-strategy-chip"
          data-testid="sync-pull-strategy-badge"
        >
          {activePullOption.shortLabel}
        </span>
        {#if tracking.behind > 0}
          <span
            class="sync-btn-count"
            data-testid="sync-pull-behind-badge"
          >
            ↓{tracking.behind}
          </span>
        {/if}
      </button>

      <button
        type="button"
        class={[
          'sync-btn',
          'sync-pull-toggle-btn',
          pullMenuOpen && 'sync-btn-active',
        ]}
        data-testid="sync-pull-strategy-toggle"
        aria-label="选择 Pull 策略"
        aria-haspopup="menu"
        aria-expanded={pullMenuOpen}
        disabled={!tracking.hasRepo || isRunning}
        title="切换 Pull 策略（Merge / Rebase）"
        {@attach (node) => {
          pullToggleBtnEl = node;
          return () => {
            pullToggleBtnEl = null;
          };
        }}
        onclick={() => {
          pullMenuOpen = !pullMenuOpen;
        }}
      >
        <span aria-hidden="true">▾</span>
      </button>

      {#if pullMenuOpen}
        <div
          class="sync-strategy-menu"
          role="menu"
          aria-label="Pull 策略选择"
          data-testid="sync-pull-strategy-menu"
        >
          <div class="sync-strategy-menu-header">选择 Pull 策略</div>
          {#each PULL_STRATEGY_OPTIONS as option (option.value)}
            {@const isSelected = activePullStrategy === option.value}
            <button
              type="button"
              role="menuitemradio"
              aria-checked={isSelected}
              class={[
                'sync-strategy-option',
                isSelected && 'sync-strategy-option-selected',
              ]}
              data-testid={`sync-pull-strategy-${option.value}`}
              data-strategy-value={option.value}
              onclick={() => handleSelectPullStrategy(option.value)}
            >
              <span class="sync-strategy-option-top">
                <span class="sync-strategy-check" aria-hidden="true">
                  {isSelected ? '✓' : ''}
                </span>
                <span class="sync-strategy-option-label">{option.label}</span>
              </span>
              <span class="sync-strategy-option-desc">{option.description}</span>
            </button>
          {/each}
        </div>
      {/if}
    </div>
  </div>

  {#if isRunning}
    <div
      class={[
        'sync-progress-region',
        isAuthWaiting && 'sync-progress-auth-waiting',
      ]}
      role="status"
      aria-live="polite"
      data-testid="sync-progress-region"
      data-auth-waiting={isAuthWaiting ? 'true' : 'false'}
    >
      <span class="sync-progress-phase" data-testid="sync-progress-phase">
        {formatSyncPhaseLabel(activePhase, activeKind)}
      </span>

      {#if activePercent !== null}
        <span class="sync-progress-percent" data-testid="sync-progress-percent">
          {activePercent}%
        </span>
      {/if}

      {#if isAuthWaiting}
        <span
          class="sync-auth-waiting-badge"
          data-testid="sync-auth-waiting"
          title={authWaitingHint}
        >
          等待系统认证：{authWaitingHint}
        </span>
      {:else if activeProgressMessage}
        <span
          class="sync-progress-message"
          data-testid="sync-progress-message"
          title={activeProgressMessage}
        >
          {activeProgressMessage}
        </span>
      {/if}

      {#if canCancel}
        <button
          type="button"
          class="sync-cancel-btn"
          data-testid="sync-cancel-btn"
          disabled={isCancelling}
          aria-busy={isCancelling ? 'true' : undefined}
          onclick={() => void handleCancelClick()}
        >
          {isCancelling ? '取消中…' : '取消'}
        </button>
      {/if}
    </div>
  {/if}

  {#if effectiveError !== null}
    <div
      class="sync-error-banner"
      role="alert"
      data-testid="sync-error-banner"
      data-error-code={effectiveError.code}
    >
      <span
        class="sync-error-text"
        title={formatSyncErrorMessage(effectiveError)}
      >
        {formatSyncErrorMessage(effectiveError)}
      </span>
      <button
        type="button"
        class="sync-error-dismiss"
        data-testid="sync-error-dismiss"
        aria-label="关闭同步错误提示"
        onclick={handleDismissError}
      >
        关闭
      </button>
    </div>
  {/if}
</div>

<style>
  .toolbar-sync-root {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    flex-shrink: 0;
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    color: var(--text-primary);
  }

  .sync-tracking-summary {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    max-width: 320px;
    min-width: 0;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
  }

  .sync-branch-label,
  .sync-upstream-label {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .sync-branch-label {
    font-weight: 600;
    color: var(--text-primary);
  }

  .sync-branch-detached {
    color: var(--status-warning-text);
  }

  .sync-tracking-arrow {
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .sync-upstream-label {
    color: var(--text-secondary);
  }

  .sync-upstream-none,
  .sync-upstream-unknown {
    font-family: var(--font-sans);
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .sync-ahead-behind {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    flex-shrink: 0;
  }

  .sync-delta-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-delta-ahead {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .sync-delta-behind {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .sync-delta-diverged {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-family: var(--font-sans);
  }

  .sync-controls {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .sync-pull-split {
    position: relative;
    display: inline-flex;
    align-items: stretch;
    flex-shrink: 0;
  }

  .sync-btn {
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
    flex-shrink: 0;
  }

  .sync-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .sync-btn:focus-visible,
  .sync-cancel-btn:focus-visible,
  .sync-error-dismiss:focus-visible,
  .sync-strategy-option:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .sync-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .sync-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .sync-btn-label {
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-pull-main-btn {
    border-top-right-radius: 0;
    border-bottom-right-radius: 0;
  }

  .sync-pull-toggle-btn {
    border-top-left-radius: 0;
    border-bottom-left-radius: 0;
    border-left: none;
    padding: var(--space-1) var(--space-1);
  }

  .sync-strategy-chip {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-btn-count {
    font-family: var(--font-mono);
    font-weight: 600;
    color: var(--status-warning-text);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-strategy-menu {
    position: absolute;
    top: calc(100% + var(--space-1));
    right: 0;
    z-index: 40;
    min-width: 230px;
    padding: var(--space-1);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    box-shadow: 0 8px 24px rgba(0, 0, 0, 0.16);
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .sync-strategy-menu-header {
    padding: var(--space-half) var(--space-2);
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-muted);
    letter-spacing: var(--letter-spacing-heading);
    white-space: nowrap;
  }

  .sync-strategy-option {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-half);
    width: 100%;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    text-align: left;
    cursor: pointer;
  }

  .sync-strategy-option:hover {
    background: var(--bg-surface-hover);
  }

  .sync-strategy-option-selected {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .sync-strategy-option-top {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    font-weight: 600;
    white-space: nowrap;
  }

  .sync-strategy-check {
    display: inline-block;
    width: 12px;
    color: var(--accent-primary);
    font-family: var(--font-mono);
  }

  .sync-strategy-option-label {
    white-space: nowrap;
  }

  .sync-strategy-option-desc {
    padding-left: 16px;
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
  }

  .sync-progress-region {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    max-width: 380px;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .sync-progress-auth-waiting {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--status-warning-text);
  }

  .sync-progress-phase,
  .sync-progress-percent {
    font-family: var(--font-mono);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-auth-waiting-badge,
  .sync-progress-message {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .sync-auth-waiting-badge {
    font-weight: 600;
  }

  .sync-cancel-btn,
  .sync-error-dismiss {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-cancel-btn:hover:not(:disabled),
  .sync-error-dismiss:hover {
    background: var(--bg-surface-hover);
  }

  .sync-cancel-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  .sync-error-banner {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    max-width: 380px;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--status-error-text);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .sync-error-text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
