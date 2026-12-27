<script lang="ts">
  // 分支轻量操作对话框视图（Rename / Delete / Merge / Rebase / Checkout）：
  // 集成结构化确认摘要（来源/目标/策略/风险）、错误分类下一步指引、900px 窄窗滚动表单与无障碍 Escape 保护。
  import { onDestroy, untrack } from 'svelte';
  import type { HeadKind, RepoSnapshot } from '$lib/ipc';
  import { captureBranchFocusTarget } from '../components/toolbar/Branch.helpers';
  import { redactActivityText } from '../components/toolbar/Activity.redact';
  import type { BranchFocusableTarget } from '../components/toolbar/Branch.types';
  import BranchOpSummaryCard from './BranchOpSummaryCard.svelte';
  import {
    buildBranchOpSummary,
    classifyCheckoutTargetRef,
    type BranchOpDialogState,
    type BranchOpStructuredSummary,
    type CheckoutDialogOption,
    type RenameDialogValidation,
  } from './branch-dialog-model';
  import {
    classifyBranchCommandError,
    type ShellNoticePayload,
  } from './branch-operation-feedback';
  import { formatRawDiagnosticDetailForDisplay } from './sync-outcome';

  let {
    dialog,
    checkoutOptions,
    renameValidation,
    headBranch,
    headKind = null,
    headOid = null,
    browsingRefName = null,
    snapshot = null,
    onClose,
    onSubmit,
    onDialogChange,
  }: {
    dialog: BranchOpDialogState;
    checkoutOptions: readonly CheckoutDialogOption[];
    renameValidation: RenameDialogValidation;
    headBranch: string | null;
    headKind?: HeadKind | null;
    headOid?: string | null;
    /** 侧栏当前正在浏览的历史引用（用于 Merge/Rebase 摘要明确区分实际 HEAD） */
    browsingRefName?: string | null;
    /** 当前仓库权威快照（用于未预绑 errorFeedback 时保持与主壳一致的零冲突分类） */
    snapshot?: RepoSnapshot | null;
    onClose: () => void;
    onSubmit: (event: SubmitEvent) => void;
    onDialogChange: (next: BranchOpDialogState) => void;
  } = $props();

  const summary = $derived<BranchOpStructuredSummary>(
    buildBranchOpSummary({
      dialog,
      checkoutOptions,
      headBranch,
      headKind,
      headOid,
      browsingRefName,
    }),
  );

  // R3-P2-07：优先复用已结合权威补扫快照得出的结构化反馈，未预绑时结合当前快照统一分类，防止脱离快照二次误判
  const errorFeedback = $derived<ShellNoticePayload | null>(
    dialog.error !== null
      ? (dialog.errorFeedback ??
          classifyBranchCommandError(dialog.kind, dialog.error, undefined, snapshot))
      : null,
  );

  // R3-P2-07：正文使用结构化分类后的清洗文案（覆盖保护与非冲突拒绝绝不展示误导性「发生冲突」前缀）
  const errorDisplayMessage = $derived.by<string>(() => {
    if (dialog.error === null) {
      return '';
    }
    const rawMsg =
      errorFeedback !== null && errorFeedback.message.trim().length > 0
        ? errorFeedback.message
        : dialog.error.message;
    const sanitized = redactActivityText(rawMsg).trim();
    const codePrefix = `[${dialog.error.code}]`;
    return sanitized.startsWith(codePrefix)
      ? sanitized
      : `${codePrefix} ${sanitized}`;
  });

  // 原始脱敏诊断（已剥离后端误导性「发生冲突：」中文前缀）保留在可展开详情区供排障
  const errorDetailText = $derived.by<string | null>(() => {
    if (dialog.error === null) {
      return null;
    }
    const rawDetail = formatRawDiagnosticDetailForDisplay(dialog.error);
    if (rawDetail === null) {
      return null;
    }
    const sanitizedDetail = redactActivityText(rawDetail).trim();
    if (sanitizedDetail.length === 0 || errorDisplayMessage.includes(sanitizedDetail)) {
      return null;
    }
    return sanitizedDetail;
  });

  const checkoutTargetCategory = $derived(
    dialog.kind === 'checkout'
      ? classifyCheckoutTargetRef({
          targetRef: dialog.targetRef,
          checkoutOptions,
          headBranch,
          headKind,
          headOid,
        }).category
      : null,
  );

  const confirmDisabled = $derived<boolean>(
    dialog.submitting ||
      (dialog.kind === 'rename' && !renameValidation.valid) ||
      (dialog.kind === 'delete' && dialog.requiresReconfirmation) ||
      (dialog.kind === 'checkout' &&
        (dialog.targetRef.trim().length === 0 ||
          checkoutTargetCategory === 'already_head')),
  );

  const checkoutTargetRef = $derived<string>(
    dialog.kind === 'checkout' ? dialog.targetRef : '',
  );

  // 打开前捕获原聚焦元素，关闭（组件卸载）时恢复焦点
  const previousFocus: BranchFocusableTarget | null =
    typeof document !== 'undefined'
      ? captureBranchFocusTarget(document.activeElement)
      : null;
  let focusRestored = false;
  let lastFocusedKind: BranchOpDialogState['kind'] | null = null;

  let renameInputEl = $state<HTMLInputElement | null>(null);
  let deleteForceCheckboxEl = $state<HTMLInputElement | null>(null);
  let mergeNoFfCheckboxEl = $state<HTMLInputElement | null>(null);
  let checkoutSelectEl = $state<HTMLSelectElement | null>(null);
  let checkoutInputEl = $state<HTMLInputElement | null>(null);
  let cancelBtnEl = $state<HTMLButtonElement | null>(null);
  let confirmBtnEl = $state<HTMLButtonElement | null>(null);
  let closeBtnEl = $state<HTMLButtonElement | null>(null);

  function pickInitialFocusTarget(
    kind: BranchOpDialogState['kind'],
  ): HTMLElement | null {
    const candidates: Array<HTMLElement | null> =
      kind === 'rename'
        ? [renameInputEl, cancelBtnEl, closeBtnEl]
        : kind === 'checkout'
          ? [checkoutSelectEl, checkoutInputEl, cancelBtnEl, closeBtnEl]
          : kind === 'delete'
            ? [deleteForceCheckboxEl, cancelBtnEl, closeBtnEl]
            : kind === 'merge'
              ? [mergeNoFfCheckboxEl, cancelBtnEl, closeBtnEl]
              : [cancelBtnEl, confirmBtnEl, closeBtnEl];

    for (const candidate of candidates) {
      if (candidate === null) {
        continue;
      }
      if (Reflect.get(candidate, 'disabled') !== true) {
        return candidate;
      }
    }
    return null;
  }

  function restorePreviousFocusOnce(): void {
    if (focusRestored) {
      return;
    }
    focusRestored = true;
    if (previousFocus !== null && previousFocus.isAlive()) {
      previousFocus.focus();
    }
  }

  onDestroy(() => {
    restorePreviousFocusOnce();
  });

  function requestSafeClose(): void {
    if (dialog.submitting) {
      return;
    }
    onClose();
  }

  // 所有模式打开（或切换模式）时自动将初始焦点移入弹窗内首个合适可交互控件
  $effect(() => {
    const kind = dialog.kind;
    const target = pickInitialFocusTarget(kind);
    if (target !== null && lastFocusedKind !== kind) {
      lastFocusedKind = kind;
      untrack(() => {
        target.focus();
      });
    }
  });

  // 对话框打开期间监听 Escape 关闭（提交在途时阻止误关）
  $effect(() => {
    if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') {
      return;
    }
    const handleDialogEsc = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        requestSafeClose();
      }
    };
    window.addEventListener('keydown', handleDialogEsc);
    return () => {
      window.removeEventListener('keydown', handleDialogEsc);
    };
  });
</script>

<div class="branch-op-dialog-layer" data-testid="branch-op-dialog-layer">
  <button
    type="button"
    class="branch-op-dialog-backdrop"
    tabindex={-1}
    aria-label="关闭分支操作对话框"
    data-testid="branch-op-dialog-backdrop"
    disabled={dialog.submitting}
    onclick={requestSafeClose}
  ></button>

  <div
    class="branch-op-dialog"
    role="dialog"
    aria-modal="true"
    aria-labelledby="branch-op-dialog-title"
    aria-describedby="branch-op-dialog-summary"
    data-testid="branch-op-dialog"
    data-op-kind={dialog.kind}
    data-risk-level={summary.riskLevel}
    data-focus-scope="text_input"
  >
    <header class="branch-op-dialog-header">
      <h2 id="branch-op-dialog-title" class="branch-op-dialog-title" data-testid="branch-op-dialog-title">
        {#if dialog.kind === 'rename'}
          重命名分支
        {:else if dialog.kind === 'delete'}
          {dialog.force ? '强制删除分支' : '删除分支'}
        {:else if dialog.kind === 'merge'}
          合并分支到当前分支
        {:else if dialog.kind === 'rebase'}
          变基当前分支
        {:else}
          检出分支或引用（Checkout）
        {/if}
      </h2>
      <button
        type="button"
        class="notice-close-btn"
        data-testid="branch-op-dialog-close-btn"
        aria-label="关闭分支操作对话框"
        disabled={dialog.submitting}
        aria-disabled={dialog.submitting ? 'true' : undefined}
        {@attach (node) => {
          closeBtnEl = node;
          return () => {
            closeBtnEl = null;
          };
        }}
        onclick={requestSafeClose}
      >
        Esc
      </button>
    </header>

    <form
      class="branch-op-dialog-form"
      data-testid="branch-op-dialog-form"
      onsubmit={onSubmit}
    >
      <div class="branch-op-dialog-body">
        <BranchOpSummaryCard
          {summary}
          testIdPrefix="branch-op-summary"
          containerId="branch-op-dialog-summary"
        />

        {#if dialog.kind === 'rename'}
          <div class="branch-op-field">
            <label class="branch-op-label" for="branch-op-rename-input">新分支名称</label>
            <input
              id="branch-op-rename-input"
              type="text"
              class={[
                'branch-op-input',
                dialog.touched && !renameValidation.valid && 'branch-op-input-invalid',
              ]}
              data-testid="branch-op-rename-input"
              value={dialog.newName}
              disabled={dialog.submitting}
              aria-invalid={dialog.touched && !renameValidation.valid ? 'true' : 'false'}
              aria-describedby={dialog.touched && !renameValidation.valid && renameValidation.error ? 'branch-op-rename-error' : undefined}
              {@attach (node) => {
                renameInputEl = node;
                return () => {
                  renameInputEl = null;
                };
              }}
              oninput={(e) => {
                if (dialog.kind === 'rename') {
                  onDialogChange({
                    ...dialog,
                    newName: e.currentTarget.value,
                    touched: true,
                    error: null,
                    errorFeedback: null,
                  });
                }
              }}
            />
            {#if dialog.touched && !renameValidation.valid && renameValidation.error}
              <p
                id="branch-op-rename-error"
                class="branch-op-field-error"
                role="alert"
                data-testid="branch-op-rename-error"
              >
                {renameValidation.error}
              </p>
            {/if}
          </div>
        {:else if dialog.kind === 'delete'}
          {#if dialog.expectedOid}
            <p class="branch-op-meta-line">
              锁定目标提交 OID：
              <code class="branch-op-code" data-testid="branch-op-delete-expected-oid">
                {dialog.expectedOid.slice(0, 7)}
              </code>
            </p>
          {/if}
          <label
            class={[
              'branch-op-checkbox-row',
              dialog.force && 'branch-op-checkbox-row-danger',
            ]}
            for="branch-op-delete-force-checkbox"
          >
            <input
              id="branch-op-delete-force-checkbox"
              type="checkbox"
              data-testid="branch-op-delete-force-checkbox"
              checked={dialog.force}
              disabled={dialog.submitting || dialog.requiresReconfirmation}
              {@attach (node) => {
                deleteForceCheckboxEl = node;
                return () => {
                  deleteForceCheckboxEl = null;
                };
              }}
              onchange={(e) => {
                if (dialog.kind === 'delete') {
                  onDialogChange({
                    ...dialog,
                    force: e.currentTarget.checked,
                    error: null,
                    errorFeedback: null,
                  });
                }
              }}
            />
            <span>强制删除（<code>-D</code>，即使包含尚未合并的提交也会立即移除本地引用）</span>
          </label>
        {:else if dialog.kind === 'merge'}
          <label class="branch-op-checkbox-row" for="branch-op-merge-noff-checkbox">
            <input
              id="branch-op-merge-noff-checkbox"
              type="checkbox"
              data-testid="branch-op-merge-noff-checkbox"
              checked={dialog.noFastForward}
              disabled={dialog.submitting}
              {@attach (node) => {
                mergeNoFfCheckboxEl = node;
                return () => {
                  mergeNoFfCheckboxEl = null;
                };
              }}
              onchange={(e) => {
                if (dialog.kind === 'merge') {
                  onDialogChange({
                    ...dialog,
                    noFastForward: e.currentTarget.checked,
                    error: null,
                    errorFeedback: null,
                  });
                }
              }}
            />
            <span>强制创建合并提交（<code>--no-ff</code>；未勾选时遵循仓库 <code>merge.ff</code> 配置）</span>
          </label>
        {:else if dialog.kind === 'checkout'}
          <div class="branch-op-field">
            <label class="branch-op-label" for="branch-op-checkout-select">选择分支或标签</label>
            <select
              id="branch-op-checkout-select"
              class="branch-op-input"
              data-testid="branch-op-checkout-select"
              value={checkoutOptions.some((o) => o.value === checkoutTargetRef)
                ? checkoutTargetRef
                : ''}
              disabled={dialog.submitting}
              {@attach (node) => {
                checkoutSelectEl = node;
                return () => {
                  checkoutSelectEl = null;
                };
              }}
              onchange={(e) => {
                if (dialog.kind === 'checkout' && e.currentTarget.value.length > 0) {
                  onDialogChange({
                    ...dialog,
                    targetRef: e.currentTarget.value,
                    error: null,
                    errorFeedback: null,
                  });
                }
              }}
            >
              <option value="">请选择目标引用或下方直接输入…</option>
              {#each checkoutOptions as opt (opt.value)}
                <option value={opt.value} disabled={opt.isHead}>
                  {opt.label}
                </option>
              {/each}
            </select>
          </div>
          <div class="branch-op-field">
            <label class="branch-op-label" for="branch-op-checkout-input">目标引用 / 提交 OID</label>
            <input
              id="branch-op-checkout-input"
              type="text"
              class="branch-op-input"
              data-testid="branch-op-checkout-input"
              placeholder="例如 refs/heads/main、v1.0.0 或提交 SHA"
              value={dialog.targetRef}
              disabled={dialog.submitting}
              {@attach (node) => {
                checkoutInputEl = node;
                return () => {
                  checkoutInputEl = null;
                };
              }}
              oninput={(e) => {
                if (dialog.kind === 'checkout') {
                  onDialogChange({
                    ...dialog,
                    targetRef: e.currentTarget.value,
                    error: null,
                    errorFeedback: null,
                  });
                }
              }}
            />
          </div>
        {/if}

        {#if dialog.error !== null}
          <div
            class="error-banner"
            role="alert"
            aria-live="assertive"
            data-testid="branch-op-dialog-error"
            data-error-code={dialog.error.code}
            data-error-category={errorFeedback?.category ?? 'error'}
          >
            {#if errorFeedback?.title}
              <strong class="error-banner-title">{errorFeedback.title}</strong>
            {/if}
            <p class="error-banner-message" data-testid="branch-op-dialog-error-message">
              {errorDisplayMessage}
            </p>
            {#if errorDetailText !== null}
              <details class="error-banner-details" data-testid="branch-op-dialog-error-details">
                <summary class="error-banner-details-summary">查看原始诊断详情</summary>
                <pre class="error-banner-details-body" data-testid="branch-op-dialog-error-detail-text">{errorDetailText}</pre>
              </details>
            {/if}
            {#if errorFeedback?.nextStep}
              <p class="error-banner-next" data-testid="branch-op-dialog-error-next-step">
                下一步：{errorFeedback.nextStep}
              </p>
            {/if}
          </div>
        {/if}
      </div>

      <footer class="branch-op-dialog-footer">
        <button
          type="button"
          class="branch-op-btn"
          data-testid="branch-op-cancel-btn"
          disabled={dialog.submitting}
          aria-disabled={dialog.submitting ? 'true' : undefined}
          {@attach (node) => {
            cancelBtnEl = node;
            return () => {
              cancelBtnEl = null;
            };
          }}
          onclick={requestSafeClose}
        >
          取消
        </button>
        <button
          type="submit"
          class={[
            'branch-op-btn',
            dialog.kind === 'delete'
              ? dialog.force
                ? 'branch-op-btn-danger-strong'
                : 'branch-op-btn-danger'
              : 'branch-op-btn-primary',
          ]}
          data-testid="branch-op-confirm-btn"
          disabled={confirmDisabled}
          aria-disabled={confirmDisabled ? 'true' : undefined}
          aria-busy={dialog.submitting ? 'true' : undefined}
          {@attach (node) => {
            confirmBtnEl = node;
            return () => {
              confirmBtnEl = null;
            };
          }}
        >
          {#if dialog.submitting}
            执行中…
          {:else if dialog.kind === 'rename'}
            确认重命名
          {:else if dialog.kind === 'delete'}
            {dialog.force ? '确认强制删除分支 (-D)' : '安全删除分支 (-d)'}
          {:else if dialog.kind === 'merge'}
            开始合并
          {:else if dialog.kind === 'rebase'}
            开始变基
          {:else}
            检出
          {/if}
        </button>
      </footer>
    </form>
  </div>
</div>

<style>
  .branch-op-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 65;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .branch-op-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .branch-op-dialog {
    position: relative;
    z-index: 1;
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: var(--branch-dialog-max-width);
    max-height: var(--branch-dialog-max-height);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: var(--branch-dialog-shadow);
    overflow: hidden;
  }

  .branch-op-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .branch-op-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .branch-op-dialog-form {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  .branch-op-dialog-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: var(--branch-dialog-gap);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .branch-op-meta-line {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .branch-op-code {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .branch-op-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .branch-op-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .branch-op-input {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-sm);
  }

  .branch-op-input:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .branch-op-input-invalid {
    border-color: var(--status-error-text);
  }

  .branch-op-field-error {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--status-error-text);
  }

  .branch-op-checkbox-row {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    padding: var(--space-1-5) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    line-height: var(--line-height-base);
    cursor: pointer;
  }

  .branch-op-checkbox-row-danger {
    background: var(--branch-risk-high-bg);
    border-color: var(--branch-risk-high-border);
    color: var(--branch-risk-high-text);
  }

  .branch-op-dialog-footer {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    flex-shrink: 0;
  }

  .branch-op-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .branch-op-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .branch-op-btn:focus-visible,
  .notice-close-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .branch-op-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .branch-op-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .branch-op-btn-danger {
    background: var(--branch-risk-high-bg);
    border-color: var(--branch-risk-high-border);
    color: var(--branch-risk-high-text);
    font-weight: 600;
  }

  .branch-op-btn-danger-strong {
    background: var(--status-error-text);
    border-color: var(--status-error-text);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .notice-close-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .notice-close-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .error-banner {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    margin: 0;
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-error-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-error-bg);
    color: var(--branch-notice-error-text);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    word-break: break-word;
  }

  .error-banner-title {
    font-weight: 600;
  }

  .error-banner-message,
  .error-banner-next {
    margin: 0;
  }

  .error-banner-next {
    color: var(--text-primary);
  }

  .error-banner-details {
    margin: 0;
    padding-top: var(--space-half);
  }

  .error-banner-details-summary {
    cursor: pointer;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .error-banner-details-body {
    margin: var(--space-1) 0 0;
    padding: var(--space-1-5);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    white-space: pre-wrap;
    word-break: break-word;
  }
</style>
