<script lang="ts">
  // Working Copy 结构化命令错误展示横幅卡片：呈现错误码、版本号、中文指引、详情与重试/关闭出口
  import type { BannerErrorModel, StatusBannerActionKind } from './statusBannerTypes';

  interface StatusBannerErrorCardProps {
    /** 结构化错误展示视图模型 */
    error: BannerErrorModel;
    /** 当前在途横幅动作种类（用于重试按钮忙碌态） */
    pendingAction: StatusBannerActionKind | null;
    /** 点击重试按钮回调 */
    onRetryClick: () => void;
    /** 点击关闭错误按钮回调 */
    onDismissClick: () => void;
  }

  let {
    error,
    pendingAction,
    onRetryClick,
    onDismissClick,
  }: StatusBannerErrorCardProps = $props();
</script>

<div
  class="banner-card banner-danger"
  role="alert"
  aria-live="assertive"
  data-testid="status-banner-error"
  data-error-code={error.code}
  data-error-kind={error.kind}
  data-error-retryable={error.retryable ? 'true' : 'false'}
>
  <div class="banner-header">
    <span class="banner-icon" aria-hidden="true">
      <svg
        width="14"
        height="14"
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        stroke-width="1.5"
        stroke-linecap="round"
        stroke-linejoin="round"
      >
        <circle cx="8" cy="8" r="6" />
        <path d="M5.7 5.7l4.6 4.6" />
        <path d="M10.3 5.7l-4.6 4.6" />
      </svg>
    </span>

    <div class="banner-copy">
      <div class="banner-title-row">
        <strong class="banner-title" data-testid="status-banner-error-title">
          {error.title}
        </strong>
        <span
          class="meta-pill meta-pill-danger"
          data-testid="status-banner-error-code"
          title={error.kind === 'local_changes_overwritten'
            ? `工作区改动保护（后端错误码：${error.code}）`
            : error.kind === 'protective_rejection'
              ? `写前安全保护拒绝（后端错误码：${error.code}）`
              : undefined}
        >
          {error.codeLabel}
        </span>
        {#if error.latestStateVersion !== null}
          <span class="meta-pill" data-testid="status-banner-error-version">
            state v{error.latestStateVersion}
          </span>
        {/if}
      </div>
      <p class="banner-description" data-testid="status-banner-error-guidance">
        {error.guidance}
      </p>
      <p class="error-detail" data-testid="status-banner-error-message">
        {error.message}
      </p>
    </div>

    <div class="banner-actions">
      {#if error.retryable}
        <button
          type="button"
          class="banner-btn banner-btn-primary"
          data-testid="status-banner-error-retry"
          disabled={!error.canRetry}
          aria-disabled={!error.canRetry ? 'true' : undefined}
          title={error.retryDisabledReason ?? '重试当前失败操作'}
          onclick={onRetryClick}
        >
          {#if pendingAction === 'retry'}
            重试中...
          {:else}
            重试
          {/if}
        </button>
      {/if}
      <button
        type="button"
        class="banner-btn banner-btn-compact"
        data-testid="status-banner-error-dismiss"
        onclick={onDismissClick}
      >
        关闭
      </button>
    </div>
  </div>
</div>

<style>
  .banner-card {
    flex-shrink: 0;
    display: flex;
    flex-direction: column;
    gap: var(--branch-recovery-gap);
    padding: var(--branch-recovery-pad-y) var(--branch-recovery-pad-x);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
  }

  .banner-danger {
    background: var(--branch-notice-error-bg);
    color: var(--branch-notice-error-text);
    border-color: var(--branch-notice-error-border);
  }

  .banner-header {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    gap: var(--space-2);
  }

  .banner-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    margin-top: var(--space-half);
    flex-shrink: 0;
  }

  .banner-copy {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .banner-title-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .banner-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .banner-description {
    margin: 0;
    font-size: var(--font-size-xs);
    opacity: 0.9;
  }

  .error-detail {
    margin: 0;
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    word-break: break-word;
    user-select: text;
    -webkit-user-select: text;
  }

  .meta-pill {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .meta-pill-danger {
    background: var(--bg-panel);
    color: var(--status-error-text);
  }

  .banner-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .banner-btn {
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .banner-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .banner-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .banner-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .banner-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .banner-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }

  .banner-btn-compact {
    padding: var(--space-half) var(--space-2);
  }
</style>
