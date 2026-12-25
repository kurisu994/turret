<script module lang="ts">
  // 纯逻辑已按职责拆分至同级 .ts 模块，此处保留原具名导出与模块作用域绑定
  import * as __mod_statusBannerTypes from './statusBannerTypes';
  import type {
    OperationExitActionKind,
    StatusBannerTone,
    OperationButtonDescriptor,
    UnbornBannerModel,
    DetachedBannerModel,
    ActiveOperationBannerModel,
    StandaloneConflictBannerModel,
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
  export const getErrorGuidance = __mod_statusBannerModel.getErrorGuidance;
  export const buildStatusBannerModel = __mod_statusBannerModel.buildStatusBannerModel;
  export const createStatusBannerActionCoordinator = __mod_statusBannerActions.createStatusBannerActionCoordinator;
  export type {
    OperationExitActionKind,
    StatusBannerTone,
    OperationButtonDescriptor,
    UnbornBannerModel,
    DetachedBannerModel,
    ActiveOperationBannerModel,
    StandaloneConflictBannerModel,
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
  interface StatusBannerProps {
    /** 当前仓库快照（为 null 时仅在存在错误时渲染错误区） */
    snapshot: RepoSnapshot | null;
    /** 外部传入的最近一次结构化命令错误 */
    lastError?: CommandError | null;
    /** 仓库当前是否处于全局忙碌状态 */
    isBusy?: boolean;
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

  // 操作类型、操作令牌、版本或 HEAD 变化后立即失效旧的重试目标
  $effect(() => {
    coordinator.syncContext(currentOperationContext);
  });

  const effectiveError = $derived<CommandError | null>(
    actionState.actionError ?? lastError,
  );
  const effectiveBusy = $derived<boolean>(
    isBusy || actionState.pendingAction !== null,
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
    if (button.action === 'continue') {
      const handler = onContinueOperation;
      if (!handler) {
        return;
      }
      void coordinator.execute('continue', () => handler(), {
        context: currentOperationContext,
      });
      return;
    }
    if (button.action === 'skip') {
      // 双重守卫：Merging 绝不执行 Skip
      const handler = onSkipOperation;
      if (snapshot?.operationKind === 'Merging' || !handler) {
        return;
      }
      void coordinator.execute('skip', () => handler(), {
        context: currentOperationContext,
      });
      return;
    }
    const abortHandler = onAbortOperation;
    if (!abortHandler) {
      return;
    }
    void coordinator.execute('abort', () => abortHandler(), {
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
    if (actionState.actionError !== null) {
      coordinator.clearError();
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
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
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
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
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

    {#if bannerModel.operation}
      <div
        class={[
          'banner-card',
          bannerModel.operation.hasConflicts ? 'banner-danger' : 'banner-warning',
        ]}
        role="region"
        aria-label={bannerModel.operation.title}
        data-testid="status-banner-operation"
        data-operation-kind={bannerModel.operation.kind}
        data-conflict-count={bannerModel.operation.conflictCount}
      >
        <div class="banner-header">
          <span class="banner-icon" aria-hidden="true">
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <path d="M8 2.2l6 11H2z" />
              <path d="M8 6.2v3.3" />
              <circle cx="8" cy="11.5" r="0.6" fill="currentColor" />
            </svg>
          </span>

          <div class="banner-copy">
            <div class="banner-title-row">
              <strong class="banner-title">{bannerModel.operation.title}</strong>
              {#if bannerModel.operation.progressText}
                <span
                  class="meta-pill"
                  data-testid="status-banner-progress"
                >
                  {bannerModel.operation.progressText}
                </span>
              {/if}
              {#if bannerModel.operation.hasConflicts}
                <span
                  class="meta-pill meta-pill-danger"
                  data-testid="status-banner-conflict-count"
                >
                  {bannerModel.operation.conflictCount} 个冲突文件
                </span>
              {:else}
                <span
                  class="meta-pill meta-pill-ready"
                  data-testid="status-banner-conflicts-resolved"
                >
                  冲突已全部解决
                </span>
              {/if}
            </div>
            <p class="banner-description">
              {#if bannerModel.operation.hasConflicts}
                请先在外部编辑器中解决下列冲突文件并暂存，随后可继续操作；也可按需中止当前流程。
              {:else}
                所有冲突均已解决，你可以继续完成当前流程或中止回退。
              {/if}
            </p>
          </div>

          <div class="banner-actions" role="group" aria-label="进行中操作出口">
            {#each bannerModel.operation.buttons as button (button.action)}
              <button
                type="button"
                class={[
                  'banner-btn',
                  button.action === 'continue' && 'banner-btn-primary',
                  button.action === 'abort' && 'banner-btn-danger',
                ]}
                data-testid={`status-banner-action-${button.action}`}
                data-operation-action={button.action}
                disabled={!button.enabled}
                aria-disabled={!button.enabled ? 'true' : undefined}
                title={button.disabledReason ?? button.label}
                onclick={() => handleOperationButtonClick(button)}
              >
                {#if actionState.pendingAction === button.action}
                  处理中...
                {:else}
                  {button.label}
                {/if}
              </button>
            {/each}
          </div>
        </div>

        {#if bannerModel.operation.conflictedPaths.length > 0}
          <ul
            class="conflict-list"
            data-testid="status-banner-conflict-list"
            aria-label="冲突文件列表"
          >
            {#each bannerModel.operation.conflictedPaths as conflictPath (conflictPath)}
              <li
                class="conflict-item"
                data-testid="status-banner-conflict-item"
                data-conflict-path={conflictPath}
              >
                <span class="conflict-path" title={conflictPath}>{conflictPath}</span>
                <button
                  type="button"
                  class="banner-btn banner-btn-compact"
                  data-testid="status-banner-open-editor"
                  data-editor-path={conflictPath}
                  disabled={!bannerModel.operation.canOpenInEditor}
                  aria-disabled={!bannerModel.operation.canOpenInEditor ? 'true' : undefined}
                  title={bannerModel.operation.openEditorDisabledReason ?? `在外部编辑器中打开 ${conflictPath}`}
                  onclick={() => handleOpenConflictInEditor(conflictPath)}
                >
                  {#if actionState.pendingAction === 'open_editor' && actionState.pendingTargetPath === conflictPath}
                    打开中...
                  {:else}
                    用外部编辑器打开
                  {/if}
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    {/if}

    {#if bannerModel.conflicts}
      <div
        class="banner-card banner-danger"
        role="region"
        aria-label={bannerModel.conflicts.title}
        data-testid="status-banner-conflicts"
        data-conflict-count={bannerModel.conflicts.conflictCount}
      >
        <div class="banner-header">
          <span class="banner-icon" aria-hidden="true">
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <path d="M8 2.2l6 11H2z" />
              <path d="M8 6.2v3.3" />
              <circle cx="8" cy="11.5" r="0.6" fill="currentColor" />
            </svg>
          </span>

          <div class="banner-copy">
            <div class="banner-title-row">
              <strong class="banner-title">{bannerModel.conflicts.title}</strong>
              <span
                class="meta-pill meta-pill-danger"
                data-testid="status-banner-conflict-count"
              >
                {bannerModel.conflicts.conflictCount} 个冲突文件
              </span>
            </div>
            <p class="banner-description">{bannerModel.conflicts.description}</p>
          </div>
        </div>

        {#if bannerModel.conflicts.conflictedPaths.length > 0}
          <ul
            class="conflict-list"
            data-testid="status-banner-conflict-list"
            aria-label="冲突文件列表"
          >
            {#each bannerModel.conflicts.conflictedPaths as conflictPath (conflictPath)}
              <li
                class="conflict-item"
                data-testid="status-banner-conflict-item"
                data-conflict-path={conflictPath}
              >
                <span class="conflict-path" title={conflictPath}>{conflictPath}</span>
                <button
                  type="button"
                  class="banner-btn banner-btn-compact"
                  data-testid="status-banner-open-editor"
                  data-editor-path={conflictPath}
                  disabled={!bannerModel.conflicts.canOpenInEditor}
                  aria-disabled={!bannerModel.conflicts.canOpenInEditor ? 'true' : undefined}
                  title={bannerModel.conflicts.openEditorDisabledReason ?? `在外部编辑器中打开 ${conflictPath}`}
                  onclick={() => handleOpenConflictInEditor(conflictPath)}
                >
                  {#if actionState.pendingAction === 'open_editor' && actionState.pendingTargetPath === conflictPath}
                    打开中...
                  {:else}
                    用外部编辑器打开
                  {/if}
                </button>
              </li>
            {/each}
          </ul>
        {/if}
      </div>
    {/if}

    {#if bannerModel.error}
      <div
        class="banner-card banner-danger"
        role="alert"
        aria-live="assertive"
        data-testid="status-banner-error"
        data-error-code={bannerModel.error.code}
        data-error-retryable={bannerModel.error.retryable ? 'true' : 'false'}
      >
        <div class="banner-header">
          <span class="banner-icon" aria-hidden="true">
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <circle cx="8" cy="8" r="6" />
              <path d="M5.7 5.7l4.6 4.6" />
              <path d="M10.3 5.7l-4.6 4.6" />
            </svg>
          </span>

          <div class="banner-copy">
            <div class="banner-title-row">
              <strong class="banner-title">操作失败</strong>
              <span class="meta-pill meta-pill-danger" data-testid="status-banner-error-code">
                {bannerModel.error.code}
              </span>
              {#if bannerModel.error.latestStateVersion !== null}
                <span class="meta-pill" data-testid="status-banner-error-version">
                  state v{bannerModel.error.latestStateVersion}
                </span>
              {/if}
            </div>
            <p class="banner-description" data-testid="status-banner-error-guidance">
              {bannerModel.error.guidance}
            </p>
            <p class="error-detail" data-testid="status-banner-error-message">
              {bannerModel.error.message}
            </p>
          </div>

          <div class="banner-actions">
            {#if bannerModel.error.retryable}
              <button
                type="button"
                class="banner-btn banner-btn-primary"
                data-testid="status-banner-error-retry"
                disabled={!bannerModel.error.canRetry}
                aria-disabled={!bannerModel.error.canRetry ? 'true' : undefined}
                title={bannerModel.error.retryDisabledReason ?? '重试当前失败操作'}
                onclick={handleRetryClick}
              >
                {#if actionState.pendingAction === 'retry'}
                  重试中...
                {:else}
                  重试
                {/if}
              </button>
            {/if}
            <button
              type="button"
              class="banner-btn banner-btn-compact"
              data-testid="status-banner-error-dismiss"
              onclick={handleDismissErrorClick}
            >
              关闭
            </button>
          </div>
        </div>
      </div>
    {/if}
  </section>
{/if}

<style>
  .status-banner-stack {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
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
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
  }

  .banner-info {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .banner-warning {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--border-strong);
  }

  .banner-danger {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-color: var(--border-strong);
  }

  .banner-header {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
  }

  .banner-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    margin-top: var(--space-half);
    flex-shrink: 0;
  }

  .banner-copy {
    flex: 1;
    min-width: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .banner-title-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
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

  .error-detail {
    margin: 0;
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    word-break: break-word;
    user-select: text;
    -webkit-user-select: text;
  }

  .meta-pill {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .meta-pill-danger {
    background: var(--bg-panel);
    color: var(--status-error-text);
  }

  .meta-pill-ready {
    background: var(--status-success-bg);
    color: var(--status-success-text);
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

  .banner-btn-danger {
    background: var(--bg-panel);
    border-color: var(--status-error-text);
    color: var(--status-error-text);
  }

  .banner-btn-compact {
    padding: var(--space-half) var(--space-2);
  }

  .conflict-list {
    list-style: none;
    margin: 0;
    padding: var(--space-1) 0 0 0;
    border-top: var(--space-hairline) solid var(--border-subtle);
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .conflict-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-half) var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
  }

  .conflict-path {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }
</style>
