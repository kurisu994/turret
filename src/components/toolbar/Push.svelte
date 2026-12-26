<script module lang="ts">
  import type { ActionRuntimeContext } from '$lib/actions';
  import { normalizeCommandError, type CommandError } from '$lib/ipc';
  import { actionsStore, type ActionsStore } from '$stores/actions.svelte';
  import { detectKeyboardPlatform } from '$stores/focus.svelte';
  import { redactActivityText, redactCommandError } from './Activity.redact';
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
  import { untrack } from 'svelte';

  let {
    snapshot = null,
    refs = null,
    upstreamStatus = undefined,
    pushState = null,
    rejectedNonFastForward = false,
    nonFastForwardDetail = null,
    actions = undefined,
    focusScope = undefined,
    isTextInputFocused = undefined,
    syncActionEnablementWithStore = undefined,
    deliveredWaves = undefined,
    deliveredActionIds = undefined,
    isBusy = false,
    canPush = undefined,
    canCancel = true,
    platform = detectKeyboardPlatform(),
    onPush = undefined,
    onCancel = undefined,
    onRequestPull = undefined,
    onDismissError = undefined,
  }: PushProps = $props();

  const resolvedActions = $derived<ActionsStore>(actions ?? actionsStore);
  const shouldSyncWithActionsStore = $derived<boolean>(
    syncActionEnablementWithStore ??
      (actions !== undefined &&
        actions !== actionsStore &&
        deliveredWaves === undefined &&
        deliveredActionIds === undefined),
  );

  /** 本地非快进拒推记录（绑定仓库、分支与 HEAD OID，防止切分支/Pull 后残留旧提示） */
  interface LocalNonFastForwardRecord {
    repoId: string;
    branchName: string | null;
    headOid: string | null;
    detail: string | null;
  }

  let pendingPush = $state<boolean>(false);
  let localCancelling = $state<boolean>(false);
  let localError = $state<CommandError | null>(null);
  let localNonFastForwardRecord = $state<LocalNonFastForwardRecord | null>(null);
  let dismissedExternalErrorRef = $state<CommandError | null>(null);
  let dismissedExternalNff = $state<boolean>(false);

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
    const extErr = pushState?.lastError ?? null;
    if (extErr === null && dismissedExternalErrorRef !== null) {
      untrack(() => {
        dismissedExternalErrorRef = null;
      });
    }
  });

  const upstreamInfo = $derived<PushUpstreamInfo>(
    derivePushUpstreamInfo(snapshot, refs, upstreamStatus),
  );

  const externalPushActive = $derived<boolean>(
    pushState !== null &&
      pushState.active &&
      (pushState.kind === 'push' || pushState.kind === null),
  );

  const anyExternalSyncActive = $derived<boolean>(
    pushState !== null && pushState.active,
  );

  const isRunning = $derived<boolean>(externalPushActive || pendingPush);

  const activeOperationId = $derived<string | null>(
    externalPushActive ? (pushState?.operationId ?? null) : null,
  );

  const activePhase = $derived<string | null>(
    externalPushActive
      ? (pushState?.phase ?? 'Pushing')
      : pendingPush
        ? 'Pushing'
        : null,
  );

  const activePercent = $derived<number | null>(
    externalPushActive &&
      typeof pushState?.percent === 'number' &&
      Number.isFinite(pushState.percent)
      ? Math.max(0, Math.min(100, Math.round(pushState.percent)))
      : null,
  );

  const isAuthWaiting = $derived<boolean>(
    externalPushActive &&
      (pushState?.authWaiting === true ||
        isPushAuthWaitingPhase(pushState?.phase)),
  );

  const authWaitingHint = $derived<string>(
    redactActivityText(
      pushState?.authPromptHint && pushState.authPromptHint.trim().length > 0
        ? pushState.authPromptHint
        : '正在等待系统凭据助手或 SSH 交互认证完成…',
    ),
  );

  const activeProgressMessage = $derived<string | null>(
    externalPushActive &&
      pushState?.message !== null &&
      pushState?.message !== undefined &&
      pushState.message.trim().length > 0
      ? redactActivityText(pushState.message.trim())
      : null,
  );

  const isCancelling = $derived<boolean>(
    (externalPushActive && pushState?.cancelling === true) || localCancelling,
  );

  let lastTrackedPushOperationId: string | null = null;
  // 外部推送结束或切换至新 operationId 时复位本地取消中标志，避免影响下一次推送取消按钮
  $effect(() => {
    const running = isRunning;
    const currentOpId = activeOperationId;
    if (!running || currentOpId !== lastTrackedPushOperationId) {
      lastTrackedPushOperationId = currentOpId;
      untrack(() => {
        localCancelling = false;
      });
    }
  });

  const activeLocalNonFastForward = $derived<LocalNonFastForwardRecord | null>(
    localNonFastForwardRecord !== null &&
      currentNffBinding.repoId !== null &&
      localNonFastForwardRecord.repoId === currentNffBinding.repoId &&
      localNonFastForwardRecord.branchName === currentNffBinding.branchName &&
      localNonFastForwardRecord.headOid === currentNffBinding.headOid
      ? localNonFastForwardRecord
      : null,
  );

  const showNonFastForward = $derived<boolean>(
    activeLocalNonFastForward !== null ||
      (rejectedNonFastForward && !dismissedExternalNff),
  );

  const effectiveNonFastForwardDetail = $derived<string | null>(
    activeLocalNonFastForward !== null && activeLocalNonFastForward.detail !== null
      ? redactActivityText(activeLocalNonFastForward.detail)
      : rejectedNonFastForward &&
          !dismissedExternalNff &&
          nonFastForwardDetail !== null &&
          nonFastForwardDetail.trim().length > 0
        ? redactActivityText(nonFastForwardDetail.trim())
        : null,
  );

  const effectiveError = $derived<CommandError | null>(
    localError !== null
      ? localError
      : pushState?.lastError !== null &&
          pushState?.lastError !== undefined &&
          pushState.lastError !== dismissedExternalErrorRef &&
          (pushState.kind === 'push' || pushState.kind === null)
        ? redactCommandError(pushState.lastError)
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
      hasUpstream: upstreamInfo.upstreamStatus === 'configured',
      isBusy: isBusy || anyExternalSyncActive || pendingPush,
    };
  });

  const pushCapability = $derived<PushActionCapability>(
    evaluatePushActionCapability(runtimeContext, {
      snapshot,
      upstreamInfo,
      syncActive: anyExternalSyncActive || pendingPush,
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
    const capturedBranchName =
      snapshot.headKind === 'Normal' ? snapshot.headBranch : null;
    const capturedHeadOid = snapshot.headOid;

    localError = null;
    localNonFastForwardRecord = null;
    localCancelling = false;
    pendingPush = true;

    // 修复 C-R1-P0-03：普通 Push 未指定显式远端，由后端按 pushRemote -> pushDefault -> branch.remote -> origin 解析
    const payload = buildPushTriggerPayload({
      snapshot,
      upstreamInfo,
      authMode: 'foregroundInteractive',
    });

    try {
      if (onPush !== undefined) {
        const result = await onPush(payload);
        if (result !== undefined && result !== null && result.rejectedNonFastForward) {
          // 仅当仓库、当前分支与 HEAD OID 未发生切换时才绑定并展示本地非快进拒推状态（P2-03）
          const latestBinding = currentNffBinding;
          if (
            latestBinding.repoId === capturedRepoId &&
            latestBinding.branchName === capturedBranchName &&
            latestBinding.headOid === capturedHeadOid
          ) {
            const diag = result.diagnosticOutput.trim();
            localNonFastForwardRecord = {
              repoId: capturedRepoId,
              branchName: capturedBranchName,
              headOid: capturedHeadOid,
              detail: diag.length > 0 ? diag : null,
            };
          }
        }
      } else if (resolvedActions.hasHandler(PUSH_ACTION_IDS.PUSH)) {
        const res = await resolvedActions.dispatchAction(
          PUSH_ACTION_IDS.PUSH,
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
      pendingPush = false;
      localCancelling = false;
    }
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
    localError = null;
    if (pushState?.lastError) {
      dismissedExternalErrorRef = pushState.lastError;
    }
    onDismissError?.();
  }

  function handleDismissNonFastForward(): void {
    localNonFastForwardRecord = null;
    dismissedExternalNff = true;
    onDismissError?.();
  }
</script>

<div
  class="toolbar-push-root"
  data-testid="toolbar-push-root"
  data-push-mode={upstreamInfo.isPublishMode ? 'publish' : 'push'}
  data-upstream-status={upstreamInfo.upstreamStatus}
  data-push-active={isRunning ? 'true' : 'false'}
>
  <button
    type="button"
    class={[
      'push-btn',
      upstreamInfo.isPublishMode && 'push-btn-publish',
    ]}
    data-testid="toolbar-push-btn"
    data-action-id={PUSH_ACTION_IDS.PUSH}
    data-push-mode={upstreamInfo.isPublishMode ? 'publish' : 'push'}
    data-upstream-status={upstreamInfo.upstreamStatus}
    disabled={!pushCapability.enabled}
    aria-disabled={!pushCapability.enabled ? 'true' : undefined}
    aria-busy={isRunning ? 'true' : undefined}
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

  {#if isRunning}
    <div
      class={[
        'push-progress-region',
        isAuthWaiting && 'push-progress-auth-waiting',
      ]}
      role="status"
      aria-live="polite"
      data-testid="push-progress-region"
      data-auth-waiting={isAuthWaiting ? 'true' : 'false'}
    >
      <span class="push-progress-phase" data-testid="push-progress-phase">
        {formatPushPhaseLabel(activePhase)}
      </span>

      {#if activePercent !== null}
        <span class="push-progress-percent" data-testid="push-progress-percent">
          {activePercent}%
        </span>
      {/if}

      {#if isAuthWaiting}
        <span
          class="push-auth-waiting-badge"
          data-testid="push-auth-waiting"
          title={authWaitingHint}
        >
          等待系统认证：{authWaitingHint}
        </span>
      {:else if activeProgressMessage}
        <span
          class="push-progress-message"
          data-testid="push-progress-message"
          title={activeProgressMessage}
        >
          {activeProgressMessage}
        </span>
      {/if}

      {#if canCancel}
        <button
          type="button"
          class="push-cancel-btn"
          data-testid="push-cancel-btn"
          title="取消当前推送操作"
          aria-label="取消当前推送操作"
          disabled={isCancelling}
          aria-busy={isCancelling ? 'true' : undefined}
          onclick={() => void handleCancelClick()}
        >
          {isCancelling ? '取消中…' : '取消'}
        </button>
      {/if}
    </div>
  {/if}

  {#if showNonFastForward}
    <div
      class="push-nff-banner"
      role="alert"
      data-testid="push-non-fast-forward-notice"
    >
      <span
        class="push-nff-text"
        title={effectiveNonFastForwardDetail ??
          '远端包含本地尚未同步的提交，推送被非快进拒绝'}
      >
        推送被远端拒绝（非快进）：远端分支存在本地未同步的提交，已中止推送且绝不自动强推。请先执行 Pull 整合远端提交后再推送。
      </span>
      {#if onRequestPull !== undefined}
        <button
          type="button"
          class="push-nff-action-btn"
          data-testid="push-pull-first-btn"
          title="先执行 Pull 整合远端提交"
          aria-label="先执行 Pull 整合远端提交"
          onclick={() => void onRequestPull?.()}
        >
          先 Pull 整合
        </button>
      {/if}
      <button
        type="button"
        class="push-dismiss-btn"
        data-testid="push-nff-dismiss-btn"
        title="关闭非快进拒推提示"
        aria-label="关闭非快进拒推提示"
        onclick={handleDismissNonFastForward}
      >
        关闭
      </button>
    </div>
  {/if}

  {#if effectiveError !== null}
    <div
      class="push-error-banner"
      role="alert"
      data-testid="push-error-banner"
      data-error-code={effectiveError.code}
    >
      <span
        class="push-error-text"
        title={formatPushErrorMessage(effectiveError)}
      >
        {formatPushErrorMessage(effectiveError)}
      </span>
      <button
        type="button"
        class="push-dismiss-btn"
        data-testid="push-error-dismiss"
        title="关闭推送错误提示"
        aria-label="关闭推送错误提示"
        onclick={handleDismissError}
      >
        关闭
      </button>
    </div>
  {/if}
</div>

<style>
  .toolbar-push-root {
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

  .push-btn:focus-visible,
  .push-cancel-btn:focus-visible,
  .push-nff-action-btn:focus-visible,
  .push-dismiss-btn:focus-visible {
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

  .push-progress-region {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    max-width: var(--toolbar-feedback-max-width);
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .push-progress-auth-waiting {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--status-warning-text);
  }

  .push-progress-phase,
  .push-progress-percent {
    font-family: var(--font-mono);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .push-auth-waiting-badge,
  .push-progress-message {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .push-auth-waiting-badge {
    font-weight: 600;
  }

  .push-nff-banner {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    max-width: var(--toolbar-feedback-max-width);
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--status-warning-text);
    border-radius: var(--radius-sm);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .push-nff-text,
  .push-error-text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .push-error-banner {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    max-width: var(--toolbar-feedback-max-width);
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--status-error-text);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .push-cancel-btn,
  .push-nff-action-btn,
  .push-dismiss-btn {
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

  .push-nff-action-btn {
    border-color: var(--accent-primary);
    color: var(--accent-primary);
    font-weight: 600;
  }

  .push-cancel-btn:hover:not(:disabled),
  .push-nff-action-btn:hover,
  .push-dismiss-btn:hover {
    background: var(--bg-surface-hover);
  }

  .push-cancel-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }
</style>
