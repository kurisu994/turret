<script lang="ts">
  // 同步运行进度、AuthWaiting 认证提示、取消操作按钮与脱敏中文错误横幅
  import type { CommandError } from '$lib/ipc';
  import { formatSyncErrorMessage, formatSyncPhaseLabel } from './Sync.helpers';
  import type { SyncOperationKind } from './Sync.types';

  interface SyncStatusFeedbackProps {
    isRunning: boolean;
    activePhase: string | null;
    activeKind: SyncOperationKind | null;
    activePercent: number | null;
    isAuthWaiting: boolean;
    authWaitingHint: string;
    activeProgressMessage: string | null;
    canCancel: boolean;
    isCancelling: boolean;
    effectiveError: CommandError | null;
    onCancel: () => void;
    onDismissError: () => void;
  }

  let {
    isRunning,
    activePhase,
    activeKind,
    activePercent,
    isAuthWaiting,
    authWaitingHint,
    activeProgressMessage,
    canCancel,
    isCancelling,
    effectiveError,
    onCancel,
    onDismissError,
  }: SyncStatusFeedbackProps = $props();
</script>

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
        title="取消当前同步操作"
        aria-label="取消当前同步操作"
        disabled={isCancelling}
        aria-busy={isCancelling ? 'true' : undefined}
        onclick={onCancel}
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
      title="关闭同步错误提示"
      aria-label="关闭同步错误提示"
      onclick={onDismissError}
    >
      关闭
    </button>
  </div>
{/if}

<style>
  .sync-progress-region {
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

  .sync-cancel-btn:focus-visible,
  .sync-error-dismiss:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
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
    max-width: var(--toolbar-feedback-max-width);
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
