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
    /** 渲染模式：inline 用于独立挂载 Sync 控件，docked 用于主工具栏下方独立反馈条，避免挤压单行主工具栏 */
    layout?: 'inline' | 'docked';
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
    layout = 'inline',
    onCancel,
    onDismissError,
  }: SyncStatusFeedbackProps = $props();

  const isDocked = $derived<boolean>(layout === 'docked');
</script>

{#if isRunning}
  <div
    class={[
      'sync-progress-region',
      isAuthWaiting && 'sync-progress-auth-waiting',
      isDocked && 'sync-feedback-docked',
    ]}
    role="status"
    aria-live="polite"
    data-testid="sync-progress-region"
    data-auth-waiting={isAuthWaiting ? 'true' : 'false'}
    data-feedback-layout={layout}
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
    class={['sync-error-banner', isDocked && 'sync-feedback-docked']}
    role="alert"
    data-testid="sync-error-banner"
    data-error-code={effectiveError.code}
    data-feedback-layout={layout}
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
    flex: 0 1 auto;
    min-width: 0;
    max-width: var(--toolbar-feedback-max-width);
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    box-sizing: border-box;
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
    flex: 0 1 auto;
    min-width: 0;
    max-width: var(--toolbar-feedback-max-width);
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--status-error-text);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    box-sizing: border-box;
  }

  /* 独立停靠反馈条模式：共享视口整行并按剩余空间弹性分配，绝不占用单行主工具栏宽度 */
  .sync-feedback-docked {
    flex: 1 1 280px;
    max-width: 100%;
  }

  .sync-error-text {
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
