<script lang="ts">
  // 分支轻量操作对话框视图（Rename / Delete / Merge / Rebase / Checkout）：与业务控制分离，持有自身 scoped styles 与焦点/Escape 交互。
  import { untrack } from 'svelte';
  import type { HeadKind } from '$lib/ipc';
  import type {
    BranchOpDialogState,
    CheckoutDialogOption,
    RenameDialogValidation,
  } from './branch-dialog-model';

  let {
    dialog,
    checkoutOptions,
    renameValidation,
    headBranch,
    headKind = null,
    headOid = null,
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
    onClose: () => void;
    onSubmit: (event: SubmitEvent) => void;
    onDialogChange: (next: BranchOpDialogState) => void;
  } = $props();

  /** 面向用户的当前检出目标文案（区分正常本地分支与分离头） */
  const currentTargetDesc = $derived.by<{ prefix: string; code: string }>(() => {
    if (headKind === 'Detached') {
      const shortOid = headOid?.trim().slice(0, 7) ?? '';
      return {
        prefix: '当前分离头',
        code: shortOid.length > 0 ? `detached @ ${shortOid}` : 'HEAD (detached)',
      };
    }
    return {
      prefix: '当前分支',
      code: headBranch ?? 'HEAD',
    };
  });

  let inputEl = $state<HTMLInputElement | null>(null);

  // 重命名对话框打开时自动聚焦输入框
  $effect(() => {
    if (dialog.kind === 'rename' && inputEl !== null) {
      untrack(() => {
        inputEl?.focus();
      });
    }
  });

  // 对话框打开期间监听 Escape 关闭
  $effect(() => {
    if (typeof window === 'undefined' || typeof window.addEventListener !== 'function') {
      return;
    }
    const handleDialogEsc = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        onClose();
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
    onclick={onClose}
  ></button>

  <div
    class="branch-op-dialog"
    role="dialog"
    aria-modal="true"
    aria-labelledby="branch-op-dialog-title"
    data-testid="branch-op-dialog"
    data-op-kind={dialog.kind}
    data-focus-scope="text_input"
  >
    <header class="branch-op-dialog-header">
      <h2 id="branch-op-dialog-title" class="branch-op-dialog-title" data-testid="branch-op-dialog-title">
        {#if dialog.kind === 'rename'}
          重命名分支
        {:else if dialog.kind === 'delete'}
          删除分支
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
        disabled={dialog.submitting}
        onclick={onClose}
      >
        Esc
      </button>
    </header>

    <form
      class="branch-op-dialog-form"
      data-testid="branch-op-dialog-form"
      onsubmit={onSubmit}
    >
      {#if dialog.kind === 'rename'}
        <p class="branch-op-desc">
          将本地分支 <code class="branch-op-code">{dialog.entry.shortName}</code> 重命名为：
        </p>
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
            {@attach (node) => {
              inputEl = node;
              return () => {
                inputEl = null;
              };
            }}
            oninput={(e) => {
              if (dialog.kind === 'rename') {
                onDialogChange({
                  ...dialog,
                  newName: e.currentTarget.value,
                  touched: true,
                  error: null,
                });
              }
            }}
          />
          {#if dialog.touched && !renameValidation.valid && renameValidation.error}
            <p class="branch-op-field-error" role="alert" data-testid="branch-op-rename-error">
              {renameValidation.error}
            </p>
          {/if}
        </div>
      {:else if dialog.kind === 'delete'}
        <p class="branch-op-desc">
          确定要删除本地分支 <code class="branch-op-code">{dialog.entry.shortName}</code>{#if dialog.expectedOid}（锁定提交 <code class="branch-op-code" data-testid="branch-op-delete-expected-oid">{dialog.expectedOid.slice(0, 7)}</code>）{/if} 吗？默认仅安全删除已合并分支（<code>-d</code>）。
        </p>
        <label class="branch-op-checkbox-row" for="branch-op-delete-force-checkbox">
          <input
            id="branch-op-delete-force-checkbox"
            type="checkbox"
            data-testid="branch-op-delete-force-checkbox"
            checked={dialog.force}
            disabled={dialog.submitting || dialog.requiresReconfirmation}
            onchange={(e) => {
              if (dialog.kind === 'delete') {
                onDialogChange({
                  ...dialog,
                  force: e.currentTarget.checked,
                  error: null,
                });
              }
            }}
          />
          <span>强制删除（<code>-D</code>，即使包含尚未合并的提交）</span>
        </label>
      {:else if dialog.kind === 'merge'}
        <p class="branch-op-desc">
          将 <code class="branch-op-code">{dialog.entry.shortName}</code> 合并到{currentTargetDesc.prefix} <code class="branch-op-code">{currentTargetDesc.code}</code>。如遇冲突将保留现场并交由 Working Copy 状态横幅处理。
        </p>
        <label class="branch-op-checkbox-row" for="branch-op-merge-noff-checkbox">
          <input
            id="branch-op-merge-noff-checkbox"
            type="checkbox"
            data-testid="branch-op-merge-noff-checkbox"
            checked={dialog.noFastForward}
            disabled={dialog.submitting}
            onchange={(e) => {
              if (dialog.kind === 'merge') {
                onDialogChange({
                  ...dialog,
                  noFastForward: e.currentTarget.checked,
                  error: null,
                });
              }
            }}
          />
          <span>强制创建合并提交（<code>--no-ff</code>；未勾选时遵循仓库 <code>merge.ff</code> 配置）</span>
        </label>
      {:else if dialog.kind === 'rebase'}
        <p class="branch-op-desc">
          将{currentTargetDesc.prefix} <code class="branch-op-code">{currentTargetDesc.code}</code> 的提交变基至 <code class="branch-op-code">{dialog.entry.shortName}</code> 之上。该操作会重写当前提交历史；如遇冲突将保留现场并交由 Working Copy 状态横幅接管。
        </p>
      {:else}
        {@const currentTargetRef = dialog.targetRef}
        <div class="branch-op-field">
          <label class="branch-op-label" for="branch-op-checkout-select">选择分支或标签</label>
          <select
            id="branch-op-checkout-select"
            class="branch-op-input"
            data-testid="branch-op-checkout-select"
            value={checkoutOptions.some((o) => o.value === currentTargetRef)
              ? currentTargetRef
              : ''}
            disabled={dialog.submitting}
            onchange={(e) => {
              if (dialog.kind === 'checkout' && e.currentTarget.value.length > 0) {
                onDialogChange({
                  ...dialog,
                  targetRef: e.currentTarget.value,
                  error: null,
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
            oninput={(e) => {
              if (dialog.kind === 'checkout') {
                onDialogChange({
                  ...dialog,
                  targetRef: e.currentTarget.value,
                  error: null,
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
          data-testid="branch-op-dialog-error"
          data-error-code={dialog.error.code}
        >
          [{dialog.error.code}] {dialog.error.message}
        </div>
      {/if}

      <footer class="branch-op-dialog-footer">
        <button
          type="button"
          class="branch-op-btn"
          data-testid="branch-op-cancel-btn"
          disabled={dialog.submitting}
          onclick={onClose}
        >
          取消
        </button>
        <button
          type="submit"
          class={[
            'branch-op-btn',
            dialog.kind === 'delete'
              ? 'branch-op-btn-danger'
              : 'branch-op-btn-primary',
          ]}
          data-testid="branch-op-confirm-btn"
          disabled={dialog.submitting ||
            (dialog.kind === 'rename' && !renameValidation.valid) ||
            (dialog.kind === 'delete' && dialog.requiresReconfirmation) ||
            (dialog.kind === 'checkout' && dialog.targetRef.trim().length === 0)}
          aria-busy={dialog.submitting ? 'true' : undefined}
        >
          {#if dialog.submitting}
            执行中…
          {:else if dialog.kind === 'rename'}
            确认重命名
          {:else if dialog.kind === 'delete'}
            {dialog.force ? '强制删除分支' : '删除分支'}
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
    padding: var(--space-3);
  }

  .branch-op-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: rgba(0, 0, 0, 0.42);
    cursor: default;
  }

  .branch-op-dialog {
    position: relative;
    z-index: 1;
    width: 100%;
    max-width: 27.5rem;
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: 0 1rem 2.5rem rgba(0, 0, 0, 0.25);
    overflow: hidden;
  }

  .branch-op-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .branch-op-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .branch-op-dialog-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-3);
  }

  .branch-op-desc {
    margin: 0;
    font-size: var(--font-size-sm);
    color: var(--text-secondary);
    line-height: var(--line-height-base);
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
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--font-size-sm);
    color: var(--text-primary);
    cursor: pointer;
  }

  .branch-op-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-1);
    border-top: var(--space-hairline) solid var(--border-subtle);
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
    background: var(--status-error-bg);
    border-color: var(--status-error-text);
    color: var(--status-error-text);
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

  .error-banner {
    margin: 0;
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }
</style>
