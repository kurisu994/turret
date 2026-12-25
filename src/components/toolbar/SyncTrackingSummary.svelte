<script lang="ts">
  // 同步区当前分支与上游跟踪状态摘要条：展示分支名、上游三态（configured/none/unknown）及 ahead/behind/分叉徽标
  import type { SyncBranchTrackingInfo } from './Sync.types';

  interface SyncTrackingSummaryProps {
    tracking: SyncBranchTrackingInfo;
  }

  let { tracking }: SyncTrackingSummaryProps = $props();
</script>

<div
  class="sync-tracking-summary"
  data-testid="sync-tracking-summary"
  title={tracking.upstreamDisplayName
    ? `${tracking.headDisplayLabel} ⇄ ${tracking.upstreamDisplayName}`
    : tracking.headDisplayLabel}
>
  <span
    class={[
      'sync-branch-label',
      tracking.headKind === 'Detached' && 'sync-branch-detached',
    ]}
    data-testid="sync-current-branch"
  >
    {tracking.headDisplayLabel}
  </span>

  {#if tracking.hasRepo}
    <span class="sync-tracking-arrow" aria-hidden="true">⇄</span>
    {#if tracking.upstreamStatus === 'configured' && tracking.upstreamDisplayName}
      <span
        class="sync-upstream-label"
        data-testid="sync-upstream-name"
        title={tracking.upstreamFullName ?? tracking.upstreamDisplayName}
      >
        {tracking.upstreamDisplayName}
      </span>
    {:else if tracking.upstreamStatus === 'none'}
      <span
        class="sync-upstream-label sync-upstream-none"
        data-testid="sync-upstream-name"
      >
        未配置上游
      </span>
    {:else}
      <span
        class="sync-upstream-label sync-upstream-unknown"
        data-testid="sync-upstream-name"
      >
        上游待确认
      </span>
    {/if}

    {#if tracking.hasAheadBehind || tracking.ahead > 0 || tracking.behind > 0}
      <span
        class="sync-ahead-behind"
        data-testid="sync-ahead-behind"
        aria-label={`领先 ${tracking.ahead} 个提交，落后 ${tracking.behind} 个提交`}
      >
        <span
          class="sync-delta-badge sync-delta-ahead"
          data-testid="sync-ahead-count"
          title={`领先上游 ${tracking.ahead} 个提交`}
        >
          ↑{tracking.ahead}
        </span>
        <span
          class="sync-delta-badge sync-delta-behind"
          data-testid="sync-behind-count"
          title={`落后上游 ${tracking.behind} 个提交`}
        >
          ↓{tracking.behind}
        </span>
        {#if tracking.diverged}
          <span
            class="sync-delta-badge sync-delta-diverged"
            data-testid="sync-diverged-badge"
            title="本地与上游已分叉"
          >
            分叉
          </span>
        {/if}
      </span>
    {/if}
  {/if}
</div>

<style>
  .sync-tracking-summary {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    max-width: 320px;
    min-width: 0;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
  }

  .sync-branch-label,
  .sync-upstream-label {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .sync-branch-label {
    font-weight: 600;
    color: var(--text-primary);
  }

  .sync-branch-detached {
    color: var(--status-warning-text);
  }

  .sync-tracking-arrow {
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .sync-upstream-label {
    color: var(--text-secondary);
  }

  .sync-upstream-none,
  .sync-upstream-unknown {
    font-family: var(--font-sans);
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .sync-ahead-behind {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    flex-shrink: 0;
  }

  .sync-delta-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-delta-ahead {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .sync-delta-behind {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .sync-delta-diverged {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-family: var(--font-sans);
  }
</style>
