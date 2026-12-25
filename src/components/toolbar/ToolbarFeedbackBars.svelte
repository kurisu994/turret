<script lang="ts">
  // 工具栏下方辅助交互条：无文件对话框环境下的本地仓库路径输入条与脱敏错误横幅
  import type { CommandError } from '$lib/ipc';

  interface ToolbarFeedbackBarsProps {
    repoPathPromptOpen: boolean;
    repoPathDraft: string;
    lastError: CommandError | null;
    onDraftInput: (nextValue: string) => void;
    onPromptSubmit: (event: SubmitEvent) => void;
    onPromptCancel: () => void;
    onClearError: () => void;
  }

  let {
    repoPathPromptOpen,
    repoPathDraft,
    lastError,
    onDraftInput,
    onPromptSubmit,
    onPromptCancel,
    onClearError,
  }: ToolbarFeedbackBarsProps = $props();
</script>

{#if repoPathPromptOpen}
  <form
    class="toolbar-path-prompt"
    data-testid="toolbar-open-repo-prompt"
    onsubmit={onPromptSubmit}
  >
    <input
      type="text"
      class="toolbar-path-input"
      data-testid="toolbar-open-repo-input"
      aria-label="本地仓库目录路径"
      placeholder="输入本地 Git 仓库路径，例如 /path/to/repo"
      value={repoPathDraft}
      oninput={(e) => onDraftInput(e.currentTarget.value)}
    />
    <button
      type="submit"
      class="toolbar-btn toolbar-btn-primary"
      data-testid="toolbar-open-repo-confirm"
      title="打开输入的本地仓库路径"
      aria-label="确认打开本地仓库"
      disabled={repoPathDraft.trim().length === 0}
    >
      打开
    </button>
    <button
      type="button"
      class="toolbar-btn"
      data-testid="toolbar-open-repo-cancel"
      title="取消输入仓库路径"
      aria-label="取消打开本地仓库"
      onclick={onPromptCancel}
    >
      取消
    </button>
  </form>
{/if}

{#if lastError}
  <div
    class="toolbar-error-strip"
    role="alert"
    data-testid="toolbar-error-banner"
    data-error-code={lastError.code}
  >
    <span>[{lastError.code}] {lastError.message}</span>
    <button
      type="button"
      class="toolbar-btn"
      data-testid="toolbar-error-dismiss"
      title="关闭工具栏错误提示"
      aria-label="关闭工具栏错误提示"
      onclick={onClearError}
    >
      关闭
    </button>
  </div>
{/if}

<style>
  .toolbar-path-prompt {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .toolbar-path-input {
    flex: 1;
    min-width: 0;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    user-select: text;
    -webkit-user-select: text;
  }

  .toolbar-path-input:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .toolbar-error-strip {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
  }

  .toolbar-btn {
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
  }

  .toolbar-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .toolbar-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .toolbar-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .toolbar-btn-primary {
    border-color: var(--accent-primary);
  }
</style>
