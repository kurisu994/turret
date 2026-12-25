<script lang="ts">
  // 工具栏右侧非阻塞活动输出面板开关与运行/失败状态徽章
  import type { ToolbarActivitySummary } from './Toolbar.types';

  interface ToolbarActivityToggleProps {
    activityOpen: boolean;
    activityControlsId: string;
    effectiveActivity: ToolbarActivitySummary;
    onToggle: () => void;
  }

  let {
    activityOpen,
    activityControlsId,
    effectiveActivity,
    onToggle,
  }: ToolbarActivityToggleProps = $props();
</script>

<div class="toolbar-activity-area">
  <button
    type="button"
    class={[
      'activity-toggle-btn',
      activityOpen && 'activity-toggle-btn-open',
      effectiveActivity.hasRunning && 'activity-toggle-btn-running',
      !effectiveActivity.hasRunning &&
        effectiveActivity.hasFailure &&
        'activity-toggle-btn-failed',
    ]}
    data-testid="toolbar-activity-toggle"
    aria-expanded={activityOpen}
    aria-pressed={activityOpen}
    aria-controls={activityControlsId}
    title={activityOpen ? '收起活动输出面板' : '展开活动输出面板'}
    onclick={onToggle}
  >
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
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .activity-toggle-btn:hover {
    background: var(--bg-surface-hover);
  }

  .activity-toggle-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .activity-toggle-btn-open {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .activity-toggle-btn-running {
    border-color: var(--status-warning-text);
  }

  .activity-toggle-btn-failed {
    border-color: var(--status-error-text);
  }

  .activity-toggle-label {
    font-weight: 600;
  }

  .activity-count-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .activity-count-running {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .activity-count-failed {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .activity-idle-label {
    color: var(--text-muted);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }
</style>
