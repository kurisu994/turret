<script lang="ts">
  // Working Copy AI 提交信息流式预览隔离卡片：独立展示预览，不自动覆写用户草稿，失效后禁用采纳
  import type { CommandError } from '$lib/ipc';
  import type { AiStreamPhase } from '$stores/draft.svelte';

  interface ComposerAiPreviewProps {
    /** 当前 AI 流式生成阶段 */
    streamPhase: AiStreamPhase;
    /** 当前预览是否因上下文变更而失效 */
    previewInvalidated: boolean;
    /** 顶部状态徽标展示文案 */
    streamStatusLabel: string;
    /** 是否因用户手动编辑而中止生成 */
    cancelledByManualEdit: boolean;
    /** 预览失效原因说明（为空时不渲染） */
    previewInvalidationNote: string | null;
    /** 已脱敏的 AI 流式错误 */
    sanitizedStreamError: CommandError | null;
    /** 是否存在可展示的预览文本内容 */
    hasPreviewContent: boolean;
    /** 已解析的预览标题 */
    previewSubject: string;
    /** 已解析的预览正文 */
    previewBody: string;
    /** 原始流式文本缓冲（标题尚未分段时兜底展示） */
    streamBuffer: string;
    /** 当前是否允许采纳预览到草稿 */
    canAdoptCurrentPreview: boolean;
    /** 点击停止流式生成回调 */
    onStop: () => void;
    /** 点击采纳预览回调 */
    onAdopt: () => void;
    /** 点击放弃并收起预览回调 */
    onDismiss: () => void;
  }

  let {
    streamPhase,
    previewInvalidated,
    streamStatusLabel,
    cancelledByManualEdit,
    previewInvalidationNote,
    sanitizedStreamError,
    hasPreviewContent,
    previewSubject,
    previewBody,
    streamBuffer,
    canAdoptCurrentPreview,
    onStop,
    onAdopt,
    onDismiss,
  }: ComposerAiPreviewProps = $props();
</script>

<section
  class="ai-preview-card"
  data-testid="composer-ai-preview"
  data-stream-phase={streamPhase}
  data-preview-invalidated={previewInvalidated ? 'true' : 'false'}
  aria-label="AI 提交信息流式预览"
  aria-live="polite"
>
  <header class="ai-preview-header">
    <div class="ai-preview-title-row">
      <strong class="section-title">AI 流式预览</strong>
      <span class="isolation-badge">与当前草稿分离</span>
      <span
        class={[
          'status-pill',
          streamPhase === 'streaming' && 'status-pill-info',
          streamPhase === 'completed' && !previewInvalidated && 'status-pill-success',
          streamPhase === 'completed' && previewInvalidated && 'status-pill-warning',
          streamPhase === 'failed' && 'status-pill-error',
          streamPhase === 'cancelled' && 'status-pill-warning',
        ]}
        data-testid="composer-ai-preview-status"
      >
        {streamStatusLabel}
      </span>
    </div>

    <div class="ai-preview-actions">
      {#if streamPhase === 'streaming'}
        <button
          type="button"
          class="composer-btn composer-btn-compact"
          data-testid="composer-ai-stop-button"
          onclick={onStop}
        >
          停止
        </button>
      {/if}
      <button
        type="button"
        class="composer-btn composer-btn-compact composer-btn-primary"
        data-testid="composer-ai-adopt-button"
        disabled={!canAdoptCurrentPreview}
        aria-disabled={!canAdoptCurrentPreview ? 'true' : undefined}
        onclick={onAdopt}
      >
        采纳
      </button>
      <button
        type="button"
        class="composer-btn composer-btn-compact"
        data-testid="composer-ai-dismiss-button"
        onclick={onDismiss}
      >
        放弃
      </button>
    </div>
  </header>

  {#if cancelledByManualEdit}
    <p class="preview-notice preview-notice-warning" data-testid="composer-ai-cancelled-manual-note">
      检测到手动编辑，已立即中止 AI 流式生成并丢弃后续旧帧；当前草稿内容不受影响。
    </p>
  {/if}

  {#if previewInvalidationNote}
    <p class="preview-notice preview-notice-warning" data-testid="composer-ai-preview-invalidated-note">
      {previewInvalidationNote}
    </p>
  {/if}

  {#if sanitizedStreamError}
    <div
      class="preview-notice preview-notice-error"
      role="alert"
      data-testid="composer-ai-preview-error"
      data-error-code={sanitizedStreamError.code}
    >
      <strong>[{sanitizedStreamError.code}]</strong>
      <span>{sanitizedStreamError.message}</span>
      <span>（原有草稿已完整保留）</span>
    </div>
  {/if}

  {#if hasPreviewContent}
    <div class="preview-content-box">
      <div class="preview-subject" data-testid="composer-ai-preview-subject">
        {previewSubject || streamBuffer}
      </div>
      {#if previewBody.length > 0}
        <pre class="preview-body" data-testid="composer-ai-preview-body">{previewBody}</pre>
      {/if}
    </div>
  {:else if streamPhase === 'streaming'}
    <p class="preview-placeholder">正在等待 AI 返回首段提交说明...</p>
  {/if}
</section>

<style>
  .ai-preview-card {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid var(--accent-primary);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
  }

  .ai-preview-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .ai-preview-title-row,
  .ai-preview-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .section-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .isolation-badge {
    padding: 0 var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-panel);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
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

  .status-pill-info {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .status-pill-success {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .status-pill-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .status-pill-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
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

  .preview-notice {
    margin: 0;
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
  }

  .preview-notice-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .preview-notice-error {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .preview-content-box {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    user-select: text;
    -webkit-user-select: text;
  }

  .preview-subject {
    font-weight: 600;
    color: var(--text-primary);
    word-break: break-word;
  }

  .preview-body {
    margin: 0;
    white-space: pre-wrap;
    word-break: break-word;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .preview-placeholder {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
