<script lang="ts">
  // 底部状态栏与明暗主题切换器：面向用户的精简状态、同步/任务进度与取消/关闭错误/活动快捷入口，隐藏内部调试字段。
  import { repoStore } from '$stores/repo.svelte';
  import { redactActivityText } from '../components/toolbar/Activity.redact';
  import type { ThemeMode } from './shell-constants';
  import type { ShellDerivedState } from './shell-derived.svelte';
  import { deriveStatusBarSummary } from './shell-projections';
  import { deriveScopedSyncActivity } from './sync-outcome';
  import type { ShellViewState } from './shell-view-state.svelte';

  let {
    ui,
    shellDerived,
    onSelectThemeMode,
    onOpenActivity = undefined,
    onCancelSync = undefined,
    onDismissError = undefined,
  }: {
    ui: ShellViewState;
    shellDerived: ShellDerivedState;
    onSelectThemeMode: (mode: ThemeMode) => void;
    onOpenActivity?: () => void;
    onCancelSync?: (operationId?: string | null) => void | boolean | Promise<void | boolean>;
    onDismissError?: () => void;
  } = $props();

  const THEME_OPTIONS: ReadonlyArray<{
    mode: ThemeMode;
    label: string;
    title: string;
  }> = [
    { mode: 'auto', label: '跟随系统', title: '主题：跟随系统外观自动切换（auto）' },
    { mode: 'light', label: '浅色', title: '主题：切换为浅色外观（light）' },
    { mode: 'dark', label: '深色', title: '主题：切换为深色外观（dark）' },
  ];

  // 双重按活跃仓库与选择代次过滤同步活动态，防止旧代次进度、取消按钮或迟到错误进入底栏
  const syncActivity = $derived(
    deriveScopedSyncActivity(
      shellDerived.activeSyncActivityForCurrentRepo,
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );
  const activitySummary = $derived(shellDerived.toolbarActivitySummary);

  const syncProgressLabel = $derived.by<string | null>(() => {
    if (!syncActivity.active) {
      return null;
    }
    const opName =
      syncActivity.kind === 'fetch'
        ? 'Fetch'
        : syncActivity.kind === 'pull'
          ? 'Pull'
          : syncActivity.kind === 'push'
            ? 'Push'
            : '同步';
    if (syncActivity.authWaiting) {
      return `${opName} 等待系统认证…`;
    }
    if (syncActivity.percent !== null) {
      return `正在执行 ${opName}（${syncActivity.percent}%）`;
    }
    const safeMessage = syncActivity.message
      ? redactActivityText(syncActivity.message)
      : null;
    return safeMessage
      ? `正在执行 ${opName}：${safeMessage}`
      : `正在执行 ${opName}…`;
  });

  // 仅当前在途同步自身刚产生的错误（例如取消失败/流式失败帧）才允许在运行态覆盖进度提示
  const inFlightSyncError = $derived(
    syncActivity.active ? syncActivity.lastError : null,
  );
  const effectiveError = $derived(repoStore.lastError ?? syncActivity.lastError);

  const statusSummary = $derived(
    deriveStatusBarSummary({
      snapshot: repoStore.snapshot,
      repoLabel: shellDerived.activeRepoLabel,
      lastError: effectiveError,
      inFlightSyncError,
      bootstrapHealthText: shellDerived.bootstrapHealthText,
      syncRunning: syncActivity.active,
      syncOperationLabel: syncProgressLabel,
      activityRunningCount: activitySummary.runningCount,
      activityFailedCount: activitySummary.failedCount,
    }),
  );

  // 渲染层二次脱敏兜底，确保底栏文本与 title 悬停提示绝不泄漏凭据或令牌
  const safeStatusText = $derived(redactActivityText(statusSummary.text));
  const safeStatusTooltip = $derived(redactActivityText(statusSummary.tooltip));
</script>

<div class="statusbar-left" data-testid="statusbar-summary">
  <span
    class={['statusbar-badge', `statusbar-badge-${statusSummary.tone}`]}
    data-testid="statusbar-tone-badge"
    data-tone={statusSummary.tone}
  >
    {statusSummary.prefix}
  </span>
  <span
    class="statusbar-text"
    data-testid="statusbar-status-text"
    title={safeStatusTooltip}
    role={statusSummary.tone === 'error' ? 'alert' : 'status'}
  >
    {safeStatusText}
  </span>

  {#if statusSummary.dismissibleError && onDismissError !== undefined}
    <button
      type="button"
      class="statusbar-action-btn"
      data-testid="statusbar-dismiss-error-btn"
      title="关闭当前错误提示"
      aria-label="关闭当前错误提示"
      onclick={onDismissError}
    >
      关闭错误
    </button>
  {/if}

  {#if syncActivity.active && onCancelSync !== undefined}
    <button
      type="button"
      class="statusbar-action-btn statusbar-action-danger"
      data-testid="statusbar-cancel-sync-btn"
      title="取消当前进行中的同步操作"
      aria-label="取消当前进行中的同步操作"
      disabled={syncActivity.cancelling}
      onclick={() => void onCancelSync?.(syncActivity.operationId)}
    >
      {syncActivity.cancelling ? '取消中…' : '取消'}
    </button>
  {/if}

  {#if (activitySummary.hasRunning || activitySummary.hasFailure || activitySummary.hasConflict) && onOpenActivity !== undefined}
    <button
      type="button"
      class="statusbar-action-btn"
      data-testid="statusbar-open-activity-btn"
      title="打开活动面板查看任务进度与错误详情"
      aria-label="打开活动面板查看任务进度与错误详情"
      onclick={onOpenActivity}
    >
      查看活动
    </button>
  {/if}
</div>

<div class="theme-switcher" role="group" aria-label="界面主题切换">
  {#each THEME_OPTIONS as item (item.mode)}
    <button
      type="button"
      class={['theme-btn', ui.themeMode === item.mode && 'theme-btn-active']}
      data-testid={`statusbar-theme-${item.mode}`}
      data-theme-mode={item.mode}
      aria-pressed={ui.themeMode === item.mode}
      aria-label={item.title}
      title={item.title}
      onclick={() => onSelectThemeMode(item.mode)}
    >
      {item.label}
    </button>
  {/each}
</div>

<style>
  .statusbar-left {
    display: flex;
    align-items: center;
    gap: var(--space-1-5);
    min-width: 0;
    flex: 1;
    overflow: hidden;
    white-space: nowrap;
  }

  .statusbar-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-1-5);
    border-radius: var(--radius-sm);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 600;
    flex-shrink: 0;
  }

  .statusbar-badge-idle {
    background: var(--bg-segment);
    color: var(--text-secondary);
  }

  .statusbar-badge-ready {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .statusbar-badge-running,
  .statusbar-badge-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .statusbar-badge-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .statusbar-text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    color: var(--text-secondary);
  }

  .statusbar-action-btn {
    padding: 0 var(--space-1-5);
    height: var(--statusbar-control-height);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    flex-shrink: 0;
  }

  .statusbar-action-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .statusbar-action-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .statusbar-action-btn:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  .statusbar-action-danger {
    color: var(--status-error-text);
    border-color: var(--status-error-text);
  }

  .theme-switcher {
    display: flex;
    align-items: center;
    gap: var(--space-half);
    padding: var(--space-half);
    border-radius: var(--radius-sm);
    background: var(--bg-segment);
    flex-shrink: 0;
  }

  .theme-btn {
    padding: 0 var(--space-1-5);
    height: var(--statusbar-control-height);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .theme-btn:hover:not(.theme-btn-active) {
    color: var(--text-primary);
    background: var(--bg-surface-hover);
  }

  .theme-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .theme-btn-active {
    background: var(--bg-elevated);
    color: var(--text-primary);
    border-color: var(--border-subtle);
    font-weight: 600;
    box-shadow: var(--shadow-segment);
  }
</style>
