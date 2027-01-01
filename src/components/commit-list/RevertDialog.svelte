<script lang="ts">
  // Revert 提交确认对话框（12C.2）：
  // - 支持 noCommit（--no-commit）选项；
  // - 当目标提交为合并提交（parentOids.length > 1）时强制要求选择合法 mainline（1..parentOids.length）；
  // - 非合并提交绝不显示 mainline 选择器且绝不向回调传递 mainline；
  // - 消费恢复锁与外部忙碌状态，提供 Tab 焦点循环与焦点恢复。
  import { onDestroy, untrack } from 'svelte';
  import type { CommitSummaryEntry } from '$lib/ipc_m11';
  import {
    captureModalPreviousFocus,
    handleModalTabCycle,
  } from '../shared/modal-focus-trap';

  export interface RevertDialogConfirmPayload {
    readonly targetCommitOid: string;
    readonly parentCount: number;
    readonly mainline?: number;
    readonly noCommit: boolean;
  }

  interface RevertDialogProps {
    entry: CommitSummaryEntry;
    headOid?: string | null;
    submitting?: boolean;
    externalBusy?: boolean;
    needsRecovery?: boolean;
    recoveryReason?: string | null;
    errorMessage?: string | null;
    onCancel: () => void;
    onConfirm: (payload: RevertDialogConfirmPayload) => void;
  }

  let {
    entry,
    headOid = null,
    submitting = false,
    externalBusy = false,
    needsRecovery = false,
    recoveryReason = null,
    errorMessage = null,
    onCancel,
    onConfirm,
  }: RevertDialogProps = $props();

  let noCommit = $state<boolean>(false);
  let selectedMainline = $state<number>(1);
  let dialogEl = $state<HTMLFormElement | null>(null);
  let cancelBtnEl = $state<HTMLButtonElement | null>(null);

  const previousFocus = captureModalPreviousFocus();
  onDestroy(() => {
    previousFocus?.restore();
  });

  const parentCount = $derived<number>(entry.parentOids.length);
  const isMergeCommit = $derived<boolean>(parentCount > 1);
  const isMainlineValid = $derived<boolean>(
    !isMergeCommit ||
      (Number.isSafeInteger(selectedMainline) &&
        selectedMainline >= 1 &&
        selectedMainline <= parentCount),
  );
  const isBlocked = $derived<boolean>(
    submitting || externalBusy || needsRecovery,
  );
  const canSubmit = $derived<boolean>(!isBlocked && isMainlineValid);

  // 目标提交变化时重置表单状态，避免旧合并提交的 mainline 编号残留
  $effect(() => {
    void entry.oid;
    untrack(() => {
      noCommit = false;
      selectedMainline = 1;
    });
  });

  $effect(() => {
    const btn = cancelBtnEl;
    if (btn !== null) {
      untrack(() => {
        btn.focus?.();
      });
    }
  });

  function requestClose(): void {
    if (submitting) {
      return;
    }
    onCancel();
  }

  $effect(() => {
    if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        requestClose();
        return;
      }
      if (event.key === 'Tab') {
        handleModalTabCycle(event, dialogEl);
      }
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => {
      window.removeEventListener('keydown', handleKeyDown, true);
    };
  });

  function handleSubmit(event?: Event): void {
    event?.preventDefault();
    if (!canSubmit) {
      return;
    }
    onConfirm({
      targetCommitOid: entry.oid,
      parentCount,
      ...(isMergeCommit ? { mainline: selectedMainline } : {}),
      noCommit,
    });
  }
</script>

<div class="history-dialog-layer" data-testid="revert-dialog-layer">
  <button
    type="button"
    class="history-dialog-backdrop"
    tabindex={-1}
    aria-label="关闭 Revert 提交对话框"
    data-testid="revert-dialog-backdrop"
    disabled={submitting}
    onclick={requestClose}
  ></button>

  <form
    {@attach (node) => {
      dialogEl = node;
      return () => {
        dialogEl = null;
      };
    }}
    class="history-dialog"
    role="dialog"
    aria-modal="true"
    aria-labelledby="revert-dialog-title"
    aria-describedby="revert-dialog-desc"
    data-testid="revert-dialog"
    data-target-oid={entry.oid}
    data-is-merge={isMergeCommit ? 'true' : 'false'}
    data-focus-scope="text_input"
    onsubmit={handleSubmit}
  >
    <header class="history-dialog-header">
      <h2 id="revert-dialog-title" class="history-dialog-title">
        Revert 提交
      </h2>
      <button
        type="button"
        class="history-dialog-esc-btn"
        data-testid="revert-dialog-close-btn"
        aria-label="关闭 Revert 提交对话框"
        disabled={submitting}
        onclick={requestClose}
      >
        Esc
      </button>
    </header>

    <div id="revert-dialog-desc" class="history-dialog-body">
      <p class="history-dialog-intro">
        Revert 将基于当前 HEAD 生成反向改动以撤销目标提交，不会重写既有提交历史。若产生冲突，可在 Working Copy 中解决后继续或中止。
      </p>

      <dl class="history-dialog-summary">
        <div class="history-dialog-row">
          <dt>目标提交</dt>
          <dd data-testid="revert-target-oid">
            <code>{entry.shortOid}</code>
            <span class="history-dialog-full-oid">{entry.oid}</span>
          </dd>
        </div>
        <div class="history-dialog-row">
          <dt>提交说明</dt>
          <dd data-testid="revert-target-subject">
            {entry.subject || '(无提交说明)'}
          </dd>
        </div>
        <div class="history-dialog-row">
          <dt>作者</dt>
          <dd>{entry.authorName || '未知作者'}</dd>
        </div>
        {#if headOid}
          <div class="history-dialog-row">
            <dt>当前 HEAD</dt>
            <dd><code>{headOid.slice(0, 7)}</code></dd>
          </div>
        {/if}
      </dl>

      {#if needsRecovery}
        <div
          class="history-dialog-error"
          role="alert"
          data-testid="revert-recovery-blocked"
        >
          <strong>仓库当前处于恢复阻断锁：</strong>
          {recoveryReason ?? '请先关闭弹窗并点击顶部「刷新恢复」核对仓库状态后再执行 Revert。'}
        </div>
      {/if}

      {#if isMergeCommit}
        <fieldset
          class="revert-mainline-fieldset"
          data-testid="revert-mainline-group"
        >
          <legend class="revert-mainline-legend">
            合并提交主线父提交（mainline，必选）
          </legend>
          <p class="revert-mainline-hint">
            该提交包含 {parentCount} 个父提交，Git 需要明确指定要保留的主线分支（通常父提交 #1 为合并发生时所在的当前分支）。
          </p>
          <div class="revert-mainline-list">
            {#each entry.parentOids as parentOid, idx (`${idx + 1}:${parentOid}`)}
              {@const mainlineNum = idx + 1}
              <label
                class={[
                  'revert-mainline-option',
                  selectedMainline === mainlineNum && 'revert-mainline-option-active',
                ]}
                data-testid={`revert-mainline-option-${mainlineNum}`}
              >
                <input
                  type="radio"
                  name="revert-mainline"
                  value={mainlineNum}
                  checked={selectedMainline === mainlineNum}
                  disabled={isBlocked}
                  data-testid={`revert-mainline-radio-${mainlineNum}`}
                  onchange={() => {
                    selectedMainline = mainlineNum;
                  }}
                />
                <span class="revert-mainline-copy">
                  <strong>父提交 #{mainlineNum}</strong>
                  <code>{parentOid.slice(0, 12)}</code>
                  <span class="revert-mainline-sub">
                    {mainlineNum === 1
                      ? '第一父提交（默认主线分支）'
                      : `第 ${mainlineNum} 父提交（合入分支）`}
                  </span>
                </span>
              </label>
            {/each}
          </div>
        </fieldset>
      {/if}

      <label class="history-dialog-checkbox">
        <input
          type="checkbox"
          checked={noCommit}
          disabled={isBlocked}
          data-testid="revert-no-commit-checkbox"
          onchange={(event) => {
            noCommit = event.currentTarget.checked;
          }}
        />
        <span>
          仅应用反向改动到工作区与暂存区，不自动创建提交（<code>--no-commit</code>）
        </span>
      </label>

      {#if errorMessage}
        <div
          class="history-dialog-error"
          role="alert"
          data-testid="revert-dialog-error"
        >
          {errorMessage}
        </div>
      {/if}
    </div>

    <footer class="history-dialog-footer">
      <button
        {@attach (node) => {
          cancelBtnEl = node;
          return () => {
            cancelBtnEl = null;
          };
        }}
        type="button"
        class="history-btn"
        data-testid="revert-cancel-btn"
        disabled={submitting}
        onclick={requestClose}
      >
        取消
      </button>
      <button
        type="submit"
        class="history-btn history-btn-primary"
        data-testid="revert-confirm-btn"
        disabled={!canSubmit}
        aria-busy={submitting ? 'true' : undefined}
      >
        {submitting
          ? '正在执行 Revert…'
          : noCommit
            ? '应用反向改动（不提交）'
            : '确认 Revert'}
      </button>
    </footer>
  </form>
</div>

<style>
  .history-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 66;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .history-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .history-dialog {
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

  .history-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .history-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .history-dialog-esc-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .history-dialog-body {
    display: flex;
    flex-direction: column;
    gap: var(--branch-dialog-gap);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    overflow-y: auto;
  }

  .history-dialog-intro {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
  }

  .history-dialog-summary {
    margin: 0;
    padding: var(--branch-summary-pad-y) var(--branch-summary-pad-x);
    border: var(--space-hairline) solid var(--branch-summary-border);
    border-radius: var(--radius-sm);
    background: var(--branch-summary-bg);
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
  }

  .history-dialog-row {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
  }

  .history-dialog-row dt {
    width: var(--branch-summary-label-width);
    flex-shrink: 0;
    color: var(--text-muted);
    font-weight: 600;
  }

  .history-dialog-row dd {
    margin: 0;
    min-width: 0;
    flex: 1;
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: var(--space-1);
    word-break: break-word;
  }

  .history-dialog-full-oid {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    word-break: break-all;
  }

  .revert-mainline-fieldset {
    margin: 0;
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-warning-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-warning-bg);
    display: flex;
    flex-direction: column;
    gap: var(--space-1-5);
  }

  .revert-mainline-legend {
    padding: 0 var(--space-1);
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--branch-notice-warning-text);
  }

  .revert-mainline-hint {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
  }

  .revert-mainline-list {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .revert-mainline-option {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    padding: var(--space-1-5) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    cursor: pointer;
  }

  .revert-mainline-option-active {
    border-color: var(--accent-primary);
    background: var(--bg-selected);
  }

  .revert-mainline-copy {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
  }

  .revert-mainline-sub {
    color: var(--text-muted);
  }

  .history-dialog-checkbox {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    line-height: var(--line-height-base);
    cursor: pointer;
  }

  .history-dialog-error {
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-error-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-error-bg);
    color: var(--branch-notice-error-text);
    font-size: var(--font-size-xs);
  }

  .history-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
  }

  .history-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 500;
    cursor: pointer;
  }

  .history-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .history-btn:focus-visible,
  .history-dialog-esc-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .history-btn:disabled,
  .history-dialog-esc-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .history-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .history-btn-primary:hover:not(:disabled) {
    background: var(--accent-hover);
    border-color: var(--accent-hover);
  }
</style>
