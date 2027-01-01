<script lang="ts">
  // 工具栏右侧非阻塞活动输出面板开关与运行/失败状态徽章
  import type { ToolbarActivitySummary } from './Toolbar.types';

  interface ToolbarActivityToggleProps {
    activityOpen: boolean;
    activityControlsId: string;
    effectiveActivity: ToolbarActivitySummary;
    /** 同栏弹窗（如新建分支对话框）打开期间隔离背景交互 */
    inert?: boolean;
    onToggle: () => void;
  }

  let {
    activityOpen,
    activityControlsId,
    effectiveActivity,
    inert = false,
    onToggle,
  }: ToolbarActivityToggleProps = $props();

  const conflictCount = $derived<number>(effectiveActivity.conflictCount ?? 0);
  const hasConflict = $derived<boolean>(
    effectiveActivity.hasConflict === true || conflictCount > 0,
  );
  const pendingContinueCount = $derived<number>(
    effectiveActivity.pendingContinueCount ?? 0,
  );
  const hasPendingContinue = $derived<boolean>(
    effectiveActivity.hasPendingContinue === true || pendingContinueCount > 0,
  );

  const toggleAccessibleLabel = $derived.by<string>(() => {
    const actionText = activityOpen ? '收起活动输出面板' : '展开活动输出面板';
    if (effectiveActivity.hasRunning) {
      return `${actionText}（运行中 ${effectiveActivity.runningCount} 项）`;
    }
    if (effectiveActivity.hasFailure) {
      return `${actionText}（失败 ${effectiveActivity.failedCount} 项）`;
    }
    if (hasConflict) {
      return `${actionText}（冲突待解决 ${conflictCount} 项）`;
    }
    if (hasPendingContinue) {
      return `${actionText}（等待继续 ${pendingContinueCount} 项）`;
    }
    return `${actionText}（当前空闲）`;
  });
</script>

<div
  class="toolbar-activity-area"
  inert={inert ? true : undefined}
  aria-hidden={inert ? 'true' : undefined}
>
  <button
    type="button"
    class={[
      'activity-toggle-btn',
      activityOpen && 'activity-toggle-btn-open',
      effectiveActivity.hasRunning && 'activity-toggle-btn-running',
      !effectiveActivity.hasRunning &&
        effectiveActivity.hasFailure &&
        'activity-toggle-btn-failed',
      !effectiveActivity.hasRunning &&
        !effectiveActivity.hasFailure &&
        hasConflict &&
        'activity-toggle-btn-conflict',
      !effectiveActivity.hasRunning &&
        !effectiveActivity.hasFailure &&
        !hasConflict &&
        hasPendingContinue &&
        'activity-toggle-btn-pending-continue',
    ]}
    data-testid="toolbar-activity-toggle"
    aria-expanded={activityOpen}
    aria-pressed={activityOpen}
    aria-controls={activityControlsId}
    aria-label={toggleAccessibleLabel}
    title={toggleAccessibleLabel}
    onclick={onToggle}
  >
    <svg
      class="activity-icon"
      viewBox="0 0 16 16"
      fill="none"
      stroke="currentColor"
      stroke-width="1.5"
      stroke-linecap="round"
      stroke-linejoin="round"
      aria-hidden="true"
    >
      <path d="M1.75 8h2.5l1.75-4.25 2.5 8.5 1.75-4.25h4" />
    </svg>
    <span class="activity-toggle-label">Activity</span>
    {#if effectiveActivity.hasRunning}
      <span
        class="activity-count-badge activity-count-running"
        data-testid="toolbar-activity-running-badge"
        aria-live="polite"
      >
        运行中 {effectiveActivity.runningCount}
      </span>
    {:else if effectiveActivity.hasFailure}
      <span
        class="activity-count-badge activity-count-failed"
        data-testid="toolbar-activity-failed-badge"
        aria-live="polite"
      >
        失败 {effectiveActivity.failedCount}
      </span>
    {:else if hasConflict}
      <span
        class="activity-count-badge activity-count-conflict"
        data-testid="toolbar-activity-conflict-badge"
        aria-live="polite"
      >
        冲突 {conflictCount}
      </span>
    {:else if hasPendingContinue}
      <span
        class="activity-count-badge activity-count-pending-continue"
        data-testid="toolbar-activity-pending-continue-badge"
        aria-live="polite"
      >
        待继续 {pendingContinueCount}
      </span>
    {:else}
      <span class="activity-idle-label" data-testid="toolbar-activity-idle">
        Idle
      </span>
    {/if}
  </button>
</div>

<style>
  .toolbar-activity-area {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .activity-toggle-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    height: var(--control-height);
    padding: 0 var(--toolbar-btn-pad-x);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .activity-toggle-btn:hover {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .activity-toggle-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .activity-toggle-btn-open {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .activity-toggle-btn-running,
  .activity-toggle-btn-conflict {
    border-color: var(--status-warning-text);
  }

  .activity-toggle-btn-failed {
    border-color: var(--status-error-text);
  }

  .activity-toggle-btn-pending-continue {
    border-color: var(--accent-primary);
  }

  .activity-icon {
    width: var(--toolbar-icon-size);
    height: var(--toolbar-icon-size);
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .activity-toggle-label {
    font-weight: 500;
  }

  .activity-count-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-1-5);
    border-radius: var(--radius-sm);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .activity-count-running,
  .activity-count-conflict {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .activity-count-failed {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .activity-count-pending-continue {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .activity-idle-label {
    display: var(--toolbar-decorative-display);
    color: var(--text-muted);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
  }

  /* 1280px 常规宽窗下隐藏空闲态装饰文字，确保单行主工具栏不折行 */
  @media (max-width: 1320px) {
    .activity-idle-label {
      display: none;
    }
  }
</style>
