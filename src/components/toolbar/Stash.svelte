<script lang="ts">
  // 工具栏 / 全局 Save Stash 确认对话框（12B.4）：
  // 支持自定义备注 message、includeUntracked、keepIndex 选项；
  // 严格校验输入、取消/Escape 零写入，绑定仓库+会话代次+打开令牌防迟到回包污染，并支持焦点循环与焦点恢复。
  import { onDestroy, untrack } from 'svelte';
  import { normalizeCommandError, type RepoSnapshot } from '$lib/ipc';
  import {
    captureModalPreviousFocus,
    handleModalTabCycle,
    type ModalCapturedFocus,
  } from '../shared/modal-focus-trap';
  import { redactCommandError } from './Activity.redact';
  import { validateStashSaveMessageInput } from '../stash-view/stash-model';
  import type {
    SaveStashInput,
    StashSaveExecutionResult,
  } from '../../app/stash-operations';

  interface StashSaveDialogProps {
    open: boolean;
    snapshot: RepoSnapshot | null;
    /** 当前仓库选择代次（防关仓重开同仓迟到回包误关新弹窗） */
    selectionGeneration?: number;
    /** 弹窗打开令牌 */
    dialogOpenToken?: number;
    isWriteBlocked?: boolean;
    writeBlockedReason?: string | null;
    onClose: () => void;
    onSaveStash: (
      input: SaveStashInput,
    ) => Promise<StashSaveExecutionResult | void>;
  }

  let {
    open,
    snapshot,
    selectionGeneration = 0,
    dialogOpenToken = 0,
    isWriteBlocked = false,
    writeBlockedReason = null,
    onClose,
    onSaveStash,
  }: StashSaveDialogProps = $props();

  let messageDraft = $state<string>('');
  let includeUntracked = $state<boolean>(false);
  let keepIndex = $state<boolean>(false);
  let submitting = $state<boolean>(false);
  let submitError = $state<string | null>(null);
  let dialogEl = $state<HTMLDivElement | null>(null);
  let messageInputEl = $state<HTMLInputElement | null>(null);
  let lastOpenedScope: string | null = null;
  let isMounted = true;
  let submitSeq = 0;
  let previousFocus: ModalCapturedFocus | null = null;

  onDestroy(() => {
    isMounted = false;
    submitSeq += 1;
    previousFocus?.restore();
    previousFocus = null;
  });

  const validation = $derived(validateStashSaveMessageInput(messageDraft));

  const submitDisabled = $derived<boolean>(
    !open ||
      snapshot === null ||
      submitting ||
      isWriteBlocked ||
      !validation.valid,
  );

  // 打开、关闭、切仓、换代次或重开令牌变化时重置草稿并作废旧提交
  $effect(() => {
    const scope = open
      ? `${snapshot?.repoId ?? ''}::${selectionGeneration}::${dialogOpenToken}::open`
      : 'closed';
    if (scope !== lastOpenedScope) {
      const wasOpen =
        lastOpenedScope !== null && lastOpenedScope !== 'closed';
      lastOpenedScope = scope;
      untrack(() => {
        submitSeq += 1;
        submitting = false;
        if (open) {
          if (!wasOpen) {
            previousFocus = captureModalPreviousFocus();
          }
          messageDraft = '';
          includeUntracked = false;
          keepIndex = false;
          submitError = null;
        } else if (wasOpen) {
          previousFocus?.restore();
          previousFocus = null;
        }
      });
    }
  });

  $effect(() => {
    if (open && messageInputEl !== null) {
      untrack(() => {
        messageInputEl?.focus?.();
      });
    }
  });

  function requestSafeClose(): void {
    if (submitting) {
      return;
    }
    onClose();
  }

  $effect(() => {
    if (
      !open ||
      typeof window === 'undefined' ||
      typeof window.addEventListener !== 'function'
    ) {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        requestSafeClose();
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

  async function handleSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (submitDisabled || snapshot === null) {
      return;
    }
    const capturedRepoId = snapshot.repoId;
    const capturedGen = selectionGeneration;
    const capturedOpenToken = dialogOpenToken;
    const capturedSubmitSeq = ++submitSeq;

    const isCurrentSubmission = (): boolean =>
      isMounted &&
      open &&
      snapshot?.repoId === capturedRepoId &&
      selectionGeneration === capturedGen &&
      dialogOpenToken === capturedOpenToken &&
      submitSeq === capturedSubmitSeq;

    submitting = true;
    submitError = null;
    try {
      await onSaveStash({
        repoId: capturedRepoId,
        message: messageDraft.trim().length > 0 ? messageDraft.trim() : null,
        includeUntracked,
        keepIndex,
      });
      if (!isCurrentSubmission()) {
        return;
      }
      submitting = false;
      onClose();
    } catch (err) {
      if (!isCurrentSubmission()) {
        return;
      }
      const safeErr = redactCommandError(normalizeCommandError(err));
      submitError = `[${safeErr.code}] ${safeErr.message}`;
      submitting = false;
    }
  }
</script>

{#if open}
  <div class="stash-save-layer" data-testid="stash-save-dialog-layer">
    <button
      type="button"
      class="stash-save-backdrop"
      tabindex={-1}
      aria-label="关闭保存 Stash 对话框"
      data-testid="stash-save-backdrop"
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
      class="stash-save-dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby="stash-save-dialog-title"
      data-testid="stash-save-dialog"
      data-focus-scope="text_input"
    >
      <header class="stash-save-header">
        <h2 id="stash-save-dialog-title" class="stash-save-title">
          保存工作区改动到 Stash
        </h2>
        <button
          type="button"
          class="stash-save-esc-btn"
          data-testid="stash-save-close-btn"
          aria-label="关闭保存 Stash 对话框"
          disabled={submitting}
          onclick={requestSafeClose}
        >
          Esc
        </button>
      </header>

      <form
        class="stash-save-form"
        data-testid="stash-save-form"
        onsubmit={(e) => void handleSubmit(e)}
      >
        <div class="stash-save-body">
          {#if snapshot !== null}
            <p class="stash-save-context" data-testid="stash-save-context">
              当前分支：<code>{snapshot.headBranch ?? 'Detached HEAD'}</code> · 工作区共 {snapshot.files.length} 项改动
            </p>
          {/if}

          <div class="stash-save-field">
            <label class="stash-save-label" for="stash-save-message-input">
              贮藏备注（可选）
            </label>
            <input
              {@attach (node) => {
                messageInputEl = node;
                return () => {
                  messageInputEl = null;
                };
              }}
              id="stash-save-message-input"
              type="text"
              class={[
                'stash-save-input',
                !validation.valid && 'stash-save-input-invalid',
              ]}
              data-testid="stash-save-message-input"
              placeholder="例如：暂存重构中的登录表单修改"
              value={messageDraft}
              disabled={submitting}
              aria-invalid={!validation.valid ? 'true' : 'false'}
              oninput={(e) => {
                messageDraft = e.currentTarget.value;
                submitError = null;
              }}
            />
            {#if !validation.valid && validation.error}
              <p
                class="stash-save-field-error"
                role="alert"
                data-testid="stash-save-validation-error"
              >
                {validation.error}
              </p>
            {/if}
          </div>

          <label class="stash-save-checkbox" for="stash-save-untracked-checkbox">
            <input
              id="stash-save-untracked-checkbox"
              type="checkbox"
              data-testid="stash-save-include-untracked"
              checked={includeUntracked}
              disabled={submitting}
              onchange={(e) => {
                includeUntracked = e.currentTarget.checked;
                submitError = null;
              }}
            />
            <span>包含未跟踪文件（<code>--include-untracked</code>）</span>
          </label>

          <label class="stash-save-checkbox" for="stash-save-keep-index-checkbox">
            <input
              id="stash-save-keep-index-checkbox"
              type="checkbox"
              data-testid="stash-save-keep-index"
              checked={keepIndex}
              disabled={submitting}
              onchange={(e) => {
                keepIndex = e.currentTarget.checked;
                submitError = null;
              }}
            />
            <span>保留暂存区改动（<code>--keep-index</code>，已暂存内容留在工作区与暂存区）</span>
          </label>

          {#if isWriteBlocked}
            <div
              class="stash-save-warning"
              role="alert"
              data-testid="stash-save-blocked-warning"
            >
              {writeBlockedReason ?? '当前仓库处于写后待恢复状态或正在执行其他操作，暂不可创建 Stash。'}
            </div>
          {/if}

          {#if submitError !== null}
            <div
              class="stash-save-error"
              role="alert"
              data-testid="stash-save-error"
            >
              {submitError}
            </div>
          {/if}
        </div>

        <footer class="stash-save-footer">
          <button
            type="button"
            class="stash-save-btn"
            data-testid="stash-save-cancel-btn"
            disabled={submitting}
            onclick={requestSafeClose}
          >
            取消
          </button>
          <button
            type="submit"
            class="stash-save-btn stash-save-btn-primary"
            data-testid="stash-save-confirm-btn"
            disabled={submitDisabled}
            aria-disabled={submitDisabled ? 'true' : undefined}
            aria-busy={submitting ? 'true' : undefined}
          >
            {submitting ? '正在保存…' : '保存 Stash'}
          </button>
        </footer>
      </form>
    </div>
  </div>
{/if}

<style>
  .stash-save-layer {
    position: fixed;
    inset: 0;
    z-index: 66;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .stash-save-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .stash-save-dialog {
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

  .stash-save-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .stash-save-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .stash-save-esc-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .stash-save-form {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
  }

  .stash-save-body {
    display: flex;
    flex-direction: column;
    gap: var(--branch-dialog-gap);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    overflow-y: auto;
  }

  .stash-save-context {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .stash-save-context code {
    font-family: var(--font-mono);
    color: var(--text-primary);
  }

  .stash-save-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .stash-save-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .stash-save-input {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1-5) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
  }

  .stash-save-input:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .stash-save-input-invalid {
    border-color: var(--status-error-text);
  }

  .stash-save-field-error {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--status-error-text);
  }

  .stash-save-checkbox {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    padding: var(--space-1-5) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    cursor: pointer;
  }

  .stash-save-warning {
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-warning-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-warning-bg);
    color: var(--branch-notice-warning-text);
    font-size: var(--font-size-xs);
  }

  .stash-save-error {
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--branch-notice-error-border);
    border-radius: var(--radius-sm);
    background: var(--branch-notice-error-bg);
    color: var(--branch-notice-error-text);
    font-size: var(--font-size-xs);
    word-break: break-word;
  }

  .stash-save-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
  }

  .stash-save-btn {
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

  .stash-save-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .stash-save-btn:focus-visible,
  .stash-save-esc-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .stash-save-btn:disabled,
  .stash-save-esc-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .stash-save-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }
</style>
