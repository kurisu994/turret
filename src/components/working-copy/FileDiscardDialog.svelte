<script lang="ts">
  // 工作副本文件 Discard Local Changes 二次确认对话框（12B.3）：
  // 严格承接 repoPrepareDiscardFiles 返回的 expectedTargets 与版本号；
  // 清晰区分已追踪文件的还原与未追踪文件/目录移入系统废纸篓（非永久删除，可恢复）；取消/Escape/关闭时零写入。
  import { onDestroy, untrack } from 'svelte';
  import {
    buildFileDiscardTargetViews,
    type FileDiscardTargetViewItem,
    type PendingFileDiscardConfirm,
  } from './fileMenuModel';

  interface FileDiscardDialogProps {
    /** 由 repoPrepareDiscardFiles 准备完成的待确认载荷 */
    pending: PendingFileDiscardConfirm;
    /** 是否正在执行 repoDiscardFiles（在途时禁用按钮并阻止误关） */
    submitting?: boolean;
    /** 取消或关闭回调（零写入，携带打开当次令牌防止旧监听误关新对话框，R3-P1-01） */
    onCancel: (confirmToken?: string) => void;
    /** 确认执行 repoDiscardFiles 回调（显式绑定打开当次不可变令牌与准备载荷，R3-P1-01） */
    onConfirm: (
      confirmToken: string,
      boundPending: PendingFileDiscardConfirm,
    ) => void;
  }

  let {
    pending,
    submitting = false,
    onCancel,
    onConfirm,
  }: FileDiscardDialogProps = $props();

  // 非响应式存活标记与打开当次不可变令牌快照：关闭/卸载/切换后立即作废旧按钮监听器（R3-P1-01）
  let dialogAlive = true;
  const capturedConfirmToken = untrack(() => pending.confirmToken ?? '');
  const capturedPending = untrack(() => pending);

  onDestroy(() => {
    dialogAlive = false;
  });

  let dialogEl = $state<HTMLDivElement | null>(null);
  let cancelBtnEl = $state<HTMLButtonElement | null>(null);

  const targetViews = $derived<FileDiscardTargetViewItem[]>(
    buildFileDiscardTargetViews(pending),
  );
  const trackedItems = $derived<FileDiscardTargetViewItem[]>(
    targetViews.filter((item) => !item.isUntracked),
  );
  const untrackedItems = $derived<FileDiscardTargetViewItem[]>(
    targetViews.filter((item) => item.isUntracked),
  );

  function isCapturedDialogStillCurrent(): boolean {
    return (
      dialogAlive &&
      pending !== null &&
      pending !== undefined &&
      (pending.confirmToken ?? '') === capturedConfirmToken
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

  // 默认聚焦「取消」按钮防止误触回车确认丢弃；卸载/关闭时安全归还触发元素焦点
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

  // 模态键盘与焦点隔离：Escape 关闭、Tab/Shift+Tab 循环锁定在弹框内、阻止焦点逸出至背景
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

<div class="file-discard-layer" data-testid="file-discard-dialog-layer">
  <button
    type="button"
    class="file-discard-backdrop"
    tabindex={-1}
    aria-label="关闭丢弃本地更改确认框"
    data-testid="file-discard-backdrop"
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
    class="file-discard-dialog"
    role="dialog"
    tabindex={-1}
    aria-modal="true"
    aria-labelledby="file-discard-dialog-title"
    aria-describedby="file-discard-dialog-summary"
    data-testid="file-discard-dialog"
    data-state-version={pending.prepared.stateVersion}
    data-index-version={pending.prepared.indexVersion}
    data-focus-scope="text_input"
    onkeydown={(event) => {
      if (event.key === 'Tab') {
        handleDialogTabCycle(event);
      }
    }}
  >
    <header class="file-discard-header">
      <h2 id="file-discard-dialog-title" class="file-discard-title">
        确认丢弃本地更改
      </h2>
      <button
        type="button"
        class="file-discard-esc-btn"
        data-testid="file-discard-close-btn"
        aria-label="关闭丢弃本地更改确认框"
        disabled={submitting}
        aria-disabled={submitting ? 'true' : undefined}
        onclick={requestSafeClose}
      >
        Esc
      </button>
    </header>

    <div id="file-discard-dialog-summary" class="file-discard-body">
      {#if trackedItems.length > 0}
        <section
          class="file-discard-section file-discard-section-tracked"
          data-testid="file-discard-tracked-section"
        >
          <h3 class="file-discard-section-title">
            已追踪文件还原（{trackedItems.length} 项）
          </h3>
          <p class="file-discard-section-desc">
            以下已追踪文件将恢复到暂存区 / HEAD 状态（保留已暂存改动，工作区本地未暂存修改将被丢弃）。
          </p>
          <ul class="file-discard-list">
            {#each trackedItems as item (item.repoPath)}
              <li
                class="file-discard-item"
                data-testid="file-discard-target-item"
                data-target-path={item.repoPath}
                data-target-kind={item.kind}
                data-target-untracked="false"
                data-target-classification={item.discardClassification}
              >
                <span class="file-discard-path">{item.displayPath}</span>
                <span class="file-discard-meta">
                  {item.kindLabel} · {item.actionSummary}
                </span>
              </li>
            {/each}
          </ul>
        </section>
      {/if}

      {#if untrackedItems.length > 0}
        <section
          class="file-discard-section file-discard-section-untracked"
          data-testid="file-discard-untracked-section"
        >
          <h3 class="file-discard-section-title">
            未追踪项移入系统废纸篓（{untrackedItems.length} 项）
          </h3>
          <p class="file-discard-section-desc">
            以下未追踪文件或目录将<strong>移入系统废纸篓</strong>，不会永久删除，后续可从系统废纸篓恢复。若移入废纸篓明确失败，原文件不会被永久删除；若系统回收状态返回结果不确定，系统将提供已收到的回收位置供您核对。
          </p>
          <ul class="file-discard-list">
            {#each untrackedItems as item (item.repoPath)}
              <li
                class="file-discard-item"
                data-testid="file-discard-target-item"
                data-target-path={item.repoPath}
                data-target-kind={item.kind}
                data-target-untracked="true"
                data-target-classification={item.discardClassification}
              >
                <span class="file-discard-path">{item.displayPath}</span>
                <span class="file-discard-meta">
                  {item.kindLabel} · {item.actionSummary} · {item.recoverableHint}
                </span>
                {#if item.mixedStateNote !== null}
                  <span
                    class="file-discard-mixed-note"
                    data-testid="file-discard-mixed-state-note"
                  >
                    {item.mixedStateNote}
                  </span>
                {/if}
              </li>
            {/each}
          </ul>
        </section>
      {/if}

      <p class="file-discard-version-meta" data-testid="file-discard-version-meta">
        锁定仓库快照版本：state v{pending.prepared.stateVersion} · index v{pending.prepared.indexVersion}
      </p>
    </div>

    <footer class="file-discard-footer">
      <button
        {@attach (node) => {
          cancelBtnEl = node;
          return () => {
            cancelBtnEl = null;
          };
        }}
        type="button"
        class="file-discard-btn"
        data-testid="file-discard-cancel-btn"
        disabled={submitting}
        aria-disabled={submitting ? 'true' : undefined}
        onclick={requestSafeClose}
      >
        取消
      </button>
      <button
        type="button"
        class="file-discard-btn file-discard-btn-danger"
        data-testid="file-discard-confirm-btn"
        data-confirm-token={capturedConfirmToken || undefined}
        disabled={submitting}
        aria-disabled={submitting ? 'true' : undefined}
        aria-busy={submitting ? 'true' : undefined}
        onclick={handleConfirmClick}
      >
        {#if submitting}
          正在丢弃…
        {:else if untrackedItems.length > 0 && trackedItems.length === 0}
          确认移入废纸篓
        {:else}
          确认丢弃更改
        {/if}
      </button>
    </footer>
  </div>
</div>

<style>
  .file-discard-layer {
    position: fixed;
    inset: 0;
    z-index: 68;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .file-discard-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .file-discard-dialog {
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

  .file-discard-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .file-discard-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .file-discard-esc-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .file-discard-esc-btn:focus-visible,
  .file-discard-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .file-discard-body {
    display: flex;
    flex-direction: column;
    gap: var(--branch-dialog-gap);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    overflow-y: auto;
  }

  .file-discard-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--branch-summary-pad-y) var(--branch-summary-pad-x);
    border: var(--space-hairline) solid var(--branch-summary-border);
    border-radius: var(--radius-sm);
    background: var(--branch-summary-bg);
  }

  .file-discard-section-tracked {
    border-color: var(--branch-risk-high-border);
    background: var(--branch-risk-high-bg);
  }

  .file-discard-section-untracked {
    border-color: var(--branch-risk-medium-border);
    background: var(--branch-risk-medium-bg);
  }

  .file-discard-section-title {
    margin: 0;
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-primary);
  }

  .file-discard-section-desc {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
  }

  .file-discard-list {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    list-style: none;
    margin: 0;
    padding: 0;
  }

  .file-discard-item {
    display: flex;
    flex-direction: column;
    gap: var(--space-hairline);
    padding: var(--space-1) var(--space-1-5);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
  }

  .file-discard-path {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-primary);
    word-break: break-all;
  }

  .file-discard-meta {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .file-discard-mixed-note {
    font-size: var(--font-size-xs);
    color: var(--branch-risk-medium-text);
    line-height: var(--line-height-base);
  }

  .file-discard-version-meta {
    margin: 0;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .file-discard-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
  }

  .file-discard-btn {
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

  .file-discard-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .file-discard-btn:disabled,
  .file-discard-esc-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .file-discard-btn.file-discard-btn-danger {
    background: var(--btn-danger-bg);
    border-color: var(--btn-danger-border);
    color: var(--btn-danger-text);
    font-weight: 600;
  }

  .file-discard-btn.file-discard-btn-danger:hover:not(:disabled) {
    background: var(--btn-danger-hover-bg);
    border-color: var(--btn-danger-hover-border);
    color: var(--btn-danger-text);
  }

  .file-discard-btn.file-discard-btn-danger:disabled {
    background: var(--btn-danger-disabled-bg);
    border-color: var(--btn-danger-border);
    color: var(--btn-danger-disabled-text);
  }
</style>
