<script lang="ts">
  // Stash 删除显式二次确认对话框（12B.4）：展示目标 selector、OID、分支、备注与文件数，取消/Escape 零写入；
  // 消费恢复锁与外部忙碌状态，提供 Tab 焦点循环与焦点恢复。
  import { onDestroy, untrack } from 'svelte';
  import type { StashEntry } from '$lib/ipc';
  import {
    captureModalPreviousFocus,
    handleModalTabCycle,
  } from '../shared/modal-focus-trap';
  import {
    formatStashDisplayMessage,
    formatStashTimestamp,
  } from './stash-model';

  interface StashDropConfirmDialogProps {
    entry: StashEntry;
    submitting?: boolean;
    externalBusy?: boolean;
    needsRecovery?: boolean;
    recoveryReason?: string | null;
    errorMessage?: string | null;
    onCancel: () => void;
    onConfirm: (entry: StashEntry) => void;
  }

  let {
    entry,
    submitting = false,
    externalBusy = false,
    needsRecovery = false,
    recoveryReason = null,
    errorMessage = null,
    onCancel,
    onConfirm,
  }: StashDropConfirmDialogProps = $props();

  let dialogEl = $state<HTMLDivElement | null>(null);
  let cancelBtnEl = $state<HTMLButtonElement | null>(null);

  const previousFocus = captureModalPreviousFocus();
  onDestroy(() => {
    previousFocus?.restore();
  });

  const isBlocked = $derived<boolean>(
    submitting || externalBusy || needsRecovery,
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
    onConfirm(entry);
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

<div class="stash-dialog-layer" data-testid="stash-drop-dialog-layer">
  <button
    type="button"
    class="stash-dialog-backdrop"
    tabindex={-1}
    aria-label="关闭删除 Stash 确认框"
    data-testid="stash-drop-backdrop"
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
    class="stash-dialog"
    role="dialog"
    aria-modal="true"
    aria-labelledby="stash-drop-dialog-title"
    aria-describedby="stash-drop-dialog-summary"
    data-testid="stash-drop-dialog"
    data-target-oid={entry.stashOid}
    data-focus-scope="text_input"
  >
    <header class="stash-dialog-header">
      <h2 id="stash-drop-dialog-title" class="stash-dialog-title">
        确认删除 Stash
      </h2>
      <button
        type="button"
        class="stash-dialog-esc-btn"
        data-testid="stash-drop-close-btn"
        aria-label="关闭删除 Stash 确认框"
        disabled={submitting}
        onclick={requestClose}
      >
        Esc
      </button>
    </header>

    <div id="stash-drop-dialog-summary" class="stash-dialog-body">
      <div class="stash-drop-warning" role="note">
        删除操作将从仓库 <code>refs/stash</code> 中永久移除以下贮藏条目，请确认该贮藏中的修改已不再需要。
      </div>

      <dl class="stash-drop-summary">
        <div class="stash-drop-row">
          <dt>选择器</dt>
          <dd data-testid="stash-drop-target-selector">
            <code>{entry.refName}</code>
          </dd>
        </div>
        <div class="stash-drop-row">
          <dt>稳定 OID</dt>
          <dd data-testid="stash-drop-target-oid">
            <code>{entry.stashOid.slice(0, 12)}</code>
          </dd>
        </div>
        <div class="stash-drop-row">
          <dt>来源分支</dt>
          <dd>{entry.branchName ?? '分离头 / 未知分支'}</dd>
        </div>
        <div class="stash-drop-row">
          <dt>摘要说明</dt>
          <dd data-testid="stash-drop-target-message">
            {formatStashDisplayMessage(entry)}
          </dd>
        </div>
        <div class="stash-drop-row">
          <dt>包含文件</dt>
          <dd>
            {entry.fileCount} 个文件 · {formatStashTimestamp(entry.timestampMs)}
          </dd>
        </div>
      </dl>

      {#if needsRecovery}
        <div
          class="stash-dialog-error"
          role="alert"
          data-testid="stash-drop-recovery-blocked"
        >
          <strong>仓库当前处于恢复阻断锁：</strong>
          {recoveryReason ?? '请先关闭弹窗并点击顶部「刷新恢复」核对仓库状态后再删除 Stash。'}
        </div>
      {/if}

      {#if errorMessage}
        <div
          class="stash-dialog-error"
          role="alert"
          data-testid="stash-drop-error"
        >
          {errorMessage}
        </div>
      {/if}
    </div>

    <footer class="stash-dialog-footer">
      <button
        {@attach (node) => {
          cancelBtnEl = node;
          return () => {
            cancelBtnEl = null;
          };
        }}
        type="button"
        class="stash-btn"
        data-testid="stash-drop-cancel-btn"
        disabled={submitting}
        onclick={requestClose}
      >
        取消
      </button>
      <button
        type="button"
        class="stash-btn stash-btn-danger"
        data-testid="stash-drop-confirm-btn"
        disabled={isBlocked}
        aria-disabled={isBlocked ? 'true' : undefined}
        aria-busy={submitting ? 'true' : undefined}
        onclick={handleConfirmClick}
      >
        {submitting ? '正在删除…' : `确认删除 ${entry.refName}`}
      </button>
    </footer>
  </div>
</div>

<style>
  .stash-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 68;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .stash-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .stash-dialog {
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

  .stash-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .stash-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .stash-dialog-esc-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .stash-dialog-body {
    display: flex;
    flex-direction: column;
    gap: var(--branch-dialog-gap);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    overflow-y: auto;
  }

  .stash-drop-warning {
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-risk-high-border);
    border-radius: var(--radius-sm);
    background: var(--branch-risk-high-bg);
    color: var(--branch-risk-high-text);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .stash-drop-summary {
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

  .stash-drop-row {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
  }

  .stash-drop-row dt {
    width: var(--branch-summary-label-width);
    flex-shrink: 0;
    color: var(--text-muted);
    font-weight: 600;
  }

  .stash-drop-row dd {
    margin: 0;
    min-width: 0;
    flex: 1;
    color: var(--text-primary);
    word-break: break-word;
  }

  .stash-dialog-error {
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-error-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-error-bg);
    color: var(--branch-notice-error-text);
    font-size: var(--font-size-xs);
  }

  .stash-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
  }

  .stash-btn {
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

  .stash-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .stash-btn:focus-visible,
  .stash-dialog-esc-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .stash-btn:disabled,
  .stash-dialog-esc-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .stash-btn-danger {
    background: var(--btn-danger-bg);
    border-color: var(--btn-danger-border);
    color: var(--btn-danger-text);
    font-weight: 600;
  }

  .stash-btn-danger:hover:not(:disabled) {
    background: var(--btn-danger-hover-bg);
    border-color: var(--btn-danger-hover-border);
  }
</style>
