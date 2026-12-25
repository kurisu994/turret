<script lang="ts">
  // Working Copy 提交表单字段与提交选项区：Subject/Body 50/72 软提示输入、Amend 与 --no-verify 选项及主提交按钮
  import type { Snippet } from 'svelte';
  import {
    BODY_LINE_SOFT_LIMIT,
    NO_VERIFY_SCOPE_NOTE,
    SUBJECT_SOFT_LIMIT,
  } from '$stores/draft.svelte';

  interface ComposerFormFieldsProps {
    /** 当前展示的提交标题（跨仓失配时已防护为空串） */
    displaySubject: string;
    /** 当前展示的提交正文（跨仓失配时已防护为空串） */
    displayBody: string;
    /** 提交标题 Unicode 码点计数 */
    displaySubjectLength: number;
    /** 提交标题是否超过 50 字符软提示线 */
    displaySubjectOverLimit: boolean;
    /** 提交正文最长行 Unicode 码点计数 */
    displayBodyMaxLineLength: number;
    /** 提交正文是否存在超过 72 字符软提示线的行 */
    displayBodyOverLimit: boolean;
    /** 输入框与 --no-verify 是否禁用 */
    inputsDisabled: boolean;
    /** Amend 勾选态 */
    displayAmend: boolean;
    /** Amend 基准加载中标记 */
    displayAmendLoading: boolean;
    /** Amend 复选框禁用态 */
    amendCheckboxDisabled: boolean;
    /** Amend 不可用原因说明 */
    amendDisabledReason: string | null;
    /** --no-verify 勾选态 */
    displayNoVerify: boolean;
    /** 当前是否处于提交中 */
    submitting: boolean;
    /** 提交按钮是否允许点击 */
    canSubmit: boolean;
    /** 提交按钮禁用原因提示 */
    submitDisabledReason: string | null;
    /** 提交按钮当前展示文案 */
    commitButtonLabel: string;
    /** 标题输入变更回调 */
    onSubjectInput: (value: string) => void;
    /** 正文输入变更回调 */
    onBodyInput: (value: string) => void;
    /** 编辑器快捷键（Cmd/Ctrl+Enter）回调 */
    onEditorKeyDown: (event: KeyboardEvent) => void;
    /** Amend 复选框切换回调 */
    onAmendToggle: (checked: boolean, inputEl?: HTMLInputElement | null) => void;
    /** --no-verify 复选框切换回调 */
    onNoVerifyChange: (checked: boolean) => void;
    /** 位于草稿区与提交底栏之间的 Amend 状态/风险横幅插槽 */
    amendNotices?: Snippet;
  }

  let {
    displaySubject,
    displayBody,
    displaySubjectLength,
    displaySubjectOverLimit,
    displayBodyMaxLineLength,
    displayBodyOverLimit,
    inputsDisabled,
    displayAmend,
    displayAmendLoading,
    amendCheckboxDisabled,
    amendDisabledReason,
    displayNoVerify,
    submitting,
    canSubmit,
    submitDisabledReason,
    commitButtonLabel,
    onSubjectInput,
    onBodyInput,
    onEditorKeyDown,
    onAmendToggle,
    onNoVerifyChange,
    amendNotices,
  }: ComposerFormFieldsProps = $props();
</script>

<!-- 用户草稿区（按仓库严格隔离，并与 AI 流式预览分离） -->
<div class="draft-section" data-testid="composer-draft-section">
  <div class="field-group">
    <div class="field-header">
      <label class="field-label" for="composer-subject-field">提交标题 (Subject)</label>
      <span
        id="composer-subject-hint"
        class={['counter-badge', displaySubjectOverLimit && 'counter-badge-warning']}
        data-testid="composer-subject-counter"
        data-over-limit={displaySubjectOverLimit ? 'true' : 'false'}
      >
        {displaySubjectLength} / {SUBJECT_SOFT_LIMIT}
        {#if displaySubjectOverLimit}
          <span class="counter-warning-text">· 超出建议 50 字符（仅提示，不截断）</span>
        {/if}
      </span>
    </div>

    <input
      id="composer-subject-field"
      type="text"
      class={['composer-input', displaySubjectOverLimit && 'composer-field-warning']}
      data-testid="composer-subject-input"
      placeholder="简要概括本次提交变更（建议 50 字符以内，超长不会截断）"
      aria-label="提交标题 (Subject)"
      aria-describedby="composer-subject-hint"
      value={displaySubject}
      disabled={inputsDisabled}
      oninput={(event) => onSubjectInput(event.currentTarget.value)}
      onkeydown={onEditorKeyDown}
    />
  </div>

  <div class="field-group">
    <div class="field-header">
      <label class="field-label" for="composer-body-field">详细说明 (Body)</label>
      <span
        id="composer-body-hint"
        class={['counter-badge', displayBodyOverLimit && 'counter-badge-warning']}
        data-testid="composer-body-counter"
        data-over-limit={displayBodyOverLimit ? 'true' : 'false'}
      >
        最长行 {displayBodyMaxLineLength} / {BODY_LINE_SOFT_LIMIT}
        {#if displayBodyOverLimit}
          <span class="counter-warning-text">· 超出建议 72 字符行宽（仅提示，不截断）</span>
        {/if}
      </span>
    </div>

    <textarea
      id="composer-body-field"
      class={['composer-textarea', displayBodyOverLimit && 'composer-field-warning']}
      data-testid="composer-body-input"
      rows={4}
      placeholder="补充变更背景、取舍与验证细节（建议每行 72 字符以内，超长不会截断）"
      aria-label="提交正文 (Body)"
      aria-describedby="composer-body-hint"
      value={displayBody}
      disabled={inputsDisabled}
      oninput={(event) => onBodyInput(event.currentTarget.value)}
      onkeydown={onEditorKeyDown}
    ></textarea>
  </div>
</div>

{#if amendNotices}
  {@render amendNotices()}
{/if}

<!-- 提交选项与提交主按钮 -->
<div class="composer-footer">
  <div class="composer-options">
    <div class="amend-block">
      <div class="amend-toggle-row">
        <label class="checkbox-label" title={amendDisabledReason ?? '修正最近一次提交（可逆恢复原稿）'}>
          <input
            type="checkbox"
            class="checkbox-input"
            data-testid="composer-amend-checkbox"
            checked={displayAmend}
            disabled={amendCheckboxDisabled}
            aria-disabled={amendCheckboxDisabled ? 'true' : undefined}
            aria-busy={displayAmendLoading ? 'true' : undefined}
            onchange={(event) =>
              onAmendToggle(event.currentTarget.checked, event.currentTarget)}
          />
          <span class="checkbox-title">修正上次提交 (Amend)</span>
        </label>
        {#if displayAmendLoading}
          <span
            class="status-pill status-pill-info"
            role="status"
            data-testid="composer-amend-loading"
          >
            正在加载上次提交...
          </span>
        {/if}
      </div>
      {#if amendDisabledReason !== null && !displayAmend}
        <p class="amend-disabled-note" data-testid="composer-amend-disabled-reason">
          {amendDisabledReason}
        </p>
      {/if}
    </div>

    <div class="no-verify-block">
      <label class="checkbox-label">
        <input
          type="checkbox"
          class="checkbox-input"
          data-testid="composer-no-verify-checkbox"
          checked={displayNoVerify}
          disabled={inputsDisabled}
          onchange={(event) => onNoVerifyChange(event.currentTarget.checked)}
        />
        <span class="checkbox-title">跳过钩子 (--no-verify / Skip Hooks)</span>
      </label>
      <p
        class={['no-verify-note', displayNoVerify && 'no-verify-note-active']}
        data-testid="composer-no-verify-note"
      >
        {NO_VERIFY_SCOPE_NOTE}
      </p>
    </div>
  </div>

  <div class="submit-actions">
    <button
      type="submit"
      class="composer-btn composer-btn-primary"
      data-testid="composer-commit-button"
      disabled={!canSubmit}
      aria-disabled={!canSubmit ? 'true' : undefined}
      aria-busy={submitting ? 'true' : undefined}
      title={submitDisabledReason ??
        (displayAmend
          ? '执行 Amend 提交 (Cmd/Ctrl + Enter)'
          : '执行 Git 提交 (Cmd/Ctrl + Enter)')}
    >
      {commitButtonLabel}
    </button>
  </div>
</div>

<style>
  .draft-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .field-group {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .field-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
  }

  .field-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .counter-badge {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    color: var(--text-muted);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .counter-badge-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-weight: 600;
  }

  .counter-warning-text {
    font-family: var(--font-sans);
    font-weight: 500;
  }

  .composer-input,
  .composer-textarea {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: text;
    -webkit-user-select: text;
  }

  .composer-textarea {
    resize: vertical;
    font-family: var(--font-mono);
  }

  .composer-input:focus,
  .composer-textarea:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .composer-input:disabled,
  .composer-textarea:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  .composer-field-warning {
    border-color: var(--status-warning-text);
  }

  .composer-footer {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .composer-options {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .amend-block,
  .no-verify-block {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .amend-toggle-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }

  .amend-disabled-note {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .checkbox-label {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    cursor: pointer;
    font-size: var(--font-size-xs);
    font-weight: 500;
    color: var(--text-primary);
  }

  .checkbox-input {
    margin: 0;
    cursor: pointer;
  }

  .checkbox-input:disabled {
    cursor: not-allowed;
  }

  .checkbox-title {
    white-space: nowrap;
  }

  .no-verify-note {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .no-verify-note-active {
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .submit-actions {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-shrink: 0;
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
</style>
