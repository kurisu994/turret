<script lang="ts">
  // 分支操作结构化确认摘要卡片：统一呈现来源（Source）、目标（Target）、策略（Strategy）、风险（Risk）与 HEAD/浏览引用区分说明。
  import type { BranchOpStructuredSummary } from './branch-dialog-summary';

  interface BranchOpSummaryCardProps {
    summary: BranchOpStructuredSummary;
    /** 摘要卡片 DOM 标识前缀，用于区分 BranchOpDialog 与 BranchCreateDialog */
    testIdPrefix?: string;
    /** 供外层 dialog aria-describedby 绑定的容器 ID */
    containerId?: string;
  }

  let {
    summary,
    testIdPrefix = 'branch-op-summary',
    containerId = undefined,
  }: BranchOpSummaryCardProps = $props();
</script>

<section
  id={containerId}
  class="branch-summary-card"
  aria-label="操作影响与确认摘要"
  data-testid={testIdPrefix}
  data-summary-kind={summary.kind}
  data-risk-level={summary.riskLevel}
>
  <div class="branch-summary-headline-bar">
    <span class="branch-summary-direction-icon" aria-hidden="true">
      {#if summary.kind === 'delete'}
        <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
          <path d="M2.5 4.2h11" />
          <path d="M6 2.5h4" />
          <path d="M4.5 4.2v8.6a1 1 0 0 0 1 1h5a1 1 0 0 0 1-1V4.2" />
        </svg>
      {:else if summary.kind === 'rebase'}
        <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
          <circle cx="4" cy="12" r="1.6" />
          <circle cx="4" cy="4" r="1.6" />
          <circle cx="12" cy="4" r="1.6" />
          <path d="M4 10.4V5.6" />
          <path d="M12 5.6v2.2c0 1.4-1 2.4-2.5 2.4H5.6" />
        </svg>
      {:else if summary.kind === 'merge'}
        <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
          <circle cx="4" cy="3.8" r="1.6" />
          <circle cx="4" cy="12.2" r="1.6" />
          <circle cx="12" cy="8" r="1.6" />
          <path d="M4 5.4v5.2" />
          <path d="M10.4 8H7.2c-1.8 0-3.2 1-3.2 2.6" />
        </svg>
      {:else}
        <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
          <circle cx="4.5" cy="4" r="1.5" />
          <circle cx="4.5" cy="12" r="1.5" />
          <circle cx="11.5" cy="6" r="1.5" />
          <path d="M4.5 5.5v5" />
          <path d="M11.5 7.5c0 2-1.2 2.8-3.5 2.8H4.5" />
        </svg>
      {/if}
    </span>
    <p
      class="branch-summary-headline"
      data-testid={`${testIdPrefix}-headline`}
    >
      {summary.headline}
    </p>
    <span
      class={[
        'branch-summary-risk-badge',
        summary.riskLevel === 'high' && 'branch-summary-risk-badge-high',
        summary.riskLevel === 'medium' && 'branch-summary-risk-badge-medium',
        summary.riskLevel === 'low' && 'branch-summary-risk-badge-low',
      ]}
      data-testid={`${testIdPrefix}-risk-badge`}
    >
      {summary.riskBadge}
    </span>
  </div>

  {#if summary.headIdentityNote}
    <p
      class="branch-summary-head-note"
      data-testid={`${testIdPrefix}-head-note`}
    >
      {summary.headIdentityNote}
    </p>
  {/if}

  <dl class="branch-summary-grid">
    <div class="branch-summary-row" data-testid={`${testIdPrefix}-source`}>
      <dt class="branch-summary-term">{summary.sourceLabel}</dt>
      <dd class="branch-summary-value-cell">
        <code class="branch-summary-code">{summary.sourceValue}</code>
        {#if summary.sourceDetail}
          <span class="branch-summary-detail">{summary.sourceDetail}</span>
        {/if}
      </dd>
    </div>

    <div class="branch-summary-row" data-testid={`${testIdPrefix}-target`}>
      <dt class="branch-summary-term">{summary.targetLabel}</dt>
      <dd class="branch-summary-value-cell">
        <code class="branch-summary-code">{summary.targetValue}</code>
        {#if summary.targetDetail}
          <span class="branch-summary-detail">{summary.targetDetail}</span>
        {/if}
      </dd>
    </div>

    <div class="branch-summary-row" data-testid={`${testIdPrefix}-strategy`}>
      <dt class="branch-summary-term">{summary.strategyLabel}</dt>
      <dd class="branch-summary-value-cell">
        <span class="branch-summary-strategy-title">{summary.strategyValue}</span>
        {#if summary.strategyDetail}
          <span class="branch-summary-detail">{summary.strategyDetail}</span>
        {/if}
      </dd>
    </div>
  </dl>

  <div
    class={[
      'branch-summary-risk-box',
      summary.riskLevel === 'high' && 'branch-summary-risk-high',
      summary.riskLevel === 'medium' && 'branch-summary-risk-medium',
      summary.riskLevel === 'low' && 'branch-summary-risk-low',
    ]}
    data-testid={`${testIdPrefix}-risk`}
    data-risk-level={summary.riskLevel}
  >
    <strong class="branch-summary-risk-title">{summary.riskTitle}</strong>
    <p class="branch-summary-risk-text">{summary.riskSummary}</p>
  </div>
</section>

<style>
  .branch-summary-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--branch-summary-pad-y) var(--branch-summary-pad-x);
    border: var(--space-hairline) solid var(--branch-summary-border);
    border-radius: var(--radius-md);
    background: var(--branch-summary-bg);
    color: var(--text-primary);
    min-width: 0;
  }

  .branch-summary-headline-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
    padding: var(--space-1-5) var(--space-2);
    border: var(--space-hairline) solid var(--branch-direction-border);
    border-radius: var(--radius-sm);
    background: var(--branch-direction-bg);
    color: var(--branch-direction-text);
  }

  .branch-summary-direction-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }

  .branch-summary-headline {
    flex: 1;
    min-width: 0;
    margin: 0;
    font-size: var(--font-size-sm);
    font-weight: 600;
    line-height: var(--line-height-base);
    word-break: break-word;
  }

  .branch-summary-risk-badge {
    display: inline-flex;
    align-items: center;
    padding: var(--space-half) var(--space-1-5);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .branch-summary-risk-badge-low {
    background: var(--branch-risk-low-bg);
    border-color: var(--branch-risk-low-border);
    color: var(--branch-risk-low-text);
  }

  .branch-summary-risk-badge-medium {
    background: var(--branch-risk-medium-bg);
    border-color: var(--branch-risk-medium-border);
    color: var(--branch-risk-medium-text);
  }

  .branch-summary-risk-badge-high {
    background: var(--branch-risk-high-bg);
    border-color: var(--branch-risk-high-border);
    color: var(--branch-risk-high-text);
  }

  .branch-summary-head-note {
    margin: 0;
    padding: var(--space-1) var(--space-2);
    border-left: var(--sidebar-indicator-width) solid var(--accent-primary);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    word-break: break-word;
  }

  .branch-summary-grid {
    margin: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-1-5);
  }

  .branch-summary-row {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    min-width: 0;
  }

  .branch-summary-term {
    width: var(--branch-summary-label-width);
    flex-shrink: 0;
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-muted);
    padding-top: var(--space-half);
  }

  .branch-summary-value-cell {
    margin: 0;
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .branch-summary-code {
    align-self: flex-start;
    max-width: 100%;
    padding: var(--space-half) var(--space-1-5);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    word-break: break-all;
  }

  .branch-summary-strategy-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-primary);
    word-break: break-word;
  }

  .branch-summary-detail {
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
    word-break: break-word;
  }

  .branch-summary-risk-box {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    padding: var(--space-1-5) var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
  }

  .branch-summary-risk-low {
    background: var(--branch-risk-low-bg);
    border-color: var(--branch-risk-low-border);
    color: var(--branch-risk-low-text);
  }

  .branch-summary-risk-medium {
    background: var(--branch-risk-medium-bg);
    border-color: var(--branch-risk-medium-border);
    color: var(--branch-risk-medium-text);
  }

  .branch-summary-risk-high {
    background: var(--branch-risk-high-bg);
    border-color: var(--branch-risk-high-border);
    color: var(--branch-risk-high-text);
  }

  .branch-summary-risk-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .branch-summary-risk-text {
    margin: 0;
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    word-break: break-word;
  }
</style>
