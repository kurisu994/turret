<script lang="ts">
  // 新建分支模态对话框外壳：负责结构化摘要装配、跨仓/重开令牌防护、取消保活提交编排、Escape/Enter 交互与焦点捕获恢复
  import { onDestroy, untrack } from 'svelte';
  import type { ActionRuntimeContext } from '$lib/actions';
  import { normalizeCommandError, type CommandError, type RepoSnapshot } from '$lib/ipc';
  import type { BranchOperationResponse } from '$lib/ipc_m11';
  import type { ActionsStore } from '$stores/actions.svelte';
  import BranchOpSummaryCard from '../../app/BranchOpSummaryCard.svelte';
  import {
    buildBranchCreateSummary,
    type BranchOpStructuredSummary,
  } from '../../app/branch-dialog-summary';
  import {
    classifyBranchCommandError,
    type ShellNoticePayload,
  } from '../../app/branch-operation-feedback';
  import { handleModalTabCycle } from '../shared/modal-focus-trap';
  import { redactCommandError } from './Activity.redact';
  import {
    BRANCH_ACTION_IDS,
    CUSTOM_START_POINT_SENTINEL,
    type BranchCreateTriggerPayload,
    type BranchCurrentSummary,
    type BranchDropdownItem,
    type BranchStartPointKind,
  } from './Branch.types';
  import BranchCreateFormFields from './BranchCreateFormFields.svelte';
  import {
    buildCreateDialogInitialDraft,
    createBranchCreateDialogSession,
    evaluateBranchCreateDialogValidation,
    type BranchCreateDialogValidationState,
  } from './branchCreateDialogModel';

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
  let dialogEl = $state<HTMLDivElement | null>(null);
  let nameInputEl = $state<HTMLInputElement | null>(null);

  const session = createBranchCreateDialogSession();

  onDestroy(() => {
    session.destroy();
  });

  const validation = $derived<BranchCreateDialogValidationState>(
    evaluateBranchCreateDialogValidation({
      snapshot,
      localBranchNames,
      branchNameInput,
      branchNameTouched,
      startPointSelect,
      customStartPoint,
      defaultStartPoint,
      defaultStartPointKind,
      checkoutAfterCreate,
      trackUpstreamMode,
      submittingCreate,
      canCreate,
      canCreateFromExplicitStartPoint,
    }),
  );

  // UI-6：结构化新建分支确认摘要（起点/新建分支/策略/风险，覆盖远端跟踪、分离头与 Unborn）
  const createSummary = $derived<BranchOpStructuredSummary>(
    buildBranchCreateSummary({
      snapshot,
      currentSummary,
      branchName: branchNameInput,
      startPointSelect,
      customStartPoint,
      startPointKind: validation.effectiveStartPointKind,
      trackUpstream: trackUpstreamMode,
      trackingUpstreamLabel,
      checkoutAfterCreate,
      localBranchItems,
      unbornCheckoutConflictError: validation.unbornCheckoutConflict.valid
        ? null
        : validation.unbornCheckoutConflict.error,
    }),
  );

  const submitErrorFeedback = $derived<ShellNoticePayload | null>(
    submitError !== null ? classifyBranchCommandError('create', submitError) : null,
  );

  function setSubmitting(next: boolean): void {
    if (session.isDestroyed()) {
      return;
    }
    submittingCreate = next;
    onSubmittingChange(next);
  }

  function resetDialogDraftFromProps(): void {
    const draft = buildCreateDialogInitialDraft({
      prefillStartPoint: defaultStartPoint,
      prefillStartPointKind: defaultStartPointKind,
      prefillBranchName: defaultBranchName,
      prefillTrackUpstream: defaultTrackUpstream,
      prefillUpstreamLabel: defaultUpstreamLabel,
      localBranchItems,
    });
    branchNameInput = draft.branchNameInput;
    branchNameTouched = draft.branchNameTouched;
    checkoutAfterCreate = draft.checkoutAfterCreate;
    submitError = null;
    trackUpstreamMode = draft.trackUpstreamMode;
    trackingUpstreamLabel = draft.trackingUpstreamLabel;
    startPointSelect = draft.startPointSelect;
    customStartPoint = draft.customStartPoint;
  }

  function closeDialog(restoreFocus = true, expectedExternalToken?: number): void {
    if (session.isDestroyed()) {
      return;
    }
    session.bumpLocalToken();
    setSubmitting(false);
    submitError = null;
    trackUpstreamMode = false;
    trackingUpstreamLabel = null;
    const tokenToEmit = expectedExternalToken ?? openToken;
    onRequestClose(tokenToEmit > 0 ? tokenToEmit : undefined);
    if (restoreFocus) {
      session.restoreFocusOnce(fallbackFocusEl);
    } else {
      session.suppressFocusRestore();
    }
  }

  // 监测对话框开关与打开令牌转换：须在聚焦 $effect 之前注册，确保打开时先捕获原焦点并递增会话令牌
  $effect(() => {
    const openNow = open;
    const externalTokenNow = openToken;
    if (session.shouldInitializeOpen(openNow, externalTokenNow)) {
      untrack(() => {
        session.markOpened(externalTokenNow, originElement);
        setSubmitting(false);
        resetDialogDraftFromProps();
      });
    } else if (session.shouldHandleClose(openNow)) {
      untrack(() => {
        session.markClosed();
        setSubmitting(false);
        submitError = null;
        trackUpstreamMode = false;
        trackingUpstreamLabel = null;
        session.restoreFocusOnce(fallbackFocusEl);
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

  // 对话框打开期间统一监听 Tab/Shift+Tab 双向焦点循环与 Escape 取消关闭（提交在途时仍锁定焦点循环并阻止误关，W3B-R2-P1-01）
  $effect(() => {
    if (
      !open ||
      typeof window === 'undefined' ||
      typeof window.addEventListener !== 'function'
    ) {
      return undefined;
    }
    const handleDialogKeyDown = (event: KeyboardEvent): void => {
      if (event.defaultPrevented) {
        return;
      }
      if (event.key === 'Tab') {
        handleModalTabCycle(event, dialogEl);
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        if (!submittingCreate) {
          closeDialog(true);
        }
      }
    };
    window.addEventListener('keydown', handleDialogKeyDown, true);
    return () => {
      window.removeEventListener('keydown', handleDialogKeyDown, true);
    };
  });

  async function handleCreateSubmit(): Promise<void> {
    branchNameTouched = true;
    if (
      !validation.nameValidation.valid ||
      !validation.startPointValidation.valid ||
      !validation.unbornCheckoutConflict.valid ||
      (trackUpstreamMode && validation.startPointValidation.normalized === null)
    ) {
      return;
    }
    if (snapshot === null || submittingCreate || !validation.effectiveCanCreate) {
      return;
    }

    // P1-05：捕获本次打开与提交所属的实例令牌、仓库 ID 与选择代次，防止切仓或重开后迟到响应误关新对话框
    const capturedToken = session.captureSubmitToken({
      externalToken: openToken,
      repoId: snapshot.repoId,
      generation: selectionGeneration,
    });
    const isSubmitSessionStillActive = (): boolean =>
      session.isSubmitActive(capturedToken, {
        open,
        externalToken: openToken,
        repoId: snapshot?.repoId ?? null,
        generation: selectionGeneration,
      });

    setSubmitting(true);
    submitError = null;

    const payload: BranchCreateTriggerPayload = {
      repoId: snapshot.repoId,
      name: branchNameInput,
      startPoint: validation.startPointValidation.normalized,
      checkoutAfterCreate,
      ...(trackUpstreamMode ? { trackUpstream: true } : {}),
      expectedStateVersion: snapshot.stateVersion,
    };

    try {
      if (onCreateBranch !== undefined) {
        const result = await onCreateBranch(payload);
        // P2-1：并发忙碌跳过或后端取消返回 null 时保留弹窗与用户输入（partialOutcome 已由内部主动关闭）
        if (result === null) {
          return;
        }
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
      closeDialog(true, capturedToken.externalToken);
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
      if (!submittingCreate) {
        closeDialog(true);
      }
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
      disabled={submittingCreate}
      onclick={() => {
        if (!submittingCreate) {
          closeDialog(true);
        }
      }}
    ></button>

    <div
      {@attach (node) => {
        dialogEl = node;
        return () => {
          dialogEl = null;
        };
      }}
      class="branch-dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby="new-branch-dialog-title"
      aria-describedby="new-branch-dialog-summary"
      data-testid="new-branch-dialog"
      data-risk-level={createSummary.riskLevel}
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
          disabled={submittingCreate}
          aria-disabled={submittingCreate ? 'true' : undefined}
          onclick={() => {
            if (!submittingCreate) {
              closeDialog(true);
            }
          }}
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
        <div class="branch-dialog-body">
          <BranchOpSummaryCard
            summary={createSummary}
            testIdPrefix="new-branch-summary"
            containerId="new-branch-dialog-summary"
          />

          <BranchCreateFormFields
            {currentSummary}
            {localBranchItems}
            {branchNameInput}
            {startPointSelect}
            {customStartPoint}
            {checkoutAfterCreate}
            {trackUpstreamMode}
            {trackingUpstreamLabel}
            {submittingCreate}
            {validation}
            {submitError}
            {submitErrorFeedback}
            onNameInputReady={(el) => {
              nameInputEl = el;
            }}
            onBranchNameInput={(nextName) => {
              branchNameInput = nextName;
              branchNameTouched = true;
              if (submitError !== null) {
                submitError = null;
              }
            }}
            onStartPointSelectChange={(nextSelect) => {
              startPointSelect = nextSelect;
              if (startPointSelect !== CUSTOM_START_POINT_SENTINEL) {
                customStartPoint = '';
              }
              if (submitError !== null) {
                submitError = null;
              }
            }}
            onCustomStartPointInput={(nextCustom) => {
              customStartPoint = nextCustom;
              if (submitError !== null) {
                submitError = null;
              }
            }}
            onCheckoutAfterCreateChange={(checked) => {
              checkoutAfterCreate = checked;
              if (submitError !== null) {
                submitError = null;
              }
            }}
            onFieldKeyDown={handleDialogFieldKeyDown}
          />
        </div>

        <footer class="branch-dialog-footer">
          <button
            type="button"
            class="branch-dialog-btn"
            data-testid="new-branch-cancel-btn"
            disabled={submittingCreate}
            aria-disabled={submittingCreate ? 'true' : undefined}
            onclick={() => {
              if (!submittingCreate) {
                closeDialog(true);
              }
            }}
          >
            取消
          </button>
          <button
            type="button"
            class="branch-dialog-btn branch-dialog-btn-primary"
            data-testid="new-branch-submit-btn"
            disabled={!validation.canSubmitCreate}
            aria-disabled={!validation.canSubmitCreate ? 'true' : undefined}
            aria-busy={submittingCreate ? 'true' : undefined}
            onclick={() => void handleCreateSubmit()}
          >
            {submittingCreate ? '创建中…' : trackUpstreamMode ? '创建跟踪分支' : '创建分支'}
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
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .branch-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .branch-dialog {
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

  .branch-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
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

  .branch-dialog-close-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .branch-dialog-close-btn:focus-visible,
  .branch-dialog-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .branch-dialog-form {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  .branch-dialog-body {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: var(--branch-dialog-gap);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .branch-dialog-footer {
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
