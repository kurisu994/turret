<script lang="ts">
  // Working Copy 提交表单字段与提交选项区：Subject/Body 50/72 软提示、原生撤销栈保护、可折叠正文、Amend 与 --no-verify 选项及提交说明
  import { untrack, type Snippet } from 'svelte';
  import {
    BODY_LINE_SOFT_LIMIT,
    NO_VERIFY_SCOPE_NOTE,
    SUBJECT_SOFT_LIMIT,
  } from '$stores/draft.svelte';
  import {
    summarizeCollapsedBody,
    syncTextInputDomValue,
    type ComposerBodyCollapsedSummary,
  } from './composerInputSync';

  const EMPTY_SSR_ATTRS: Record<string, never> = {};

  interface ComposerFormFieldsProps {
    /** 当前仓库标识（切仓时复位正文收起覆写） */
    repoKey?: string | null;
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
    /** 详细说明框默认展开态（默认展开，支持用户随时一键收起/展开） */
    defaultBodyExpanded?: boolean;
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
    /** 本次可提交范围的清晰摘要（如将提交文件数或仅改说明 Amend） */
    commitScopeSummary?: string | null;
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
    repoKey = null,
    displaySubject,
    displayBody,
    displaySubjectLength,
    displaySubjectOverLimit,
    displayBodyMaxLineLength,
    displayBodyOverLimit,
    defaultBodyExpanded = true,
    inputsDisabled,
    displayAmend,
    displayAmendLoading,
    amendCheckboxDisabled,
    amendDisabledReason,
    displayNoVerify,
    submitting,
    canSubmit,
    submitDisabledReason,
    commitScopeSummary = null,
    commitButtonLabel,
    onSubjectInput,
    onBodyInput,
    onEditorKeyDown,
    onAmendToggle,
    onNoVerifyChange,
    amendNotices,
  }: ComposerFormFieldsProps = $props();

  // 区分 SSR 与客户端运行时：客户端经由 syncTextInputDomValue 保护原生撤销栈，绝不在用户输入期间覆写 DOM value
  const isSsr = typeof document === 'undefined';

  let subjectInputEl = $state<HTMLInputElement | null>(null);
  let bodyTextareaEl = $state<HTMLTextAreaElement | null>(null);
  let userBodyExpanded = $state<boolean | null>(null);
  let lastTrackedRepoKey: string | null | undefined = undefined;
  let lastSyncedExternalBody: string | undefined = undefined;

  const isBodyExpanded = $derived<boolean>(
    userBodyExpanded !== null ? userBodyExpanded : defaultBodyExpanded,
  );
  const bodyControlTargetId = $derived<string>(
    isBodyExpanded ? 'composer-body-field' : 'composer-body-collapsed',
  );
  const collapsedBodySummary = $derived<ComposerBodyCollapsedSummary>(
    summarizeCollapsedBody(displayBody),
  );

  // 切仓时重置手动收起覆写，避免把上一仓的折叠状态串到新仓
  $effect(() => {
    const nextRepoKey = repoKey;
    untrack(() => {
      if (lastTrackedRepoKey !== undefined && lastTrackedRepoKey !== nextRepoKey) {
        userBodyExpanded = null;
      }
      lastTrackedRepoKey = nextRepoKey;
    });
  });

  // 当正文处于收起态（含 defaultBodyExpanded=false）且外部（如 Amend 回填或 AI 采纳）写入新的非空正文时，自动展开便于立即核对
  $effect(() => {
    const nextBody = displayBody;
    untrack(() => {
      if (
        !isBodyExpanded &&
        lastSyncedExternalBody !== undefined &&
        nextBody.trim().length > 0 &&
        nextBody !== lastSyncedExternalBody
      ) {
        userBodyExpanded = true;
      }
      lastSyncedExternalBody = nextBody;
    });
  });

  // 原生撤销栈保护同步：仅当 DOM 实际值与 Store 状态不一致时才程序化写入（切仓/清空/Amend/AI 采纳）
  $effect(() => {
    const el = subjectInputEl;
    const nextSubject = displaySubject;
    syncTextInputDomValue(el, nextSubject);
  });

  $effect(() => {
    const el = bodyTextareaEl;
    const nextBody = displayBody;
    syncTextInputDomValue(el, nextBody);
  });

  function toggleBodyExpanded(): void {
    userBodyExpanded = !isBodyExpanded;
  }
</script>

<!-- 上部可滚动草稿编辑区（保证标题与详细说明在紧凑高度下内部滚动，绝不挤压底部提交操作行） -->
<div class="composer-scroll-body" data-testid="composer-scroll-body">
  <!-- 用户草稿区（按仓库严格隔离，并与 AI 流式预览分离） -->
  <div class="draft-section" data-testid="composer-draft-section">
    <div class="field-group field-group-subject">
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
        {@attach (node) => { subjectInputEl = node; return () => { subjectInputEl = null; }; }}
        id="composer-subject-field"
        type="text"
        class={['composer-input', displaySubjectOverLimit && 'composer-field-warning']}
        data-testid="composer-subject-input"
        placeholder="简要概括本次提交变更（建议 50 字符以内，超长不会截断）"
        aria-label="提交标题 (Subject)"
        aria-describedby="composer-subject-hint"
        {...(isSsr ? { value: displaySubject } : EMPTY_SSR_ATTRS)}
        disabled={inputsDisabled}
        oninput={(event) => onSubjectInput(event.currentTarget.value)}
        onkeydown={onEditorKeyDown}
      />
    </div>

    <div
      class={['field-group', isBodyExpanded && 'field-group-body-expanded']}
      data-body-expanded={isBodyExpanded ? 'true' : 'false'}
    >
      <div class="field-header">
        <div class="field-label-row">
          <label class="field-label" for={bodyControlTargetId}>详细说明 (Body)</label>
          <button
            type="button"
            class="body-toggle-btn"
            data-testid="composer-body-toggle-btn"
            aria-expanded={isBodyExpanded}
            aria-controls={bodyControlTargetId}
            onclick={toggleBodyExpanded}
          >
            {isBodyExpanded ? '收起说明' : '展开说明'}
          </button>
        </div>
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

      {#if isBodyExpanded}
        <textarea
          {@attach (node) => { bodyTextareaEl = node; return () => { bodyTextareaEl = null; }; }}
          id="composer-body-field"
          class={['composer-textarea', displayBodyOverLimit && 'composer-field-warning']}
          data-testid="composer-body-input"
          rows={2}
          placeholder="补充变更背景、取舍与验证细节（建议每行 72 字符以内，超长不会截断）"
          aria-label="提交正文 (Body)"
          aria-describedby="composer-body-hint"
          disabled={inputsDisabled}
          oninput={(event) => onBodyInput(event.currentTarget.value)}
          onkeydown={onEditorKeyDown}
        >{isSsr ? displayBody : ''}</textarea>
      {:else}
        <button
          id="composer-body-collapsed"
          type="button"
          class={[
            'body-collapsed-summary',
            collapsedBodySummary.hasContent && 'body-collapsed-summary-filled',
          ]}
          data-testid="composer-body-collapsed-summary"
          aria-describedby="composer-body-hint"
          onclick={toggleBodyExpanded}
        >
          <span>{collapsedBodySummary.summaryText}</span>
          <span class="body-collapsed-action">点击展开</span>
        </button>
      {/if}
    </div>
  </div>

  {#if amendNotices}
    {@render amendNotices()}
  {/if}
</div>

<!-- 固定底部提交操作栏：Amend、跳过钩子与 Commit 提交主按钮始终贴底可见 -->
<div class="composer-action-dock" data-testid="composer-action-dock">
  <div class="composer-footer">
    <div class="composer-options">
      <div class="composer-options-row">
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
          <label class="checkbox-label" title={NO_VERIFY_SCOPE_NOTE}>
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
        </div>
      </div>

      {#if displayNoVerify}
        <p
          class="no-verify-note no-verify-note-active"
          data-testid="composer-no-verify-note"
        >
          {NO_VERIFY_SCOPE_NOTE}
        </p>
      {/if}
    </div>

    <div class="submit-actions">
      <button
        type="submit"
        class="composer-btn composer-btn-primary"
        data-testid="composer-commit-button"
        disabled={!canSubmit}
        aria-disabled={!canSubmit ? 'true' : undefined}
        aria-busy={submitting ? 'true' : undefined}
        aria-describedby={
          !canSubmit && submitDisabledReason !== null
            ? 'composer-submit-disabled-hint'
            : undefined
        }
        title={submitDisabledReason ??
          (displayAmend
            ? '执行 Amend 提交 (Cmd/Ctrl + Enter)'
            : '执行 Git 提交 (Cmd/Ctrl + Enter)')}
      >
        {commitButtonLabel}
      </button>
    </div>
  </div>

  {#if !canSubmit && submitDisabledReason !== null}
    <p
      id="composer-submit-disabled-hint"
      class="submit-status-note submit-status-reason"
      role="status"
      data-testid="composer-submit-disabled-reason"
    >
      不可提交：{submitDisabledReason}
    </p>
  {:else if canSubmit && commitScopeSummary !== null}
    <p
      class="submit-status-note submit-status-ready"
      role="status"
      data-testid="composer-commit-scope-summary"
    >
      {commitScopeSummary}
    </p>
  {/if}
</div>

<style>
  .composer-scroll-body {
    flex: 1 1 0%;
    min-height: var(--wc-composer-subject-min-height);
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: var(--wc-composer-gap);
    overflow-y: auto;
    overscroll-behavior: contain;
    box-sizing: border-box;
  }

  .draft-section {
    display: flex;
    flex-direction: column;
    flex: 1 0 auto;
    gap: var(--wc-composer-gap);
    min-width: 0;
  }

  .field-group {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
  }

  .field-group-subject {
    flex-shrink: 0;
  }

  .field-group-body-expanded {
    flex: 1 0 auto;
  }

  .field-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
    min-width: 0;
  }

  .field-label-row {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1-5);
  }

  .field-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .body-toggle-btn {
    padding: 0 var(--space-1-5);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
  }

  .body-toggle-btn:hover {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .body-toggle-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .body-collapsed-summary {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    width: 100%;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) dashed var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-muted);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    text-align: left;
    cursor: pointer;
  }

  .body-collapsed-summary:hover {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
  }

  .body-collapsed-summary:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .body-collapsed-summary-filled {
    border-style: solid;
    color: var(--text-secondary);
  }

  .body-collapsed-action {
    color: var(--accent-primary);
    font-weight: 500;
    white-space: nowrap;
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
    flex: 1 0 auto;
    min-height: var(--wc-composer-body-min-height);
    resize: vertical;
    font-family: var(--font-mono);
  }

  .composer-action-dock {
    flex: 0 0 auto;
    flex-shrink: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding-top: var(--space-1);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    min-width: 0;
    box-sizing: border-box;
  }

  .submit-status-note {
    margin: 0;
    padding: var(--space-half) var(--space-1-5);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    word-break: break-word;
  }

  .submit-status-reason {
    background: var(--wc-submit-reason-bg);
    border-color: var(--wc-submit-reason-border);
    color: var(--wc-submit-reason-text);
  }

  .submit-status-ready {
    background: var(--wc-staged-bg);
    border-color: var(--wc-staged-border);
    color: var(--wc-staged-text);
    font-weight: 500;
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
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1-5);
  }

  .composer-options {
    flex: 1 1 var(--wc-composer-options-min-width);
    min-width: 0;
    max-width: 100%;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .composer-options-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    column-gap: var(--space-2);
    row-gap: var(--space-half);
    min-width: 0;
  }

  .amend-block,
  .no-verify-block {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
  }

  .amend-toggle-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }

  .amend-disabled-note {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .checkbox-label {
    display: inline-flex;
    align-items: flex-start;
    gap: var(--space-1);
    max-width: 100%;
    cursor: pointer;
    font-size: var(--font-size-xs);
    font-weight: 500;
    color: var(--text-primary);
  }

  .checkbox-input {
    margin: var(--space-half) 0 0;
    flex-shrink: 0;
    cursor: pointer;
  }

  .checkbox-input:disabled {
    cursor: not-allowed;
  }

  .checkbox-title {
    min-width: 0;
    white-space: normal;
    overflow-wrap: break-word;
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
    margin-left: auto;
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
