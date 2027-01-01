<script lang="ts">
  // 工具栏下方辅助交互条：无文件对话框环境下的本地仓库路径输入条、脱敏错误横幅，以及外置的同步/推送状态反馈区（避免挤压 1280px 单行主工具栏）
  import type { CommandError } from '$lib/ipc';
  import PushStatusFeedback from './PushStatusFeedback.svelte';
  import type { PushDerivedViewState } from './Push.viewState';
  import SyncStatusFeedback from './SyncStatusFeedback.svelte';
  import type { SyncDerivedViewState } from './Sync.viewState';

  interface ToolbarFeedbackBarsProps {
    repoPathPromptOpen: boolean;
    repoPathDraft: string;
    lastError: CommandError | null;
    /** 11C 外置同步状态反馈视图模型（Fetch/Pull 进度、AuthWaiting、错误） */
    syncFeedback?: SyncDerivedViewState | null;
    /** 11C 外置推送状态反馈视图模型（Push 进度、AuthWaiting、非快进拒推、错误） */
    pushFeedback?: PushDerivedViewState | null;
    /** 恢复锁/确认模态/写阻断期间同步禁用非快进拒推条内的「先 Pull 整合」按钮（R3-P1-05） */
    pullAfterNffDisabled?: boolean;
    /** 禁用「先 Pull 整合」按钮时的中文原因提示 */
    pullAfterNffDisabledReason?: string | null;
    /** 工具栏内嵌套模态对话框（如 New Branch）打开期间对反馈区施加交互隔离（W3B-R2-P1-01） */
    inert?: boolean;
    onDraftInput: (nextValue: string) => void;
    onPromptSubmit: (event: SubmitEvent) => void;
    onPromptCancel: () => void;
    onClearError: () => void;
    onCancelSync?: () => void;
    onDismissSyncError?: () => void;
    onCancelPush?: () => void;
    onRequestPullAfterNff?: () => void | Promise<void>;
    onDismissPushNff?: () => void;
    onDismissPushError?: () => void;
  }

  let {
    repoPathPromptOpen,
    repoPathDraft,
    lastError,
    syncFeedback = null,
    pushFeedback = null,
    pullAfterNffDisabled = false,
    pullAfterNffDisabledReason = null,
    inert = false,
    onDraftInput,
    onPromptSubmit,
    onPromptCancel,
    onClearError,
    onCancelSync = () => {},
    onDismissSyncError = () => {},
    onCancelPush = () => {},
    onRequestPullAfterNff = undefined,
    onDismissPushNff = () => {},
    onDismissPushError = () => {},
  }: ToolbarFeedbackBarsProps = $props();

  const hasSyncStatusFeedback = $derived<boolean>(
    syncFeedback !== null &&
      (syncFeedback.isRunning || syncFeedback.effectiveError !== null),
  );

  const hasPushStatusFeedback = $derived<boolean>(
    pushFeedback !== null &&
      (pushFeedback.isRunning ||
        pushFeedback.showNonFastForward ||
        pushFeedback.effectiveError !== null),
  );

  const hasCombinedSyncPushFeedback = $derived<boolean>(
    hasSyncStatusFeedback || hasPushStatusFeedback,
  );
</script>

{#if repoPathPromptOpen}
  <form
    class="toolbar-path-prompt"
    data-testid="toolbar-open-repo-prompt"
    inert={inert ? true : undefined}
    aria-hidden={inert ? 'true' : undefined}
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

{#if hasCombinedSyncPushFeedback}
  <div
    class="toolbar-sync-feedback-bar"
    role="region"
    aria-label="同步与推送状态反馈"
    data-testid="toolbar-sync-feedback-bar"
    inert={inert ? true : undefined}
    aria-hidden={inert ? 'true' : undefined}
  >
    {#if syncFeedback !== null && hasSyncStatusFeedback}
      <SyncStatusFeedback
        layout="docked"
        isRunning={syncFeedback.isRunning}
        activePhase={syncFeedback.activePhase}
        activeKind={syncFeedback.activeKind}
        activePercent={syncFeedback.activePercent}
        isAuthWaiting={syncFeedback.isAuthWaiting}
        authWaitingHint={syncFeedback.authWaitingHint}
        activeProgressMessage={syncFeedback.activeProgressMessage}
        canCancel={true}
        isCancelling={syncFeedback.isCancelling}
        effectiveError={syncFeedback.effectiveError}
        onCancel={onCancelSync}
        onDismissError={onDismissSyncError}
      />
    {/if}

    {#if pushFeedback !== null && hasPushStatusFeedback}
      <PushStatusFeedback
        layout="docked"
        isRunning={pushFeedback.isRunning}
        activePhase={pushFeedback.activePhase}
        activePercent={pushFeedback.activePercent}
        isAuthWaiting={pushFeedback.isAuthWaiting}
        authWaitingHint={pushFeedback.authWaitingHint}
        activeProgressMessage={pushFeedback.activeProgressMessage}
        canCancel={true}
        isCancelling={pushFeedback.isCancelling}
        showNonFastForward={pushFeedback.showNonFastForward}
        effectiveNonFastForwardDetail={pushFeedback.effectiveNonFastForwardDetail}
        nonFastForwardRefreshFailed={pushFeedback.effectiveNonFastForwardRefreshFailed}
        nonFastForwardRefreshError={pushFeedback.effectiveNonFastForwardRefreshError}
        nonFastForwardRefreshStatus={pushFeedback.effectiveNonFastForwardRefreshStatus}
        effectiveError={pushFeedback.effectiveError}
        pullDisabled={pullAfterNffDisabled}
        pullDisabledReason={pullAfterNffDisabledReason}
        onCancel={onCancelPush}
        onRequestPull={onRequestPullAfterNff}
        onDismissNonFastForward={onDismissPushNff}
        onDismissError={onDismissPushError}
      />
    {/if}
  </div>
{/if}

{#if lastError}
  <div
    class="toolbar-error-strip"
    role="alert"
    data-testid="toolbar-error-banner"
    data-error-code={lastError.code}
    inert={inert ? true : undefined}
    aria-hidden={inert ? 'true' : undefined}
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

  .toolbar-sync-feedback-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1) var(--space-2);
    max-width: 100%;
    padding: var(--space-1) var(--toolbar-pad-x);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    box-sizing: border-box;
    flex-shrink: 0;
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
