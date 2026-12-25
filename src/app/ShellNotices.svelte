<script lang="ts">
  // 主壳恢复阻断横幅与轻量操作通知条。
  let {
    showRecovery,
    recoveryReason,
    notice,
    onRecover,
    onDismissNotice,
  }: {
    showRecovery: boolean;
    recoveryReason: string | null;
    notice: string | null;
    onRecover: () => void;
    onDismissNotice: () => void;
  } = $props();
</script>

{#if showRecovery}
  <div
    class="clone-slot-bar"
    role="alert"
    data-testid="branch-recovery-banner"
  >
    <span>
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

{#if notice}
  <div class="shell-notice-bar" role="status">
    <span>{notice}</span>
    <button
      type="button"
      class="notice-close-btn"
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
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .shell-notice-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-1) var(--space-3);
    background: var(--bg-selected);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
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
