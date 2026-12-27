<script lang="ts">
  // 同步区当前分支与上游跟踪状态摘要条：
  // - full 模式（默认）：展示本地分支名、上游三态（configured/none/unknown）及 ahead/behind/分叉徽标；
  // - compact 模式（主工具栏）：移除重复的本地分支名与冗长上游文本，仅在有 ahead/behind/分叉时展示紧凑计数徽标。
  import type {
    SyncBranchTrackingInfo,
    SyncTrackingSummaryMode,
  } from './Sync.types';
  import { formatCompactSyncDeltaCount } from './Sync.helpers';

  interface SyncTrackingSummaryProps {
    tracking: SyncBranchTrackingInfo;
    mode?: SyncTrackingSummaryMode;
  }

  let { tracking, mode = 'full' }: SyncTrackingSummaryProps = $props();

  const isCompact = $derived<boolean>(mode === 'compact');
  const hasDeltaBadges = $derived<boolean>(
    tracking.hasRepo &&
      (tracking.hasAheadBehind || tracking.ahead > 0 || tracking.behind > 0),
  );
  const shouldRender = $derived<boolean>(!isCompact || hasDeltaBadges);

  const aheadDisplayText = $derived<string>(
    isCompact ? formatCompactSyncDeltaCount(tracking.ahead) : String(tracking.ahead),
  );
  const behindDisplayText = $derived<string>(
    isCompact ? formatCompactSyncDeltaCount(tracking.behind) : String(tracking.behind),
  );

  const summaryTitle = $derived.by<string>(() => {
    const base = tracking.upstreamDisplayName
      ? `${tracking.headDisplayLabel} ⇄ ${tracking.upstreamDisplayName}`
      : tracking.headDisplayLabel;
    if (!hasDeltaBadges) {
      return base;
    }
    const deltaDesc = tracking.diverged
      ? `领先 ${tracking.ahead}，落后 ${tracking.behind}，已分叉`
      : `领先 ${tracking.ahead}，落后 ${tracking.behind}`;
    return `${base}（${deltaDesc}）`;
  });
</script>

{#if shouldRender}
  <div
    class={['sync-tracking-summary', isCompact && 'sync-tracking-summary-compact']}
    data-testid="sync-tracking-summary"
    data-summary-mode={mode}
    title={summaryTitle}
  >
    {#if !isCompact}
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
      {/if}
    {/if}

    {#if hasDeltaBadges}
      <span
        class="sync-ahead-behind"
        data-testid="sync-ahead-behind"
        aria-label={`领先 ${tracking.ahead} 个提交，落后 ${tracking.behind} 个提交`}
      >
        <span
          class="sync-delta-badge sync-delta-ahead"
          data-testid="sync-ahead-count"
          data-ahead-count={tracking.ahead}
          title={`领先上游 ${tracking.ahead} 个提交`}
        >
          ↑{aheadDisplayText}
        </span>
        <span
          class="sync-delta-badge sync-delta-behind"
          data-testid="sync-behind-count"
          data-behind-count={tracking.behind}
          title={`落后上游 ${tracking.behind} 个提交`}
        >
          ↓{behindDisplayText}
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
  </div>
{/if}

<style>
  .sync-tracking-summary {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    max-width: var(--toolbar-tracking-max-width);
    min-width: 0;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    flex-shrink: 1;
  }

  .sync-tracking-summary-compact {
    flex: 0 0 auto;
    width: max-content;
    min-width: max-content;
    max-width: var(--toolbar-tracking-compact-max-width);
    padding: var(--space-half) var(--space-1);
    box-sizing: border-box;
    overflow: hidden;
    flex-shrink: 0;
  }

  .sync-tracking-summary-compact .sync-delta-badge {
    padding: 0 var(--space-half);
  }

  .sync-branch-label,
  .sync-upstream-label {
    min-width: 0;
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
