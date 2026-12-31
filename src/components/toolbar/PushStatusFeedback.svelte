<script lang="ts">
  // 推送运行进度、AuthWaiting 认证提示、非快进拒推提示与脱敏中文错误横幅（支持内联与主工具栏下方独立停靠两种布局）
  import type { CommandError } from '$lib/ipc';
  import type { NonFastForwardRefreshStatus } from '../../app/repo-operation-state.svelte';
  import { formatPushErrorMessage, formatPushPhaseLabel } from './Push.helpers';

  interface PushStatusFeedbackProps {
    isRunning: boolean;
    activePhase: string | null;
    activePercent: number | null;
    isAuthWaiting: boolean;
    authWaitingHint: string;
    activeProgressMessage: string | null;
    canCancel: boolean;
    isCancelling: boolean;
    showNonFastForward: boolean;
    effectiveNonFastForwardDetail: string | null;
    /** 非快进拒推同时伴随写后状态刷新失败时在黄色横幅合并展示刷新告警（P2-08） */
    nonFastForwardRefreshFailed?: boolean;
    /** 写后状态刷新失败的脱敏详情（P2-08） */
    nonFastForwardRefreshError?: string | null;
    /** 补偿刷新当前状态（idle / retrying / failed，P2-06） */
    nonFastForwardRefreshStatus?: NonFastForwardRefreshStatus;
    effectiveError: CommandError | null;
    /** 渲染模式：inline 用于独立挂载 Push 控件，docked 用于主工具栏下方独立反馈条，避免挤压单行主工具栏 */
    layout?: 'inline' | 'docked';
    /** 是否禁用非快进拒推横幅内的「先 Pull 整合」按钮（恢复锁/确认模态/写阻断期间同步禁用，R3-P1-05） */
    pullDisabled?: boolean;
    /** 禁用「先 Pull 整合」按钮时的中文原因提示 */
    pullDisabledReason?: string | null;
    onCancel: () => void;
    onRequestPull?: () => void | Promise<void>;
    onDismissNonFastForward: () => void;
    onDismissError: () => void;
  }

  let {
    isRunning,
    activePhase,
    activePercent,
    isAuthWaiting,
    authWaitingHint,
    activeProgressMessage,
    canCancel,
    isCancelling,
    showNonFastForward,
    effectiveNonFastForwardDetail,
    nonFastForwardRefreshFailed = false,
    nonFastForwardRefreshError = null,
    nonFastForwardRefreshStatus = undefined,
    effectiveError,
    layout = 'inline',
    pullDisabled = false,
    pullDisabledReason = null,
    onCancel,
    onRequestPull = undefined,
    onDismissNonFastForward,
    onDismissError,
  }: PushStatusFeedbackProps = $props();

  const isDocked = $derived<boolean>(layout === 'docked');
  const effectiveRefreshStatus = $derived<NonFastForwardRefreshStatus>(
    !nonFastForwardRefreshFailed
      ? 'idle'
      : (nonFastForwardRefreshStatus ?? 'retrying'),
  );
  const nffRefreshWarningText = $derived.by<string | null>(() => {
    if (!nonFastForwardRefreshFailed || effectiveRefreshStatus === 'idle') {
      return null;
    }
    const reason =
      nonFastForwardRefreshError !== null &&
      nonFastForwardRefreshError.trim().length > 0
        ? nonFastForwardRefreshError.trim()
        : null;
    if (effectiveRefreshStatus === 'failed') {
      return reason !== null
        ? `写后状态刷新及补偿刷新均失败（${reason}），请点击工具栏「刷新」手动核对仓库状态后再操作。`
        : '写后状态刷新及补偿刷新均失败，请点击工具栏「刷新」手动核对仓库状态后再操作。';
    }
    return reason !== null
      ? `写后状态刷新失败（${reason}），正在尝试补偿刷新，请待状态同步后再操作。`
      : '写后状态刷新失败，正在尝试补偿刷新，请待状态同步后再操作。';
  });
  const nffTooltipText = $derived<string>(
    [
      effectiveNonFastForwardDetail ??
        '远端包含本地尚未同步的提交，推送被非快进拒绝',
      nffRefreshWarningText,
    ]
      .filter((part): part is string => part !== null && part.length > 0)
      .join('；'),
  );
</script>

{#if isRunning}
  <div
    class={[
      'push-progress-region',
      isAuthWaiting && 'push-progress-auth-waiting',
      isDocked && 'push-feedback-docked',
    ]}
    role="status"
    aria-live="polite"
    data-testid="push-progress-region"
    data-auth-waiting={isAuthWaiting ? 'true' : 'false'}
    data-feedback-layout={layout}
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
        onclick={onCancel}
      >
        {isCancelling ? '取消中…' : '取消'}
      </button>
    {/if}
  </div>
{/if}

{#if showNonFastForward}
  <div
    class={[
      'push-nff-banner',
      nonFastForwardRefreshFailed && 'push-nff-banner-refresh-warning',
      isDocked && 'push-feedback-docked',
    ]}
    role="alert"
    data-testid="push-non-fast-forward-notice"
    data-refresh-failed={nffRefreshWarningText !== null ? 'true' : 'false'}
    data-refresh-status={effectiveRefreshStatus}
    data-feedback-layout={layout}
  >
    <div class="push-nff-copy">
      <span class="push-nff-text" title={nffTooltipText}>
        推送被远端拒绝（非快进）：远端分支存在本地未同步的提交，已中止推送且绝不自动强推。请先执行 Pull 整合远端提交后再推送。
      </span>
      {#if nffRefreshWarningText !== null}
        <span
          class="push-nff-refresh-warning"
          data-testid="push-nff-refresh-warning"
          data-refresh-status={effectiveRefreshStatus}
          title={nffRefreshWarningText}
        >
          刷新告警：{nffRefreshWarningText}
        </span>
      {/if}
    </div>
    {#if onRequestPull !== undefined}
      <button
        type="button"
        class="push-nff-action-btn"
        data-testid="push-pull-first-btn"
        disabled={pullDisabled}
        aria-disabled={pullDisabled ? 'true' : undefined}
        title={pullDisabled && pullDisabledReason
          ? pullDisabledReason
          : '先执行 Pull 整合远端提交'}
        aria-label={pullDisabled && pullDisabledReason
          ? `先执行 Pull 整合远端提交 — ${pullDisabledReason}`
          : '先执行 Pull 整合远端提交'}
        onclick={() => {
          if (pullDisabled) {
            return;
          }
          void onRequestPull?.();
        }}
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
      onclick={onDismissNonFastForward}
    >
      关闭
    </button>
  </div>
{/if}

{#if effectiveError !== null}
  <div
    class={['push-error-banner', isDocked && 'push-feedback-docked']}
    role="alert"
    data-testid="push-error-banner"
    data-error-code={effectiveError.code}
    data-feedback-layout={layout}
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
      onclick={onDismissError}
    >
      关闭
    </button>
  </div>
{/if}

<style>
  .push-progress-region {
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
    flex: 0 1 auto;
    min-width: 0;
    max-width: var(--toolbar-feedback-max-width);
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--status-warning-text);
    border-radius: var(--radius-sm);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    box-sizing: border-box;
  }

  .push-nff-copy {
    display: flex;
    flex-direction: column;
    gap: var(--space-hairline);
    flex: 1 1 auto;
    min-width: 0;
  }

  .push-nff-text,
  .push-error-text {
    flex: 1 1 auto;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .push-nff-refresh-warning {
    min-width: 0;
    color: var(--status-error-text);
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .push-error-banner {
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
  .push-feedback-docked {
    flex: 1 1 320px;
    max-width: 100%;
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

  .push-cancel-btn:focus-visible,
  .push-nff-action-btn:focus-visible,
  .push-dismiss-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .push-nff-action-btn {
    border-color: var(--accent-primary);
    color: var(--accent-primary);
    font-weight: 600;
  }

  .push-cancel-btn:hover:not(:disabled),
  .push-nff-action-btn:hover:not(:disabled),
  .push-dismiss-btn:hover {
    background: var(--bg-surface-hover);
  }

  .push-cancel-btn:disabled,
  .push-nff-action-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }
</style>
