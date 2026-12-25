<script lang="ts">
  // 提交历史错误提示条：保留原 role=alert DOM、错误码与重试按钮 scoped 样式
  import type { CommandError } from '$lib/ipc';

  let {
    activeError,
    hasController,
    onRetry,
  }: {
    activeError: CommandError;
    hasController: boolean;
    onRetry: () => void;
  } = $props();
</script>

<div
  class="commit-list-error"
  data-testid="commit-list-error"
  data-error-code={activeError.code}
  role="alert"
>
  <span class="error-message">[{activeError.code}] {activeError.message}</span>
  {#if hasController}
    <button
      type="button"
      class="toolbar-btn"
      data-testid="commit-list-retry-btn"
      onclick={onRetry}
    >
      重新加载
    </button>
  {/if}
</div>

<style>
  .commit-list-error {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .error-message {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .toolbar-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
  }

  .toolbar-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .toolbar-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .toolbar-btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
</style>
