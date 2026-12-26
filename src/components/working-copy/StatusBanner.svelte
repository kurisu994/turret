<script module lang="ts">
  // 纯逻辑已按职责拆分至同级 .ts 模块，此处保留原具名导出与模块作用域绑定
  import type {
    OperationExitActionKind,
    StatusBannerTone,
    OperationButtonDescriptor,
    ConflictRecoveryKind,
    ConflictRecoveryStepStatus,
    ConflictRecoveryStep,
    ConflictRecoveryGuide,
    UnbornBannerModel,
    DetachedBannerModel,
    ActiveOperationBannerModel,
    StandaloneConflictBannerModel,
    BannerErrorKind,
    BannerErrorModel,
    StatusBannerHandlerAvailability,
    StatusBannerModel,
    StatusBannerActionKind,
    StatusBannerOperationContext,
    StatusBannerRetryTarget,
    StatusBannerRetryHandlers,
    StatusBannerRetryEligibility,
    StatusBannerExecuteOptions,
    StatusBannerActionState,
    StatusBannerActionResult,
    StatusBannerActionCoordinator,
  } from './statusBannerTypes';
  import * as __mod_statusBannerModel from './statusBannerModel';
  import * as __mod_statusBannerActions from './statusBannerActions';
  import type { CommandError, RepoSnapshot } from '$lib/ipc';
  export const formatShortOid = __mod_statusBannerModel.formatShortOid;
  export const getOperationDisplayTitle = __mod_statusBannerModel.getOperationDisplayTitle;
  export const formatOperationProgress = __mod_statusBannerModel.formatOperationProgress;
  export const collectConflictedPaths = __mod_statusBannerModel.collectConflictedPaths;
  export const buildOperationContextFromSnapshot = __mod_statusBannerModel.buildOperationContextFromSnapshot;
  export const isRetryTargetMatchingContext = __mod_statusBannerModel.isRetryTargetMatchingContext;
  export const evaluateRetryTargetEligibility = __mod_statusBannerModel.evaluateRetryTargetEligibility;
  export const getAllowedOperationButtons = __mod_statusBannerModel.getAllowedOperationButtons;
  export const buildConflictRecoveryGuide = __mod_statusBannerModel.buildConflictRecoveryGuide;
  export const classifyBannerErrorKind = __mod_statusBannerModel.classifyBannerErrorKind;
  export const getErrorGuidance = __mod_statusBannerModel.getErrorGuidance;
  export const buildStatusBannerModel = __mod_statusBannerModel.buildStatusBannerModel;
  export const createStatusBannerActionCoordinator = __mod_statusBannerActions.createStatusBannerActionCoordinator;
  export type {
    OperationExitActionKind,
    StatusBannerTone,
    OperationButtonDescriptor,
    ConflictRecoveryKind,
    ConflictRecoveryStepStatus,
    ConflictRecoveryStep,
    ConflictRecoveryGuide,
    UnbornBannerModel,
    DetachedBannerModel,
    ActiveOperationBannerModel,
    StandaloneConflictBannerModel,
    BannerErrorKind,
    BannerErrorModel,
    StatusBannerHandlerAvailability,
    StatusBannerModel,
    StatusBannerActionKind,
    StatusBannerOperationContext,
    StatusBannerRetryTarget,
    StatusBannerRetryHandlers,
    StatusBannerRetryEligibility,
    StatusBannerExecuteOptions,
    StatusBannerActionState,
    StatusBannerActionResult,
    StatusBannerActionCoordinator,
  };
</script>

<script lang="ts">
  // Working Copy 顶部状态横幅：呈现 Unborn、Detached、进行中操作进度/冲突与结构化错误区
  import { untrack } from 'svelte';
  import { isProtectiveRejectionError } from '../../app/sync-outcome';
  import StatusBannerOperationCards from './StatusBannerOperationCards.svelte';
  import StatusBannerErrorCard from './StatusBannerErrorCard.svelte';

  interface StatusBannerProps {
    /** 当前仓库快照（为 null 时仅在存在错误时渲染错误区） */
    snapshot: RepoSnapshot | null;
    /** 外部传入的最近一次结构化命令错误 */
    lastError?: CommandError | null;
    /** 仓库当前是否处于全局忙碌状态 */
    isBusy?: boolean;
    /** 共享的外部编辑器在途目标路径（由应用壳在 StatusBanner 与 FileList 间同步以阻止跨入口并发重入） */
    pendingEditorPath?: string | null;
    /** 在分离头当前提交处创建分支回调 */
    onCreateBranchAtHead?: (headOid: string) => void | Promise<void>;
    /** 继续进行中操作回调 */
    onContinueOperation?: () => void | Promise<void>;
    /** 跳过当前步骤回调（Merging 下绝不触发） */
    onSkipOperation?: () => void | Promise<void>;
    /** 中止进行中操作回调 */
    onAbortOperation?: () => void | Promise<void>;
    /** 在外部编辑器中打开冲突文件回调 */
    onOpenInEditor?: (repoPath: string) => void | Promise<void>;
    /** 重试可重试错误回调 */
    onRetryError?: (error: CommandError) => void | Promise<void>;
    /** 关闭当前错误展示回调 */
    onDismissError?: () => void;
  }

  let {
    snapshot,
    lastError = null,
    isBusy = false,
    pendingEditorPath = null,
    onCreateBranchAtHead,
    onContinueOperation,
    onSkipOperation,
    onAbortOperation,
    onOpenInEditor,
    onRetryError,
    onDismissError,
  }: StatusBannerProps = $props();

  let actionState = $state<StatusBannerActionState>({
    generation: 1,
    repoId: null,
    pendingAction: null,
    pendingTargetPath: null,
    actionError: null,
    lastFailedAction: null,
    lastFailedTargetPath: null,
    lastFailedContext: null,
    optimisticSuccessDisplayed: false,
  });

  const coordinator = createStatusBannerActionCoordinator((nextState) => {
    actionState = nextState;
  });

  const currentOperationContext = $derived<StatusBannerOperationContext>(
    buildOperationContextFromSnapshot(snapshot),
  );

  // 切仓（含 null -> repoId 与 repoId -> null）后递增代际并清理旧仓异步状态，防止旧回调污染新仓
  $effect(() => {
    const nextRepoId = snapshot?.repoId ?? null;
    coordinator.setRepoId(nextRepoId);
  });

  // 操作类型、操作令牌、版本或 HEAD 变化后立即失效旧的重试目标；
  // 快照恢复为干净态（operationKind === 'None' && conflictCount === 0）时自动清理残留的 RepoConflict 本地动作错误（P1-2）
  $effect(() => {
    const snap = snapshot;
    coordinator.syncContext(currentOperationContext);
    if (
      snap !== null &&
      snap.operationKind === 'None' &&
      snap.conflictCount === 0 &&
      snap.conflictedPaths.length === 0
    ) {
      untrack(() => {
        if (
          actionState.actionError?.code === 'RepoConflict' &&
          !isProtectiveRejectionError(actionState.actionError)
        ) {
          coordinator.clearError();
        }
      });
    }
  });

  const effectivePendingEditorPath = $derived<string | null>(
    pendingEditorPath ??
      (actionState.pendingAction === 'open_editor'
        ? actionState.pendingTargetPath
        : null),
  );
  const effectiveError = $derived<CommandError | null>(
    actionState.actionError ?? lastError,
  );
  const effectiveBusy = $derived<boolean>(
    isBusy ||
      actionState.pendingAction !== null ||
      effectivePendingEditorPath !== null,
  );

  const retryHandlers = $derived<StatusBannerRetryHandlers>({
    onCreateBranchAtHead,
    onContinueOperation,
    onSkipOperation,
    onAbortOperation,
    onOpenInEditor,
    onRetryError,
  });

  const canRetryEffectiveError = $derived.by<boolean>(() => {
    if (effectiveError === null || !effectiveError.retryable || effectiveBusy) {
      return false;
    }
    if (actionState.actionError !== null) {
      return evaluateRetryTargetEligibility(
        actionState.lastFailedContext,
        snapshot,
        currentOperationContext,
        effectiveBusy,
        retryHandlers,
      ).allowed;
    }
    return Boolean(onRetryError);
  });

  const handlerAvailability = $derived<StatusBannerHandlerAvailability>({
    canCreateBranchAtHead: Boolean(onCreateBranchAtHead),
    canContinueOperation: Boolean(onContinueOperation),
    canSkipOperation: Boolean(onSkipOperation),
    canAbortOperation: Boolean(onAbortOperation),
    canOpenInEditor: Boolean(onOpenInEditor),
    canRetryError: canRetryEffectiveError,
  });

  const bannerModel = $derived<StatusBannerModel>(
    buildStatusBannerModel(
      snapshot,
      effectiveError,
      effectiveBusy,
      handlerAvailability,
    ),
  );

  function ensureCoordinatorRepoSynced(): void {
    const nextRepoId = snapshot?.repoId ?? null;
    if (coordinator.getRepoId() !== nextRepoId) {
      coordinator.setRepoId(nextRepoId);
    }
  }

  function handleCreateBranchClick(): void {
    const oid = bannerModel.detached?.fullOid;
    const handler = onCreateBranchAtHead;
    if (!bannerModel.detached?.canCreateBranch || !oid || !handler) {
      return;
    }
    ensureCoordinatorRepoSynced();
    void coordinator.execute('create_branch', () => handler(oid), {
      context: currentOperationContext,
    });
  }

  function handleOperationButtonClick(button: OperationButtonDescriptor): void {
    if (!button.enabled) {
      return;
    }
    ensureCoordinatorRepoSynced();
    // 双重守卫：Merging 绝不执行 Skip
    if (button.action === 'skip' && snapshot?.operationKind === 'Merging') {
      return;
    }
    const handler =
      button.action === 'continue'
        ? onContinueOperation
        : button.action === 'skip'
          ? onSkipOperation
          : onAbortOperation;
    if (!handler) {
      return;
    }
    void coordinator.execute(button.action, () => handler(), {
      context: currentOperationContext,
    });
  }

  function handleOpenConflictInEditor(conflictPath: string): void {
    const handler = onOpenInEditor;
    if (effectiveBusy || !handler) {
      return;
    }
    ensureCoordinatorRepoSynced();
    void coordinator.execute('open_editor', () => handler(conflictPath), {
      targetPath: conflictPath,
      context: currentOperationContext,
    });
  }

  function handleRetryClick(): void {
    if (!canRetryEffectiveError || effectiveError === null) {
      return;
    }
    ensureCoordinatorRepoSynced();

    if (actionState.actionError !== null) {
      void coordinator.retry(snapshot, retryHandlers, {
        context: currentOperationContext,
        isBusy: effectiveBusy,
      });
      return;
    }

    const retryHandler = onRetryError;
    if (retryHandler) {
      const targetErr = effectiveError;
      void coordinator.execute('retry', () => retryHandler(targetErr), {
        context: currentOperationContext,
      });
    }
  }

  function handleDismissErrorClick(): void {
    const currentActionError = actionState.actionError;
    if (currentActionError !== null) {
      coordinator.clearError();
      // 若外部 lastError 与刚关闭的本地 actionError 属于同一错误，同步通知外部一并清理，防止同一错误卡片需连点两次关闭
      if (
        lastError !== null &&
        lastError.code === currentActionError.code &&
        lastError.message === currentActionError.message &&
        (lastError.operationId ?? null) === (currentActionError.operationId ?? null)
      ) {
        onDismissError?.();
      }
      return;
    }
    onDismissError?.();
  }
</script>

{#if bannerModel.hasVisibleBanner}
  <section
    class="status-banner-stack"
    data-testid="working-copy-status-banner"
    data-primary-tone={bannerModel.primaryTone ?? undefined}
    data-pending-action={actionState.pendingAction ?? undefined}
    aria-label="仓库状态横幅"
  >
    {#if bannerModel.unborn}
      <div
        class="banner-card banner-info"
        role="status"
        data-testid="status-banner-unborn"
        data-head-kind="Unborn"
      >
        <div class="banner-header">
          <span class="banner-icon" aria-hidden="true">
            <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
              <circle cx="8" cy="8" r="6" />
              <path d="M8 7v4" />
              <circle cx="8" cy="4.7" r="0.6" fill="currentColor" />
            </svg>
          </span>
          <div class="banner-copy">
            <strong class="banner-title">{bannerModel.unborn.headline}</strong>
            <p class="banner-description">{bannerModel.unborn.description}</p>
          </div>
        </div>
      </div>
    {/if}

    {#if bannerModel.detached}
      <div
        class="banner-card banner-warning"
        role="status"
        data-testid="status-banner-detached"
        data-head-kind="Detached"
        data-head-oid={bannerModel.detached.shortOid ?? ''}
      >
        <div class="banner-header">
          <span class="banner-icon" aria-hidden="true">
            <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round">
              <circle cx="5" cy="4" r="1.6" />
              <circle cx="11" cy="12" r="1.6" />
              <path d="M5 5.6v2.2c0 1.4 1.1 2.2 2.5 2.2h1.9" />
            </svg>
          </span>
          <div class="banner-copy">
            <strong class="banner-title">{bannerModel.detached.headline}</strong>
            <p class="banner-description">{bannerModel.detached.description}</p>
          </div>
          <div class="banner-actions">
            <button
              type="button"
              class="banner-btn banner-btn-primary"
              data-testid="status-banner-create-branch"
              disabled={!bannerModel.detached.canCreateBranch}
              aria-disabled={!bannerModel.detached.canCreateBranch ? 'true' : undefined}
              title={bannerModel.detached.createBranchDisabledReason ?? '基于当前分离头提交创建本地分支'}
              onclick={handleCreateBranchClick}
            >
              {#if actionState.pendingAction === 'create_branch'}
                正在创建分支...
              {:else}
                在此创建分支
              {/if}
            </button>
          </div>
        </div>
      </div>
    {/if}

    <StatusBannerOperationCards
      operation={bannerModel.operation}
      conflicts={bannerModel.conflicts}
      pendingAction={actionState.pendingAction}
      pendingTargetPath={actionState.pendingTargetPath}
      pendingEditorPath={effectivePendingEditorPath}
      onOperationButtonClick={handleOperationButtonClick}
      onOpenConflictInEditor={handleOpenConflictInEditor}
    />

    {#if bannerModel.error}
      <StatusBannerErrorCard
        error={bannerModel.error}
        pendingAction={actionState.pendingAction}
        onRetryClick={handleRetryClick}
        onDismissClick={handleDismissErrorClick}
      />
    {/if}
  </section>
{/if}

<style>
  .status-banner-stack {
    display: flex;
    flex-direction: column;
    gap: var(--branch-recovery-gap);
    max-height: var(--branch-recovery-max-height);
    overflow-y: auto;
    overscroll-behavior: contain;
    padding: var(--branch-recovery-pad-y) var(--branch-recovery-pad-x);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: none;
    -webkit-user-select: none;
  }

  .banner-card {
    flex-shrink: 0;
    display: flex;
    flex-direction: column;
    gap: var(--branch-recovery-gap);
    padding: var(--branch-recovery-pad-y) var(--branch-recovery-pad-x);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
  }

  .banner-info {
    background: var(--branch-notice-info-bg);
    border-color: var(--branch-notice-info-border);
    color: var(--branch-notice-info-text);
  }

  .banner-warning {
    background: var(--branch-notice-warning-bg);
    color: var(--branch-notice-warning-text);
    border-color: var(--branch-notice-warning-border);
  }

  .banner-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }

  .banner-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
  }

  .banner-copy {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .banner-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .banner-description {
    margin: 0;
    font-size: var(--font-size-xs);
    opacity: 0.9;
  }

  .banner-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .banner-btn {
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .banner-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .banner-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .banner-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .banner-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .banner-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }
</style>
