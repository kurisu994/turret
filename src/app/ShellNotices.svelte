<script lang="ts">
  // 主壳恢复阻断横幅与语义分级操作通知条（支持 success / info / warning / error、具体原因与下一步指引）。
  import {
    resolveShellNoticeViewModel,
    type ShellNoticeInput,
    type ShellNoticePayload,
  } from './branch-operation-feedback';

  let {
    showRecovery,
    recoveryReason,
    notice,
    noticeMeta = null,
    onRecover,
    onDismissNotice,
  }: {
    showRecovery: boolean;
    recoveryReason: string | null;
    notice: ShellNoticeInput;
    /** 可选结构化通知元信息（与纯字符串 notice 配套透传时保留精确分级与下一步指引） */
    noticeMeta?: ShellNoticePayload | null;
    onRecover: () => void;
    onDismissNotice: () => void;
  } = $props();

  const resolvedNotice = $derived<ShellNoticePayload | null>(
    resolveShellNoticeViewModel(notice, noticeMeta),
  );

  const levelBadgeText = $derived.by<string>(() => {
    if (resolvedNotice === null) {
      return '';
    }
    if (resolvedNotice.category === 'cancelled') {
      return '已取消';
    }
    if (resolvedNotice.category === 'rejected') {
      return '已拒绝';
    }
    if (resolvedNotice.category === 'conflict') {
      return '冲突待处理';
    }
    if (resolvedNotice.category === 'already_up_to_date') {
      return '未变更';
    }
    switch (resolvedNotice.level) {
      case 'success':
        return '已完成';
      case 'warning':
        return '提醒';
      case 'error':
        return '失败';
      case 'info':
        return '提示';
    }
  });
</script>

{#if showRecovery}
  <div
    class="clone-slot-bar"
    role="alert"
    aria-live="assertive"
    data-testid="branch-recovery-banner"
  >
    <span class="notice-body-text">
      {recoveryReason ??
        '分支写入已成功，但后续状态刷新失败，请先刷新恢复后再继续操作。'}
    </span>
    <button
      type="button"
      class="notice-close-btn"
      data-testid="branch-recovery-refresh-btn"
      title="刷新仓库状态并解除恢复阻断"
      aria-label="刷新恢复仓库状态"
      onclick={onRecover}
    >
      刷新恢复
    </button>
  </div>
{/if}

{#if resolvedNotice !== null}
  <div
    class={[
      'shell-notice-bar',
      resolvedNotice.level === 'success' && 'shell-notice-success',
      resolvedNotice.level === 'warning' && 'shell-notice-warning',
      resolvedNotice.level === 'error' && 'shell-notice-error',
      resolvedNotice.level === 'info' && 'shell-notice-info',
    ]}
    role={resolvedNotice.level === 'error' ? 'alert' : 'status'}
    aria-live={resolvedNotice.level === 'error' ? 'assertive' : 'polite'}
    data-testid="shell-notice-bar"
    data-notice-level={resolvedNotice.level}
    data-notice-category={resolvedNotice.category ?? undefined}
    data-error-code={resolvedNotice.errorCode ?? undefined}
  >
    <div class="shell-notice-content">
      <span class="shell-notice-badge" data-testid="shell-notice-badge">
        {levelBadgeText}
      </span>
      <div class="shell-notice-copy">
        <div class="shell-notice-main" data-testid="shell-notice-message">
          {#if resolvedNotice.title && !resolvedNotice.message.startsWith(resolvedNotice.title)}
            <strong class="shell-notice-title">{resolvedNotice.title}：</strong>
          {/if}
          <span>{resolvedNotice.message}</span>
        </div>
        {#if resolvedNotice.nextStep}
          <p class="shell-notice-next" data-testid="shell-notice-next-step">
            下一步：{resolvedNotice.nextStep}
          </p>
        {/if}
      </div>
    </div>
    <button
      type="button"
      class="notice-close-btn"
      data-testid="shell-notice-dismiss-btn"
      title="关闭通知"
      aria-label="关闭通知"
      onclick={onDismissNotice}
    >
      关闭
    </button>
  </div>
{/if}

<style>
  .clone-slot-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-notice-pad-y) var(--branch-notice-pad-x);
    background: var(--branch-notice-warning-bg);
    color: var(--branch-notice-warning-text);
    border-bottom: var(--space-hairline) solid var(--branch-notice-warning-border);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .shell-notice-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-notice-pad-y) var(--branch-notice-pad-x);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    flex-shrink: 0;
  }

  .shell-notice-info {
    background: var(--branch-notice-info-bg);
    border-bottom-color: var(--branch-notice-info-border);
    color: var(--branch-notice-info-text);
  }

  .shell-notice-success {
    background: var(--branch-notice-success-bg);
    border-bottom-color: var(--branch-notice-success-border);
    color: var(--branch-notice-success-text);
  }

  .shell-notice-warning {
    background: var(--branch-notice-warning-bg);
    border-bottom-color: var(--branch-notice-warning-border);
    color: var(--branch-notice-warning-text);
  }

  .shell-notice-error {
    background: var(--branch-notice-error-bg);
    border-bottom-color: var(--branch-notice-error-border);
    color: var(--branch-notice-error-text);
  }

  .shell-notice-content {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: flex-start;
    gap: var(--space-1-5);
  }

  .shell-notice-badge {
    display: inline-flex;
    align-items: center;
    padding: var(--space-half) var(--space-1-5);
    border: var(--space-hairline) solid currentColor;
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .shell-notice-copy {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .shell-notice-main,
  .notice-body-text {
    font-size: var(--font-size-xs);
    word-break: break-word;
  }

  .shell-notice-title {
    font-weight: 600;
  }

  .shell-notice-next {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    word-break: break-word;
  }

  .notice-close-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    flex-shrink: 0;
  }

  .notice-close-btn:hover {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .notice-close-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }
</style>
