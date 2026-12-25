<script lang="ts">
  // Working Copy 提交诊断面板：Hook 实时运行条、快照刷新确认横幅、提交失败保稿错误卡与折叠输出详情
  import type { CommandError } from '$lib/ipc';
  import type { PendingLatestVersions } from '$stores/draft.svelte';
  import type { HookStageDiagnosticInfo } from './composerInputSync';

  interface ComposerDiagnosticsPanelProps {
    /** 当前是否正在执行提交与 Hooks */
    submitting: boolean;
    /** 面板是否处于忙碌态（禁用刷新与确认按钮） */
    effectiveBusy: boolean;
    /** 是否要求用户复核刷新后的仓库快照 */
    requiresRefreshReview: boolean;
    /** 最新快照是否已成功应用待用户确认 */
    snapshotAppliedForReview: boolean;
    /** 已知待复核的最新版本号 */
    pendingLatestVersions: PendingLatestVersions | null;
    /** 已脱敏的最近一次提交错误 */
    sanitizedLastError: CommandError | null;
    /** 识别到的 Git Hook 拒绝阶段结构化摘要 */
    hookStage?: HookStageDiagnosticInfo | null;
    /** 面向用户的中文错误指引 */
    errorGuidance: string | null;
    /** 是否存在可展开的 stderr 或 Hook 日志 */
    hasOutputDetails: boolean;
    /** 详细输出区域当前展开状态 */
    detailsExpanded: boolean;
    /** 已脱敏的 stderr 错误文本 */
    sanitizedLastErrorStderr: string | null;
    /** 已脱敏的 Hook 日志行列表 */
    sanitizedHookLogs: readonly string[];
    /** 点击手动刷新最新快照回调 */
    onManualRefreshSnapshot: () => void;
    /** 点击确认最新快照并解除重试门控回调 */
    onAcknowledgeSnapshotRefresh: () => void;
    /** 点击关闭提交错误卡片回调 */
    onDismissError: () => void;
    /** 点击展开/收起详细输出回调 */
    onToggleDetails: () => void;
  }

  let {
    submitting,
    effectiveBusy,
    requiresRefreshReview,
    snapshotAppliedForReview,
    pendingLatestVersions,
    sanitizedLastError,
    hookStage = null,
    errorGuidance,
    hasOutputDetails,
    detailsExpanded,
    sanitizedLastErrorStderr,
    sanitizedHookLogs,
    onManualRefreshSnapshot,
    onAcknowledgeSnapshotRefresh,
    onDismissError,
    onToggleDetails,
  }: ComposerDiagnosticsPanelProps = $props();
</script>

<section
  class="hook-panel"
  data-testid="composer-hook-panel"
  aria-label="Git Hook 与提交诊断面板"
>
  {#if submitting}
    <div class="hook-activity-bar" role="status" data-testid="composer-hook-activity">
      <span class="status-pill status-pill-warning">运行中</span>
      <span>正在执行 Git 提交与本地 Hooks，请勿关闭当前仓库窗口...</span>
    </div>
  {/if}

  {#if requiresRefreshReview}
    <div
      class="refresh-review-banner"
      role="status"
      data-testid="composer-refresh-review-banner"
      data-snapshot-applied={snapshotAppliedForReview ? 'true' : 'false'}
    >
      <div class="refresh-review-text">
        <strong>需要确认最新仓库快照</strong>
        <span>
          {#if snapshotAppliedForReview}
            已自动刷新到最新仓库快照
            {#if pendingLatestVersions}
              (state v{pendingLatestVersions.stateVersion ?? '?'} / index v{pendingLatestVersions.indexVersion ?? '?'})
            {/if}
            ，请确认暂存区变更后再重试提交；原提交草稿已完整保留。
          {:else}
            检测到仓库或暂存区已在 Hook 或外部操作中变更，在刷新并确认最新快照前已阻止使用旧版本重试。
          {/if}
        </span>
      </div>
      <div class="refresh-review-actions">
        <button
          type="button"
          class="composer-btn composer-btn-compact"
          data-testid="composer-refresh-snapshot-button"
          disabled={effectiveBusy}
          onclick={onManualRefreshSnapshot}
        >
          刷新最新快照
        </button>
        <button
          type="button"
          class="composer-btn composer-btn-compact composer-btn-primary"
          data-testid="composer-confirm-refresh-button"
          disabled={!snapshotAppliedForReview || effectiveBusy}
          aria-disabled={!snapshotAppliedForReview || effectiveBusy ? 'true' : undefined}
          onclick={onAcknowledgeSnapshotRefresh}
        >
          确认最新暂存并允许重试
        </button>
      </div>
    </div>
  {/if}

  {#if sanitizedLastError !== null}
    <div
      class="error-card"
      role="alert"
      aria-live="assertive"
      data-testid="composer-error-panel"
      data-error-code={sanitizedLastError.code}
    >
      <div class="error-card-header">
        <div class="error-title-group">
          <strong class="section-title">提交未完成</strong>
          <span class="status-pill status-pill-error" data-testid="composer-error-code">
            {sanitizedLastError.code}
          </span>
          {#if hookStage !== null}
            <span
              class="status-pill status-pill-hook-stage"
              data-testid="composer-hook-stage-badge"
              data-hook-stage={hookStage.stage}
            >
              {hookStage.label}
            </span>
          {/if}
          {#if hookStage?.modifiedIndex}
            <span
              class="status-pill status-pill-warning"
              data-testid="composer-hook-index-changed-badge"
            >
              Hook 已修改暂存区/状态
            </span>
          {/if}
        </div>
        <button
          type="button"
          class="composer-btn composer-btn-compact"
          data-testid="composer-error-dismiss"
          onclick={onDismissError}
        >
          关闭
        </button>
      </div>

      <p class="draft-preserved-banner" data-testid="composer-draft-preserved-notice">
        当前提交草稿（Subject 与 Body）已完整保留，未清空；修复问题后可直接重试提交。
      </p>

      {#if errorGuidance}
        <p class="error-guidance" data-testid="composer-error-guidance">{errorGuidance}</p>
      {/if}

      <p class="error-message" data-testid="composer-error-message">
        {sanitizedLastError.message}
      </p>
    </div>
  {/if}

  {#if hasOutputDetails}
    <div class="hook-details-section">
      <div class="hook-details-bar">
        <span class="details-label">Hook / 终端输出诊断</span>
        <button
          type="button"
          class="composer-btn composer-btn-compact"
          data-testid="composer-hook-details-toggle"
          aria-expanded={detailsExpanded}
          onclick={onToggleDetails}
        >
          {detailsExpanded ? '收起详细输出' : '展开详细输出'}
        </button>
      </div>

      {#if detailsExpanded}
        <div class="hook-details-body" data-testid="composer-hook-details">
          {#if sanitizedLastErrorStderr !== null}
            <div class="output-block">
              <span class="output-heading">stderr 输出</span>
              <pre class="output-pre" data-testid="composer-error-stderr">{sanitizedLastErrorStderr}</pre>
            </div>
          {/if}
          {#if sanitizedHookLogs.length > 0}
            <div class="output-block">
              <span class="output-heading">Hook 日志 ({sanitizedHookLogs.length} 行)</span>
              <pre class="output-pre" data-testid="composer-hook-logs">{sanitizedHookLogs.join('\n')}</pre>
            </div>
          {/if}
        </div>
      {/if}
    </div>
  {/if}
</section>

<style>
  .hook-panel {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .hook-activity-bar {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .refresh-review-banner {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid var(--status-warning-text);
    border-radius: var(--radius-md);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-size: var(--font-size-xs);
  }

  .refresh-review-text {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    flex: 1;
    min-width: 0;
  }

  .error-title-group,
  .refresh-review-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .section-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .status-pill {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .status-pill-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .status-pill-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .status-pill-hook-stage {
    background: var(--wc-hook-stage-bg);
    color: var(--wc-hook-stage-text);
  }

  .composer-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .composer-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .composer-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .composer-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .composer-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .composer-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }

  .composer-btn-compact {
    padding: var(--space-half) var(--space-2);
  }

  .error-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid var(--status-error-text);
    border-radius: var(--radius-md);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .error-card-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .draft-preserved-banner {
    margin: 0;
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .error-guidance,
  .error-message {
    margin: 0;
    font-size: var(--font-size-xs);
    word-break: break-word;
  }

  .error-message {
    font-family: var(--font-mono);
    user-select: text;
    -webkit-user-select: text;
  }

  .hook-details-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
  }

  .hook-details-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .details-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .hook-details-body {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .output-block {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .output-heading {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-muted);
  }

  .output-pre {
    margin: 0;
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    white-space: pre-wrap;
    word-break: break-word;
    user-select: text;
    -webkit-user-select: text;
  }
</style>
