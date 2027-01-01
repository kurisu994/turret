<script lang="ts">
  // 中止进行中 Revert 显式确认对话框（12C.2）：
  // - 取消 / Escape 零写入，确认后调用 repoRevertAbort；
  // - 准确提示 Abort 通过 reset --merge 可能影响整个暂存区及关联工作区内容（含额外暂存的无关文件）；
  // - 消费恢复锁与外部忙碌状态，提供 Tab 焦点循环与焦点恢复。
  import { onDestroy, untrack } from 'svelte';
  import type { RepoSnapshot } from '$lib/ipc';
  import {
    isRevertAbortBaselineMatching,
    type RevertAbortConfirmationBaseline,
  } from '../../app/history-operations';
  import {
    captureModalPreviousFocus,
    handleModalTabCycle,
  } from '../shared/modal-focus-trap';

  interface RevertAbortConfirmDialogProps {
    conflictCount?: number;
    /** 当前暂存区中已暂存的非冲突变更文件数（可能因 git revert --abort 被重置丢失） */
    stagedCount?: number;
    /** 当前工作区/暂存区变更文件总数 */
    dirtyCount?: number;
    /** 打开确认框时冻结的 Revert 流程基线（与实时快照逐项比对，失配即禁用确认，W3B-R2-P1-03） */
    baseline?: RevertAbortConfirmationBaseline | null;
    /** 当前实时仓库快照（配合 baseline 检测流程变化） */
    snapshot?: RepoSnapshot | null;
    /** 当前仓库选择代次 */
    selectionGeneration?: number;
    submitting?: boolean;
    externalBusy?: boolean;
    needsRecovery?: boolean;
    recoveryReason?: string | null;
    errorMessage?: string | null;
    onCancel: () => void;
    onConfirm: () => void;
  }

  let {
    conflictCount = 0,
    stagedCount = 0,
    dirtyCount = 0,
    baseline = undefined,
    snapshot = undefined,
    selectionGeneration = 0,
    submitting = false,
    externalBusy = false,
    needsRecovery = false,
    recoveryReason = null,
    errorMessage = null,
    onCancel,
    onConfirm,
  }: RevertAbortConfirmDialogProps = $props();

  let dialogEl = $state<HTMLDivElement | null>(null);
  let cancelBtnEl = $state<HTMLButtonElement | null>(null);

  const previousFocus = captureModalPreviousFocus();
  onDestroy(() => {
    previousFocus?.restore();
  });

  const hasBaselineBinding = $derived<boolean>(
    baseline !== undefined || snapshot !== undefined,
  );
  const baselineCheck = $derived(
    hasBaselineBinding
      ? isRevertAbortBaselineMatching(
          baseline ?? null,
          snapshot ?? null,
          selectionGeneration,
        )
      : { matched: true, reason: null },
  );
  const isBaselineStale = $derived<boolean>(
    !submitting && hasBaselineBinding && !baselineCheck.matched,
  );

  const isBlocked = $derived<boolean>(
    submitting || externalBusy || needsRecovery || isBaselineStale,
  );
  const affectedTotalCount = $derived<number>(
    Math.max(dirtyCount, conflictCount + stagedCount),
  );

  function requestClose(): void {
    if (submitting) {
      return;
    }
    onCancel();
  }

  function handleConfirmClick(): void {
    if (isBlocked) {
      return;
    }
    onConfirm();
  }

  $effect(() => {
    const btn = cancelBtnEl;
    if (btn !== null) {
      untrack(() => {
        btn.focus?.();
      });
    }
  });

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
</script>

<div class="revert-abort-layer" data-testid="revert-abort-dialog-layer">
  <button
    type="button"
    class="revert-abort-backdrop"
    tabindex={-1}
    aria-label="关闭中止 Revert 确认框"
    data-testid="revert-abort-backdrop"
    disabled={submitting}
    onclick={requestClose}
  ></button>

  <div
    {@attach (node) => {
      dialogEl = node;
      return () => {
        dialogEl = null;
      };
    }}
    class="revert-abort-dialog"
    role="dialog"
    aria-modal="true"
    aria-labelledby="revert-abort-title"
    aria-describedby="revert-abort-desc"
    data-testid="revert-abort-dialog"
    data-focus-scope="text_input"
  >
    <header class="revert-abort-header">
      <h2 id="revert-abort-title" class="revert-abort-title">
        确认中止进行中的 Revert
      </h2>
      <button
        type="button"
        class="revert-abort-esc-btn"
        data-testid="revert-abort-close-btn"
        aria-label="关闭中止 Revert 确认框"
        disabled={submitting}
        onclick={requestClose}
      >
        Esc
      </button>
    </header>

    <div id="revert-abort-desc" class="revert-abort-body">
      <div class="revert-abort-warning" role="note" data-testid="revert-abort-warning">
        执行中止操作将调用 <code>git revert --abort</code>（底层按合并重置恢复至中止目标提交），退出当前进行中的 Revert 状态，并可能影响<strong>整个暂存区及相关工作区内容</strong>。
      </div>
      <p class="revert-abort-copy" data-testid="revert-abort-impact-copy">
        不仅会丢弃冲突解决过程中对冲突文件的临时改动，你在解决冲突期间额外修改并暂存的其他文件（包括与冲突无关的已暂存修改）也可能被重置至中止目标提交并丢失。
      </p>
      <p class="revert-abort-copy" data-testid="revert-abort-impact-counts">
        当前受影响统计：{conflictCount} 个未解决冲突文件、{stagedCount} 个额外已暂存变更文件，工作区与暂存区合计 {affectedTotalCount} 项变更。请确认上述修改无需保留后再继续。
      </p>

      {#if isBaselineStale}
        <div
          class="revert-abort-error"
          role="alert"
          data-testid="revert-abort-baseline-drifted"
        >
          <strong>原 Revert 流程已变化（确认已失效）：</strong>
          {baselineCheck.reason ??
            '仓库状态在打开确认框后已发生变化，请关闭后核对最新仓库状态。'}
        </div>
      {/if}

      {#if needsRecovery}
        <div
          class="revert-abort-error"
          role="alert"
          data-testid="revert-abort-recovery-blocked"
        >
          <strong>仓库当前处于恢复阻断锁：</strong>
          {recoveryReason ?? '请先关闭弹窗并点击顶部「刷新恢复」核对仓库状态后再执行中止操作。'}
        </div>
      {/if}

      {#if errorMessage}
        <div
          class="revert-abort-error"
          role="alert"
          data-testid="revert-abort-error"
        >
          {errorMessage}
        </div>
      {/if}
    </div>

    <footer class="revert-abort-footer">
      <button
        {@attach (node) => {
          cancelBtnEl = node;
          return () => {
            cancelBtnEl = null;
          };
        }}
        type="button"
        class="revert-abort-btn"
        data-testid="revert-abort-cancel-btn"
        disabled={submitting}
        onclick={requestClose}
      >
        取消
      </button>
      <button
        type="button"
        class="revert-abort-btn revert-abort-btn-danger"
        data-testid="revert-abort-confirm-btn"
        disabled={isBlocked}
        aria-disabled={isBlocked ? 'true' : undefined}
        aria-busy={submitting ? 'true' : undefined}
        onclick={handleConfirmClick}
      >
        {submitting ? '正在中止 Revert…' : '确认中止 Revert'}
      </button>
    </footer>
  </div>
</div>

<style>
  .revert-abort-layer {
    position: fixed;
    inset: 0;
    z-index: 68;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .revert-abort-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .revert-abort-dialog {
    position: relative;
    z-index: 1;
    display: flex;
    flex-direction: column;
    width: 100%;
    max-width: var(--branch-dialog-max-width);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: var(--branch-dialog-shadow);
    overflow: hidden;
  }

  .revert-abort-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .revert-abort-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .revert-abort-esc-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .revert-abort-body {
    display: flex;
    flex-direction: column;
    gap: var(--branch-dialog-gap);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .revert-abort-warning {
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-risk-high-border);
    border-radius: var(--radius-sm);
    background: var(--branch-risk-high-bg);
    color: var(--branch-risk-high-text);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .revert-abort-copy {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
  }

  .revert-abort-error {
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-error-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-error-bg);
    color: var(--branch-notice-error-text);
    font-size: var(--font-size-xs);
  }

  .revert-abort-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
  }

  .revert-abort-btn {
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

  .revert-abort-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .revert-abort-btn:focus-visible,
  .revert-abort-esc-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .revert-abort-btn:disabled,
  .revert-abort-esc-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .revert-abort-btn-danger {
    background: var(--btn-danger-bg);
    border-color: var(--btn-danger-border);
    color: var(--btn-danger-text);
    font-weight: 600;
  }

  .revert-abort-btn-danger:hover:not(:disabled) {
    background: var(--btn-danger-hover-bg);
    border-color: var(--btn-danger-hover-border);
  }
</style>
