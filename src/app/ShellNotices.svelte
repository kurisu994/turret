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
    canVerifyRemoteWithFetch = false,
    recoveryVerificationRemoteName = null,
    recoveryVerificationBusy = false,
    recoveryRefreshBusy = false,
    showRevertInProgress = false,
    revertConflictCount = 0,
    revertBusy = false,
    revertBlockedByRecovery = false,
    modalOpen = false,
    isWorkingCopyView = true,
    notice,
    noticeMeta = null,
    onRecover,
    onVerifyRemoteFetch = undefined,
    onContinueRevert = undefined,
    onRequestAbortRevert = undefined,
    onOpenWorkingCopy = undefined,
    onDismissNotice,
  }: {
    showRecovery: boolean;
    recoveryReason: string | null;
    /** 当前恢复锁是否允许执行远端 Fetch 核验（用于安全强推不确定态核对远端实际状态） */
    canVerifyRemoteWithFetch?: boolean;
    /** 建议核验的目标远端名 */
    recoveryVerificationRemoteName?: string | null;
    /** 远端核验或写操作任务是否在途 */
    recoveryVerificationBusy?: boolean;
    /** 工具栏或恢复横幅显式刷新任务是否在途（同步呈现恢复按钮忙碌态，W3B-R1-P1-05） */
    recoveryRefreshBusy?: boolean;
    /** 仓库是否正处于进行中的 Revert（operationKind === 'Reverting'） */
    showRevertInProgress?: boolean;
    /** 当前进行中 Revert 剩余未解决冲突文件数 */
    revertConflictCount?: number;
    /** 是否正在执行仓库写操作 */
    revertBusy?: boolean;
    /** 是否处于恢复阻断锁状态 */
    revertBlockedByRecovery?: boolean;
    /** 当前是否存在打开的模态对话框（打开期间背景横幅按钮一律禁用并施加 inert） */
    modalOpen?: boolean;
    /** 当前是否已处于 Working Copy 视图 */
    isWorkingCopyView?: boolean;
    notice: ShellNoticeInput;
    /** 可选结构化通知元信息（与纯字符串 notice 配套透传时保留精确分级与下一步指引） */
    noticeMeta?: ShellNoticePayload | null;
    onRecover: () => void;
    onVerifyRemoteFetch?: () => void;
    onContinueRevert?: () => void;
    onRequestAbortRevert?: () => void;
    onOpenWorkingCopy?: () => void;
    onDismissNotice: () => void;
  } = $props();

  const canContinueRevert = $derived<boolean>(
    showRevertInProgress &&
      revertConflictCount === 0 &&
      !revertBusy &&
      !revertBlockedByRecovery &&
      !showRecovery &&
      !modalOpen &&
      onContinueRevert !== undefined,
  );
  const canAbortRevert = $derived<boolean>(
    showRevertInProgress &&
      !revertBusy &&
      !revertBlockedByRecovery &&
      !showRecovery &&
      !modalOpen &&
      onRequestAbortRevert !== undefined,
  );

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
    inert={modalOpen ? true : undefined}
    aria-hidden={modalOpen ? 'true' : undefined}
  >
    <span class="notice-body-text">
      {recoveryReason ??
        '分支写入已成功，但后续状态刷新失败，请先刷新恢复后再继续操作。'}
    </span>
    <div class="recovery-banner-actions">
      {#if canVerifyRemoteWithFetch && onVerifyRemoteFetch !== undefined}
        <button
          type="button"
          class="notice-close-btn"
          data-testid="recovery-fetch-verify-btn"
          disabled={modalOpen || recoveryVerificationBusy || recoveryRefreshBusy}
          title={recoveryVerificationRemoteName
            ? `执行 Fetch 核对远端 ${recoveryVerificationRemoteName} 最新提交并恢复引用状态`
            : '执行 Fetch 核对远端最新提交并恢复引用状态'}
          onclick={onVerifyRemoteFetch}
        >
          {recoveryVerificationBusy
            ? '正在 Fetch 核对…'
            : recoveryVerificationRemoteName
              ? `Fetch 核对远端 (${recoveryVerificationRemoteName})`
              : 'Fetch 核对远端'}
        </button>
      {/if}
      <button
        type="button"
        class="notice-close-btn"
        data-testid="branch-recovery-refresh-btn"
        disabled={modalOpen || recoveryVerificationBusy || recoveryRefreshBusy}
        aria-busy={recoveryRefreshBusy ? 'true' : undefined}
        title={recoveryRefreshBusy
          ? '正在刷新仓库状态与引用树，请稍候'
          : '刷新仓库状态与引用树并解除恢复阻断'}
        aria-label="刷新恢复仓库状态"
        onclick={onRecover}
      >
        {recoveryRefreshBusy ? '正在刷新恢复…' : '刷新恢复'}
      </button>
    </div>
  </div>
{/if}

{#if showRevertInProgress}
  <div
    class="revert-progress-bar"
    role="region"
    aria-label="进行中的 Revert 操作横幅"
    data-testid="revert-in-progress-banner"
    data-conflict-count={revertConflictCount}
    inert={modalOpen ? true : undefined}
    aria-hidden={modalOpen ? 'true' : undefined}
  >
    <div class="revert-progress-copy">
      <span class="revert-progress-badge">Revert 进行中</span>
      <span class="revert-progress-text" data-testid="revert-in-progress-text">
        {#if revertConflictCount > 0}
          当前仓库处于进行中的 Revert 状态，仍有 {revertConflictCount} 个冲突文件待解决。请解决冲突并暂存后点击「继续 Revert (Continue)」，或点击「中止 Revert (Abort)」放弃回退。
        {:else}
          当前仓库处于进行中的 Revert 状态，冲突均已清空。可点击「继续 Revert (Continue)」完成本次回退，或点击「中止 Revert (Abort)」取消。
        {/if}
      </span>
    </div>
    <div class="revert-progress-actions">
      {#if !isWorkingCopyView && onOpenWorkingCopy !== undefined}
        <button
          type="button"
          class="notice-close-btn"
          data-testid="revert-banner-open-wc-btn"
          disabled={modalOpen}
          onclick={onOpenWorkingCopy}
        >
          前往 Working Copy
        </button>
      {/if}
      <button
        type="button"
        class="notice-close-btn revert-continue-btn"
        data-testid="revert-banner-continue-btn"
        disabled={!canContinueRevert}
        title={revertConflictCount > 0
          ? `仍有 ${revertConflictCount} 个冲突文件未解决，请先解决并暂存后再继续`
          : '继续完成当前 Revert 操作'}
        onclick={() => onContinueRevert?.()}
      >
        {revertBusy ? '执行中…' : '继续 Revert (Continue)'}
      </button>
      <button
        type="button"
        class="notice-close-btn revert-abort-btn"
        data-testid="revert-banner-abort-btn"
        disabled={!canAbortRevert}
        title="中止进行中的 Revert 并恢复仓库状态（需确认）"
        onclick={() => onRequestAbortRevert?.()}
      >
        中止 Revert (Abort)
      </button>
    </div>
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
    inert={modalOpen ? true : undefined}
    aria-hidden={modalOpen ? 'true' : undefined}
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

  .recovery-banner-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
    flex-shrink: 0;
  }

  .revert-progress-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-notice-pad-y) var(--branch-notice-pad-x);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-bottom: var(--space-hairline) solid var(--branch-notice-warning-border);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .revert-progress-copy {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: var(--space-1-5);
  }

  .revert-progress-badge {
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

  .revert-progress-text {
    line-height: var(--line-height-base);
    word-break: break-word;
  }

  .revert-progress-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
    flex-shrink: 0;
  }

  .revert-continue-btn {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .revert-continue-btn:hover:not(:disabled) {
    background: var(--accent-hover);
    border-color: var(--accent-hover);
  }

  .revert-abort-btn {
    background: var(--btn-danger-bg);
    border-color: var(--btn-danger-border);
    color: var(--btn-danger-text);
    font-weight: 600;
  }

  .revert-abort-btn:hover:not(:disabled) {
    background: var(--btn-danger-hover-bg);
    border-color: var(--btn-danger-hover-border);
  }

  .notice-close-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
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
