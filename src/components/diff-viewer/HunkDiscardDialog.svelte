<script lang="ts">
  // Discard Hunk 二次确认对话框（12B.3）：
  // 清晰展示目标文件路径、Hunk 头部/行号范围与工作区修改风险；取消/Escape/关闭时零写入。
  import { onDestroy, untrack } from 'svelte';
  import { formatByteSize } from './unifiedDiffFormat';
  import type { PendingHunkDiscard } from './hunkActionsModel';

  interface HunkDiscardDialogProps {
    /** 当前待确认的 Discard Hunk 目标与上下文 */
    pending: PendingHunkDiscard;
    /** 是否正在执行丢弃写入（在途期间禁用按钮并阻止误关） */
    submitting?: boolean;
    /** 取消或关闭回调（零写入，显式携带打开当次令牌，防旧监听误关新对话框，R3-P1-01） */
    onCancel: (confirmToken?: string) => void;
    /** 确认执行 Discard Hunk 回调（显式绑定打开当次不可变令牌与目标上下文，R3-P1-01） */
    onConfirm: (confirmToken: string, boundPending: PendingHunkDiscard) => void;
  }

  let {
    pending,
    submitting = false,
    onCancel,
    onConfirm,
  }: HunkDiscardDialogProps = $props();

  // 非响应式存活标记与打开当次不可变令牌快照：关闭/卸载/切换目标后第一时间作废旧按钮监听器（R3-P1-01）
  let dialogAlive = true;
  const capturedConfirmToken = untrack(() => pending.confirmToken);
  const capturedPending = untrack(() => pending);

  onDestroy(() => {
    dialogAlive = false;
  });

  let dialogEl = $state<HTMLDivElement | null>(null);
  let cancelBtnEl = $state<HTMLButtonElement | null>(null);

  function isCapturedDialogStillCurrent(): boolean {
    return (
      dialogAlive &&
      pending !== null &&
      pending !== undefined &&
      pending.confirmToken === capturedConfirmToken
    );
  }

  function requestSafeClose(): void {
    if (!isCapturedDialogStillCurrent() || submitting) {
      return;
    }
    onCancel(capturedConfirmToken);
  }

  function handleConfirmClick(): void {
    if (!isCapturedDialogStillCurrent() || submitting) {
      return;
    }
    onConfirm(capturedConfirmToken, capturedPending);
  }

  function isElementInsideDialog(target: unknown): boolean {
    const container = dialogEl;
    if (!container || target === null || target === undefined || typeof target !== 'object') {
      return false;
    }
    if (target === container) {
      return true;
    }
    if (
      typeof Node !== 'undefined' &&
      target instanceof Node &&
      typeof container.contains === 'function'
    ) {
      return container.contains(target);
    }
    let cursor: unknown =
      Reflect.get(target, 'parent') ?? Reflect.get(target, 'parentNode');
    while (cursor !== null && cursor !== undefined && typeof cursor === 'object') {
      if (cursor === container) {
        return true;
      }
      cursor = Reflect.get(cursor, 'parent') ?? Reflect.get(cursor, 'parentNode');
    }
    return false;
  }

  function collectFocusableElements(): HTMLElement[] {
    const container = dialogEl;
    if (!container) {
      return [];
    }
    if (typeof container.querySelectorAll === 'function') {
      const nodes = Array.from(
        container.querySelectorAll<HTMLElement>(
          'button:not([disabled]), [href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])',
        ),
      );
      if (nodes.length > 0) {
        return nodes;
      }
    }
    const found: HTMLElement[] = [];
    const visit = (node: unknown): void => {
      if (node === null || node === undefined || typeof node !== 'object') {
        return;
      }
      const children: unknown = Reflect.get(node, 'children');
      if (!Array.isArray(children)) {
        return;
      }
      for (const child of children) {
        if (child !== null && typeof child === 'object') {
          const tag = String(
            Reflect.get(child, 'tag') ?? Reflect.get(child, 'tagName') ?? '',
          ).toLowerCase();
          const getAttr = Reflect.get(child, 'getAttribute');
          const disabledAttr =
            typeof getAttr === 'function'
              ? (getAttr as (name: string) => string | null).call(child, 'disabled')
              : null;
          const ariaDisabled =
            typeof getAttr === 'function'
              ? (getAttr as (name: string) => string | null).call(child, 'aria-disabled')
              : null;
          const tabIndexAttr =
            typeof getAttr === 'function'
              ? (getAttr as (name: string) => string | null).call(child, 'tabindex')
              : null;
          const isDisabled =
            Reflect.get(child, 'disabled') === true ||
            disabledAttr !== null ||
            ariaDisabled === 'true';
          const isFocusableTag =
            tag === 'button' ||
            tag === 'input' ||
            tag === 'select' ||
            tag === 'textarea' ||
            tag === 'a';
          const isFocusable =
            !isDisabled &&
            ((isFocusableTag && tabIndexAttr !== '-1') ||
              (tabIndexAttr !== null && tabIndexAttr !== '-1'));
          if (isFocusable) {
            found.push(child as HTMLElement);
          }
          visit(child);
        }
      }
    };
    visit(container);
    return found;
  }

  function focusElementSafely(element: unknown): void {
    if (
      element !== null &&
      element !== undefined &&
      typeof element === 'object' &&
      typeof Reflect.get(element, 'focus') === 'function'
    ) {
      (Reflect.get(element, 'focus') as () => void).call(element);
    }
  }

  function handleDialogTabCycle(event: KeyboardEvent): void {
    if (event.key !== 'Tab') {
      return;
    }
    const focusables = collectFocusableElements();
    if (focusables.length === 0) {
      event.preventDefault?.();
      event.stopPropagation?.();
      focusElementSafely(dialogEl);
      return;
    }
    const activeEl =
      typeof document !== 'undefined' ? document.activeElement : null;
    const currentIdx = focusables.findIndex((el) => el === activeEl);
    event.preventDefault?.();
    event.stopPropagation?.();
    if (event.shiftKey) {
      const nextIdx =
        currentIdx <= 0 ? focusables.length - 1 : currentIdx - 1;
      focusElementSafely(focusables[nextIdx]);
    } else {
      const nextIdx =
        currentIdx < 0 || currentIdx >= focusables.length - 1
          ? 0
          : currentIdx + 1;
      focusElementSafely(focusables[nextIdx]);
    }
  }

  // 打开时记录触发元素并将默认焦点落在「取消」按钮上；卸载关闭时将焦点安全归还触发元素
  $effect(() => {
    const btn = cancelBtnEl;
    const previousFocus: unknown =
      typeof document !== 'undefined' ? document.activeElement : null;
    if (btn !== null) {
      untrack(() => {
        focusElementSafely(btn);
      });
    }
    return () => {
      if (
        previousFocus !== null &&
        previousFocus !== undefined &&
        typeof previousFocus === 'object' &&
        Reflect.get(previousFocus, 'isConnected') !== false
      ) {
        focusElementSafely(previousFocus);
      }
    };
  });

  // 模态键盘与焦点隔离：Escape 关闭、Tab/Shift+Tab 循环锁定在弹框内、拦截焦点逸出至背景
  $effect(() => {
    if (
      typeof window === 'undefined' ||
      typeof window.addEventListener !== 'function'
    ) {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault?.();
        event.stopPropagation?.();
        requestSafeClose();
        return;
      }
      if (event.key === 'Tab') {
        handleDialogTabCycle(event);
      }
    };
    const handleFocusIn = (event: FocusEvent): void => {
      if (!isElementInsideDialog(event.target)) {
        const focusables = collectFocusableElements();
        focusElementSafely(focusables[0] ?? cancelBtnEl ?? dialogEl);
      }
    };
    window.addEventListener('keydown', handleKeyDown, true);
    window.addEventListener('focusin', handleFocusIn, true);
    return () => {
      window.removeEventListener('keydown', handleKeyDown, true);
      window.removeEventListener('focusin', handleFocusIn, true);
    };
  });
</script>

<div class="hunk-dialog-layer" data-testid="hunk-discard-dialog-layer">
  <button
    type="button"
    class="hunk-dialog-backdrop"
    tabindex={-1}
    aria-label="关闭丢弃区块确认框"
    data-testid="hunk-discard-backdrop"
    disabled={submitting}
    onclick={requestSafeClose}
  ></button>

  <div
    {@attach (node) => {
      dialogEl = node;
      return () => {
        dialogEl = null;
      };
    }}
    class="hunk-dialog"
    role="dialog"
    tabindex={-1}
    aria-modal="true"
    aria-labelledby="hunk-discard-dialog-title"
    aria-describedby="hunk-discard-dialog-desc"
    data-testid="hunk-discard-dialog"
    data-hunk-id={pending.target.hunkId}
    data-hunk-index={pending.target.hunkIndex}
    data-focus-scope="text_input"
    onkeydown={(event) => {
      if (event.key === 'Tab') {
        handleDialogTabCycle(event);
      }
    }}
  >
    <header class="hunk-dialog-header">
      <h2 id="hunk-discard-dialog-title" class="hunk-dialog-title">
        确认丢弃区块更改
      </h2>
      <button
        type="button"
        class="hunk-dialog-esc-btn"
        data-testid="hunk-discard-close-btn"
        aria-label="关闭丢弃区块确认框"
        disabled={submitting}
        aria-disabled={submitting ? 'true' : undefined}
        onclick={requestSafeClose}
      >
        Esc
      </button>
    </header>

    <div class="hunk-dialog-body">
      <p id="hunk-discard-dialog-desc" class="hunk-dialog-warning">
        此操作将直接还原工作区中该区块的本地改动（不影响暂存区及同文件的其他未选区块）。丢弃后的工作区修改无法通过本界面自动恢复，请确认后再继续。
      </p>

      <dl class="hunk-dialog-summary">
        <dt>目标文件</dt>
        <dd class="hunk-dialog-mono" data-testid="hunk-discard-target-path">
          {pending.context.displayPath}
        </dd>
        <dt>目标区块</dt>
        <dd class="hunk-dialog-mono" data-testid="hunk-discard-hunk-title">
          {pending.target.title}
        </dd>
        <dt>变更规模</dt>
        <dd class="hunk-dialog-mono">
          {pending.target.lineCount} 行 · {formatByteSize(pending.target.byteSize)}
        </dd>
      </dl>
    </div>

    <footer class="hunk-dialog-footer">
      <button
        {@attach (node) => {
          cancelBtnEl = node;
          return () => {
            cancelBtnEl = null;
          };
        }}
        type="button"
        class="hunk-dialog-btn"
        data-testid="hunk-discard-cancel-btn"
        disabled={submitting}
        aria-disabled={submitting ? 'true' : undefined}
        onclick={requestSafeClose}
      >
        取消
      </button>
      <button
        type="button"
        class="hunk-dialog-btn hunk-dialog-btn-danger"
        data-testid="hunk-discard-confirm-btn"
        data-confirm-token={capturedConfirmToken}
        disabled={submitting}
        aria-disabled={submitting ? 'true' : undefined}
        aria-busy={submitting ? 'true' : undefined}
        onclick={handleConfirmClick}
      >
        {submitting ? '丢弃中…' : '确认丢弃区块'}
      </button>
    </footer>
  </div>
</div>

<style>
  .hunk-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 68;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .hunk-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .hunk-dialog {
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

  .hunk-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .hunk-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .hunk-dialog-esc-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .hunk-dialog-esc-btn:focus-visible,
  .hunk-dialog-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .hunk-dialog-body {
    display: flex;
    flex-direction: column;
    gap: var(--branch-dialog-gap);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    overflow-y: auto;
  }

  .hunk-dialog-warning {
    margin: 0;
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-risk-high-border);
    border-radius: var(--radius-sm);
    background: var(--branch-risk-high-bg);
    color: var(--branch-risk-high-text);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .hunk-dialog-summary {
    display: grid;
    grid-template-columns: minmax(0, var(--branch-summary-label-width)) minmax(0, 1fr);
    gap: var(--space-1) var(--space-2);
    margin: 0;
    padding: var(--branch-summary-pad-y) var(--branch-summary-pad-x);
    border: var(--space-hairline) solid var(--branch-summary-border);
    border-radius: var(--radius-sm);
    background: var(--branch-summary-bg);
    font-size: var(--font-size-xs);
  }

  .hunk-dialog-summary dt {
    color: var(--text-muted);
    font-weight: 600;
  }

  .hunk-dialog-summary dd {
    margin: 0;
    color: var(--text-primary);
    word-break: break-all;
  }

  .hunk-dialog-mono {
    font-family: var(--font-mono);
  }

  .hunk-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
  }

  .hunk-dialog-btn {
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

  .hunk-dialog-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .hunk-dialog-btn:disabled,
  .hunk-dialog-esc-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .hunk-dialog-btn.hunk-dialog-btn-danger {
    background: var(--btn-danger-bg);
    border-color: var(--btn-danger-border);
    color: var(--btn-danger-text);
    font-weight: 600;
  }

  .hunk-dialog-btn.hunk-dialog-btn-danger:hover:not(:disabled) {
    background: var(--btn-danger-hover-bg);
    border-color: var(--btn-danger-hover-border);
    color: var(--btn-danger-text);
  }

  .hunk-dialog-btn.hunk-dialog-btn-danger:disabled {
    background: var(--btn-danger-disabled-bg);
    border-color: var(--btn-danger-border);
    color: var(--btn-danger-disabled-text);
  }
</style>
