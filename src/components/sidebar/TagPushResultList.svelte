<script lang="ts">
  // 标签推送逐项反馈与部分成功/远端对账结果列表（供 TagDialog.svelte 复用）
  import type { TagPushRefResult } from '$lib/ipc';
  import type {
    TagPushOutcomeSummary,
    TagPushReconciledTarget,
  } from '../../app/tag-operations';
  import { formatTagPushRefStatus } from './tags-model';

  let {
    refResults = [],
    summary = null,
    reconciledTargets = [],
  }: {
    refResults?: readonly TagPushRefResult[];
    summary?: TagPushOutcomeSummary | null;
    reconciledTargets?: readonly TagPushReconciledTarget[];
  } = $props();

  function formatReconciledStatus(status: string): string {
    switch (status) {
      case 'observed_present_matching_expected_oid':
        return '远端已存在且与预期一致';
      case 'observed_present_different_oid':
        return '远端存在但指向不同 OID';
      case 'observed_absent_on_remote':
        return '远端不存在（未写入）';
      case 'not_started':
        return '未启动推送';
      case 'porcelain_received_remote_unprobed':
        return '已收本地回执（远端未核实）';
      default:
        return '状态未知（待核实）';
    }
  }
</script>

{#if summary !== null && refResults.length > 0}
  <div class="tag-push-results" data-testid="tag-push-results">
    <div class="tag-push-summary-bar" data-testid="tag-push-summary-bar">
      <span>共 {summary.total} 项：</span>
      {#if summary.createdCount + summary.updatedCount > 0}
        <span class="tag-push-pill tag-push-pill-success">
          成功 {summary.createdCount + summary.updatedCount}
        </span>
      {/if}
      {#if summary.upToDateCount > 0}
        <span class="tag-push-pill tag-push-pill-neutral">
          跳过 {summary.upToDateCount}
        </span>
      {/if}
      {#if summary.rejectedCount > 0}
        <span class="tag-push-pill tag-push-pill-error">
          拒绝 {summary.rejectedCount}
        </span>
      {/if}
      {#if summary.failedCount > 0}
        <span class="tag-push-pill tag-push-pill-error">
          失败 {summary.failedCount}
        </span>
      {/if}
      {#if summary.unknownCount > 0}
        <span class="tag-push-pill tag-push-pill-warning">
          未知 {summary.unknownCount}
        </span>
      {/if}
    </div>

    <ul class="tag-push-items" data-testid="tag-push-items-list">
      {#each refResults as item (`${item.remoteRef}:${item.status}`)}
        <li
          class="tag-push-item"
          data-testid={`tag-push-result-${item.tagName}`}
          data-status={item.status}
        >
          <div class="tag-push-item-top">
            <code class="tag-push-item-name">{item.tagName}</code>
            <span
              class={`tag-push-pill tag-push-pill-${formatTagPushRefStatus(item.status).tone}`}
            >
              {formatTagPushRefStatus(item.status).label}
            </span>
          </div>
          {#if item.reason}
            <span class="tag-push-item-reason">{item.reason}</span>
          {/if}
        </li>
      {/each}
    </ul>
  </div>
{/if}

{#if reconciledTargets.length > 0}
  <div class="tag-push-reconcile" data-testid="tag-push-reconcile-list">
    <div class="tag-push-reconcile-title">远端对账明细（禁止自动重试）</div>
    <ul class="tag-push-items">
      {#each reconciledTargets as target (target.remoteRef)}
        <li
          class="tag-push-item"
          data-testid={`tag-push-reconcile-${target.tagName}`}
          data-outcome-status={target.outcomeStatus}
        >
          <div class="tag-push-item-top">
            <code class="tag-push-item-name">{target.tagName}</code>
            <span class="tag-push-pill tag-push-pill-warning">
              {formatReconciledStatus(target.outcomeStatus)}
            </span>
          </div>
          {#if target.observedRemoteOid}
            <span class="tag-push-item-reason">
              远端当前 OID：<code>{target.observedRemoteOid.slice(0, 12)}</code>
            </span>
          {/if}
        </li>
      {/each}
    </ul>
  </div>
{/if}

<style>
  .tag-push-results,
  .tag-push-reconcile {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    font-size: var(--font-size-xs);
  }

  .tag-push-summary-bar,
  .tag-push-reconcile-title {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .tag-push-items {
    list-style: none;
    margin: 0;
    padding: 0;
    max-height: 168px;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .tag-push-item {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    padding: var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .tag-push-item-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
  }

  .tag-push-item-name {
    font-family: var(--font-mono);
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .tag-push-item-reason {
    color: var(--text-muted);
    word-break: break-word;
  }

  .tag-push-pill {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .tag-push-pill-success {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .tag-push-pill-neutral {
    background: var(--bg-segment);
    color: var(--text-secondary);
  }

  .tag-push-pill-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .tag-push-pill-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }
</style>
