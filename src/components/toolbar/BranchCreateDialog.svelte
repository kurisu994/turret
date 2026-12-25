<script lang="ts">
  // 新建分支模态对话框：分支名与起点客户端校验、自定义引用哨兵分离、跨仓/重开令牌防护、Escape/Enter 交互与焦点捕获恢复
  import { onDestroy, untrack } from 'svelte';
  import type { ActionRuntimeContext } from '$lib/actions';
  import { normalizeCommandError, type CommandError, type RepoSnapshot } from '$lib/ipc';
  import type { BranchOperationResponse } from '$lib/ipc_m11';
  import type { ActionsStore } from '$stores/actions.svelte';
  import { redactCommandError } from './Activity.redact';
  import { captureBranchFocusTarget } from './Branch.helpers';
  import {
    BRANCH_ACTION_IDS,
    CUSTOM_START_POINT_SENTINEL,
    type BranchCreateTriggerPayload,
    type BranchCurrentSummary,
    type BranchDropdownItem,
    type BranchFocusableTarget,
    type BranchNameValidationResult,
    type BranchStartPointKind,
    type BranchStartPointValidationResult,
  } from './Branch.types';
  import {
    resolveInitialStartPointDraft,
    validateBranchName,
    validateBranchStartPoint,
    validateUnbornCheckoutConflict,
  } from './Branch.validation';

  interface BranchCreateDialogProps {
    open: boolean;
    openToken?: number;
    selectionGeneration?: number;
    snapshot: RepoSnapshot | null;
    localBranchItems: readonly BranchDropdownItem[];
    localBranchNames: readonly string[];
    currentSummary: BranchCurrentSummary;
    defaultStartPoint: string | null;
    defaultStartPointKind?: BranchStartPointKind;
    defaultBranchName?: string | null;
    defaultTrackUpstream?: boolean;
    defaultUpstreamLabel?: string | null;
    canCreate: boolean;
    canCreateFromExplicitStartPoint?: boolean;
    runtimeContext: ActionRuntimeContext;
    resolvedActions: ActionsStore;
    originElement: unknown;
    fallbackFocusEl: HTMLButtonElement | null;
    onCreateBranch?: (
      payload: BranchCreateTriggerPayload,
    ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
    onRequestClose: (expectedToken?: number) => void;
    onSubmittingChange: (submitting: boolean) => void;
  }

  let {
    open,
    openToken = 0,
    selectionGeneration = 0,
    snapshot,
    localBranchItems,
    localBranchNames,
    currentSummary,
    defaultStartPoint,
    defaultStartPointKind = 'auto',
    defaultBranchName = null,
    defaultTrackUpstream = false,
    defaultUpstreamLabel = null,
    canCreate,
    canCreateFromExplicitStartPoint = undefined,
    runtimeContext,
    resolvedActions,
    originElement,
    fallbackFocusEl,
    onCreateBranch = undefined,
    onRequestClose,
    onSubmittingChange,
  }: BranchCreateDialogProps = $props();

  let branchNameInput = $state<string>('');
  let branchNameTouched = $state<boolean>(false);
  let startPointSelect = $state<string>('');
  let customStartPoint = $state<string>('');
  let checkoutAfterCreate = $state<boolean>(true);
  let trackUpstreamMode = $state<boolean>(false);
  let trackingUpstreamLabel = $state<string | null>(null);
  let submittingCreate = $state<boolean>(false);
  let submitError = $state<CommandError | null>(null);

  let nameInputEl = $state<HTMLInputElement | null>(null);

  let previousDialogFocus: BranchFocusableTarget | null = null;
  let wasDialogOpen = false;
  let focusRestoredForClose = false;
  let lastInitializedExternalToken = 0;
  let localOpenToken = 0;
  let componentDestroyed = false;

  onDestroy(() => {
    componentDestroyed = true;
    localOpenToken += 1;
    previousDialogFocus = null;
  });

  const nameValidation = $derived<BranchNameValidationResult>(
    validateBranchName(branchNameInput, localBranchNames),
  );

  const effectiveRawStartPoint = $derived<string | null>(
    startPointSelect === CUSTOM_START_POINT_SENTINEL
      ? customStartPoint
      : startPointSelect.length > 0
        ? startPointSelect
        : null,
  );

  const startPointValidation = $derived.by<BranchStartPointValidationResult>(() => {
    if (
      trackUpstreamMode &&
      effectiveRawStartPoint !== null &&
      effectiveRawStartPoint.length > 0 &&
      /^ +$/.test(effectiveRawStartPoint)
    ) {
      return {
        valid: false,
        normalized: null,
        error: '起点引用不能包含空格、Unicode 空白或控制字符。',
      };
    }
    return validateBranchStartPoint(effectiveRawStartPoint);
  });

  // R2-P1-07：Unborn HEAD 下取消检出且分支名与当前未出生 HEAD 同名时，会静默改变 HEAD 状态，须同步拦截
  const unbornCheckoutConflict = $derived<{ valid: boolean; error: string | null }>(
    validateUnbornCheckoutConflict({
      snapshot,
      branchName: branchNameInput,
      checkoutAfterCreate,
    }),
  );

  const showNameError = $derived<boolean>(
    !nameValidation.valid &&
      (branchNameTouched || branchNameInput.length > 0),
  );

  // P2-04：显式指定远端/提交起点（或跟踪模式）时不依赖当前 HEAD 是否已出生
  const effectiveCanCreate = $derived<boolean>(
    trackUpstreamMode || (startPointValidation.valid && startPointValidation.normalized !== null)
      ? (canCreateFromExplicitStartPoint ?? canCreate)
      : canCreate,
  );

  const canSubmitCreate = $derived<boolean>(
    snapshot !== null &&
      !submittingCreate &&
      effectiveCanCreate &&
      nameValidation.valid &&
      startPointValidation.valid &&
      unbornCheckoutConflict.valid &&
      (!trackUpstreamMode || startPointValidation.normalized !== null),
  );

  function setSubmitting(next: boolean): void {
    if (componentDestroyed) {
      return;
    }
    submittingCreate = next;
    onSubmittingChange(next);
  }

  function formatFallbackUpstreamLabel(startPoint: string | null): string | null {
    if (startPoint === null) {
      return null;
    }
    const trimmed = startPoint.trim();
    if (trimmed.length === 0) {
      return null;
    }
    return trimmed.startsWith('refs/remotes/')
      ? trimmed.slice('refs/remotes/'.length)
      : trimmed;
  }

  function initializeDialogDraft(
    prefillStartPoint: string | null,
    prefillStartPointKind: BranchStartPointKind,
    prefillBranchName: string | null,
    prefillTrackUpstream: boolean,
    prefillUpstreamLabel: string | null,
  ): void {
    branchNameInput = prefillBranchName ?? '';
    branchNameTouched = false;
    checkoutAfterCreate = true;
    submitError = null;
    trackUpstreamMode = prefillTrackUpstream === true;
    trackingUpstreamLabel = trackUpstreamMode
      ? (prefillUpstreamLabel?.trim() ||
          formatFallbackUpstreamLabel(prefillStartPoint))
      : null;
    const effectiveKind: BranchStartPointKind = trackUpstreamMode
      ? 'remote_tracking'
      : prefillStartPointKind;
    const initialDraft = resolveInitialStartPointDraft(
      prefillStartPoint,
      localBranchItems,
      effectiveKind,
    );
    startPointSelect = initialDraft.startPointSelect;
    customStartPoint = initialDraft.customStartPoint;
  }

  function restoreDialogFocusOnce(): void {
    if (focusRestoredForClose || componentDestroyed) {
      return;
    }
    focusRestoredForClose = true;
    const captured = previousDialogFocus;
    previousDialogFocus = null;
    if (captured !== null && captured.isAlive()) {
      captured.focus();
      return;
    }
    fallbackFocusEl?.focus();
  }

  function closeDialog(restoreFocus = true, expectedExternalToken?: number): void {
    if (componentDestroyed) {
      return;
    }
    localOpenToken += 1;
    setSubmitting(false);
    submitError = null;
    trackUpstreamMode = false;
    trackingUpstreamLabel = null;
    const tokenToEmit = expectedExternalToken ?? openToken;
    onRequestClose(tokenToEmit > 0 ? tokenToEmit : undefined);
    if (restoreFocus) {
      restoreDialogFocusOnce();
    } else {
      focusRestoredForClose = true;
      previousDialogFocus = null;
    }
  }

  // 监测对话框开关与打开令牌转换：须在聚焦 $effect 之前注册，确保打开时先捕获原焦点并递增会话令牌
  $effect(() => {
    const openNow = open;
    const externalTokenNow = openToken;
    if (openNow && (!wasDialogOpen || (externalTokenNow > 0 && externalTokenNow !== lastInitializedExternalToken))) {
      const openingFresh = !wasDialogOpen;
      wasDialogOpen = true;
      untrack(() => {
        localOpenToken += 1;
        lastInitializedExternalToken = externalTokenNow;
        if (openingFresh) {
          focusRestoredForClose = false;
          if (previousDialogFocus === null) {
            const candidate =
              originElement ??
              (typeof document !== 'undefined' ? document.activeElement : null);
            previousDialogFocus = captureBranchFocusTarget(candidate);
          }
        }
        setSubmitting(false);
        initializeDialogDraft(
          defaultStartPoint,
          defaultStartPointKind,
          defaultBranchName,
          defaultTrackUpstream,
          defaultUpstreamLabel,
        );
      });
    } else if (!openNow && wasDialogOpen) {
      wasDialogOpen = false;
      untrack(() => {
        localOpenToken += 1;
        setSubmitting(false);
        submitError = null;
        trackUpstreamMode = false;
        trackingUpstreamLabel = null;
        restoreDialogFocusOnce();
      });
    }
  });

  // 对话框打开且输入框挂载完成后自动聚焦分支名称输入框
  $effect(() => {
    const el = nameInputEl;
    if (open && el !== null) {
      untrack(() => {
        el.focus();
      });
    }
  });

  // 对话框打开期间兜底监听 Escape 取消关闭
  $effect(() => {
    if (!open || typeof window === 'undefined') {
      return undefined;
    }
    const handleDialogEscape = (event: KeyboardEvent): void => {
      if (event.defaultPrevented) {
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        closeDialog(true);
      }
    };
    window.addEventListener('keydown', handleDialogEscape);
    return () => {
      window.removeEventListener('keydown', handleDialogEscape);
    };
  });

  async function handleCreateSubmit(): Promise<void> {
    branchNameTouched = true;
    if (
      !nameValidation.valid ||
      !startPointValidation.valid ||
      !unbornCheckoutConflict.valid ||
      (trackUpstreamMode && startPointValidation.normalized === null)
    ) {
      return;
    }
    if (snapshot === null || submittingCreate || !effectiveCanCreate) {
      return;
    }

    // P1-05：捕获本次打开与提交所属的实例令牌、仓库 ID 与选择代次，防止切仓或重开后迟到响应误关新对话框
    const capturedLocalToken = localOpenToken;
    const capturedExternalToken = openToken;
    const capturedRepoId = snapshot.repoId;
    const capturedGeneration = selectionGeneration;

    const isSubmitSessionStillActive = (): boolean =>
      !componentDestroyed &&
      open &&
      localOpenToken === capturedLocalToken &&
      openToken === capturedExternalToken &&
      snapshot?.repoId === capturedRepoId &&
      selectionGeneration === capturedGeneration;

    setSubmitting(true);
    submitError = null;

    const payload: BranchCreateTriggerPayload = {
      repoId: snapshot.repoId,
      name: branchNameInput,
      startPoint: startPointValidation.normalized,
      checkoutAfterCreate,
      ...(trackUpstreamMode ? { trackUpstream: true } : {}),
      expectedStateVersion: snapshot.stateVersion,
    };

    try {
      if (onCreateBranch !== undefined) {
        await onCreateBranch(payload);
      } else if (resolvedActions.hasHandler(BRANCH_ACTION_IDS.NEW)) {
        const res = await resolvedActions.dispatchAction(
          BRANCH_ACTION_IDS.NEW,
          runtimeContext,
        );
        if (!isSubmitSessionStillActive()) {
          return;
        }
        if (!res.executed && res.error) {
          submitError = redactCommandError(res.error);
          return;
        }
      }
      if (!isSubmitSessionStillActive()) {
        return;
      }
      closeDialog(true, capturedExternalToken);
    } catch (err) {
      if (!isSubmitSessionStillActive()) {
        return;
      }
      submitError = redactCommandError(normalizeCommandError(err));
    } finally {
      if (isSubmitSessionStillActive()) {
        setSubmitting(false);
      }
    }
  }

  function handleFormSubmit(event: SubmitEvent): void {
    event.preventDefault();
    void handleCreateSubmit();
  }

  function handleDialogFieldKeyDown(event: KeyboardEvent): void {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      closeDialog(true);
      return;
    }
    if (event.key === 'Enter') {
      event.preventDefault();
      void handleCreateSubmit();
    }
  }
</script>

{#if open}
  <div class="branch-dialog-layer" data-testid="new-branch-dialog-layer">
    <button
      type="button"
      class="branch-dialog-backdrop"
      tabindex={-1}
      aria-label="关闭新建分支对话框"
      data-testid="new-branch-dialog-backdrop"
      onclick={() => closeDialog(true)}
    ></button>

    <div
      class="branch-dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby="new-branch-dialog-title"
      data-testid="new-branch-dialog"
      data-focus-scope="text_input"
    >
      <header class="branch-dialog-header">
        <h2 id="new-branch-dialog-title" class="branch-dialog-title">
          {trackUpstreamMode ? '创建本地跟踪分支' : 'New Branch'}
        </h2>
        <button
          type="button"
          class="branch-dialog-close-btn"
          data-testid="new-branch-close-btn"
          aria-label="关闭"
          onclick={() => closeDialog(true)}
        >
          Esc
        </button>
      </header>

      <form
        class="branch-dialog-form"
        data-testid="new-branch-form"
        data-track-upstream={trackUpstreamMode ? 'true' : 'false'}
        onsubmit={handleFormSubmit}
      >
        {#if trackUpstreamMode && trackingUpstreamLabel}
          <div
            class="branch-tracking-hint"
            role="status"
            data-testid="new-branch-track-upstream-hint"
            data-upstream-ref={effectiveRawStartPoint ?? ''}
          >
            <strong class="branch-tracking-hint-title">
              将跟踪上游远端分支：{trackingUpstreamLabel}
            </strong>
            <p class="branch-tracking-hint-desc">
              创建后将自动建立本地分支与该远端分支的 upstream 跟踪关系。
            </p>
          </div>
        {/if}
        <div class="branch-field">
          <label class="branch-field-label" for="new-branch-name-input">
            分支名称
          </label>
          <input
            id="new-branch-name-input"
            type="text"
            class={[
              'branch-text-input',
              showNameError && 'branch-text-input-invalid',
            ]}
            data-testid="new-branch-name-input"
            placeholder="例如 feat/toolbar-sync"
            value={branchNameInput}
            disabled={submittingCreate}
            aria-invalid={showNameError ? 'true' : 'false'}
            aria-describedby={showNameError ? 'new-branch-name-error' : undefined}
            {@attach (node) => {
              nameInputEl = node;
              return () => {
                nameInputEl = null;
              };
            }}
            oninput={(event) => {
              branchNameInput = event.currentTarget.value;
              branchNameTouched = true;
              if (submitError !== null) {
                submitError = null;
              }
            }}
            onkeydown={handleDialogFieldKeyDown}
          />
          {#if showNameError && nameValidation.error}
            <p
              id="new-branch-name-error"
              class="branch-field-error"
              role="alert"
              data-testid="new-branch-name-error"
            >
              {nameValidation.error}
            </p>
          {/if}
        </div>

        <div class="branch-field">
          <label class="branch-field-label" for="new-branch-start-point-select">
            {trackUpstreamMode
              ? '上游远端分支起点'
              : '起点（可选，留空默认当前 HEAD）'}
          </label>
          <select
            id="new-branch-start-point-select"
            class="branch-select-input"
            data-testid="new-branch-start-point-select"
            value={startPointSelect}
            disabled={submittingCreate || trackUpstreamMode}
            onchange={(event) => {
              startPointSelect = event.currentTarget.value;
              if (startPointSelect !== CUSTOM_START_POINT_SENTINEL) {
                customStartPoint = '';
              }
              if (submitError !== null) {
                submitError = null;
              }
            }}
            onkeydown={handleDialogFieldKeyDown}
          >
            <option value="">
              当前 HEAD（{currentSummary.displayLabel}）
            </option>
            {#each localBranchItems as branch (branch.fullName)}
              <option value={branch.fullName}>
                {branch.shortName}{branch.isHead ? ' (HEAD)' : ''}
              </option>
            {/each}
            <option value={CUSTOM_START_POINT_SENTINEL}>
              自定义引用 / 提交 SHA…
            </option>
          </select>

          {#if startPointSelect === CUSTOM_START_POINT_SENTINEL}
            <input
              type="text"
              class={[
                'branch-text-input',
                !startPointValidation.valid && 'branch-text-input-invalid',
              ]}
              data-testid="new-branch-start-point-custom-input"
              aria-label="自定义起点引用或提交 SHA"
              placeholder="输入分支、标签名或提交 SHA（留空则使用当前 HEAD）"
              value={customStartPoint}
              disabled={submittingCreate || trackUpstreamMode}
              oninput={(event) => {
                customStartPoint = event.currentTarget.value;
                if (submitError !== null) {
                  submitError = null;
                }
              }}
              onkeydown={handleDialogFieldKeyDown}
            />
          {/if}

          {#if !startPointValidation.valid && startPointValidation.error}
            <p
              class="branch-field-error"
              role="alert"
              data-testid="new-branch-start-point-error"
            >
              {startPointValidation.error}
            </p>
          {/if}
        </div>

        <label class="branch-checkbox-row" for="new-branch-checkout-checkbox">
          <input
            id="new-branch-checkout-checkbox"
            type="checkbox"
            data-testid="new-branch-checkout-checkbox"
            checked={checkoutAfterCreate}
            disabled={submittingCreate}
            aria-invalid={!unbornCheckoutConflict.valid ? 'true' : 'false'}
            aria-describedby={!unbornCheckoutConflict.valid ? 'new-branch-unborn-checkout-error' : undefined}
            onchange={(event) => {
              checkoutAfterCreate = event.currentTarget.checked;
              if (submitError !== null) {
                submitError = null;
              }
            }}
          />
          <span>创建后立即检出该分支（Checkout after create）</span>
        </label>

        {#if !unbornCheckoutConflict.valid && unbornCheckoutConflict.error}
          <p
            id="new-branch-unborn-checkout-error"
            class="branch-field-error"
            role="alert"
            data-testid="new-branch-unborn-checkout-error"
          >
            {unbornCheckoutConflict.error}
          </p>
        {/if}

        {#if submitError !== null}
          <div
            class="branch-submit-error"
            role="alert"
            data-testid="new-branch-submit-error"
            data-error-code={submitError.code}
          >
            创建分支失败 [{submitError.code}]：{submitError.message}
          </div>
        {/if}

        <footer class="branch-dialog-footer">
          <button
            type="button"
            class="branch-dialog-btn"
            data-testid="new-branch-cancel-btn"
            onclick={() => closeDialog(true)}
          >
            取消
          </button>
          <button
            type="button"
            class="branch-dialog-btn branch-dialog-btn-primary"
            data-testid="new-branch-submit-btn"
            disabled={!canSubmitCreate}
            aria-disabled={!canSubmitCreate ? 'true' : undefined}
            aria-busy={submittingCreate ? 'true' : undefined}
            onclick={() => void handleCreateSubmit()}
          >
            {submittingCreate ? '创建中…' : '创建分支'}
          </button>
        </footer>
      </form>
    </div>
  </div>
{/if}

<style>
  .branch-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 60;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--space-3);
  }

  .branch-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: rgba(0, 0, 0, 0.42);
    cursor: default;
  }

  .branch-dialog {
    position: relative;
    z-index: 1;
    width: 100%;
    max-width: 440px;
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: 0 16px 40px rgba(0, 0, 0, 0.25);
    overflow: hidden;
  }

  .branch-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-2) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .branch-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .branch-dialog-close-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .branch-dialog-close-btn:focus-visible,
  .branch-dialog-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .branch-dialog-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-3);
  }

  .branch-tracking-hint {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    padding: var(--space-2);
    border: var(--space-hairline) solid var(--accent-primary);
    border-radius: var(--radius-sm);
    background: var(--bg-selected);
    color: var(--text-primary);
  }

  .branch-tracking-hint-title {
    font-size: var(--font-size-xs);
    font-weight: 600;
    font-family: var(--font-mono);
  }

  .branch-tracking-hint-desc {
    margin: 0;
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .branch-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .branch-field-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .branch-text-input,
  .branch-select-input {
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

  .branch-text-input:focus,
  .branch-select-input:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .branch-text-input-invalid {
    border-color: var(--status-error-text);
  }

  .branch-field-error {
    margin: 0;
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .branch-checkbox-row {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--font-size-sm);
    color: var(--text-primary);
    cursor: pointer;
  }

  .branch-submit-error {
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .branch-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-1);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .branch-dialog-btn {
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

  .branch-dialog-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .branch-dialog-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .branch-dialog-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .branch-dialog-btn-primary:hover:not(:disabled) {
    opacity: 0.92;
  }
</style>
