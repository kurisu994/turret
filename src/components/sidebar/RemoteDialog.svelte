<script lang="ts">
  // 远端管理统一模态对话框（12D.3）：
  // - 承接焦点陷阱、表单状态机、并发防重入、多步失败回滚与 rollbackError 展示；
  // - 五种模式的具体表单体由 RemoteDialogBody.svelte 承载。
  import { onDestroy, untrack } from 'svelte';
  import { normalizeCommandError, type RemoteEntry } from '$lib/ipc';
  import {
    formatRemoteOperationFailure,
    isRemotePruneTimeoutFailure,
    isRemotePruneTimeoutOrUncertainFailure,
    type AddRemoteInput,
    type DeleteRemoteInput,
    type PruneRemoteInput,
    type RemoteErrorInspection,
    type RemoteMutationExecutionResult,
    type RemotePruneExecutionResult,
    type RenameRemoteInput,
    type SetRemoteUrlInput,
  } from '../../app/remote-operations';
  import { redactCommandError } from '../toolbar/Activity.redact';
  import {
    captureModalPreviousFocus,
    handleModalTabCycle,
  } from '../shared/modal-focus-trap';
  import RemoteDialogBody from './RemoteDialogBody.svelte';
  import {
    resolveExplicitPushUrlEntries,
    resolveFetchUrlEntries,
    validateRemoteAddDraft,
    validateRemoteEditDraft,
    validateRemoteRenameDraft,
    type RemoteDialogRequest,
  } from './remotes-model';

  interface RemoteDialogProps {
    request: RemoteDialogRequest;
    existingRemotes?: readonly RemoteEntry[];
    repoId?: string | null;
    selectionGeneration?: number;
    dialogOpenToken?: number;
    externalBusy?: boolean;
    needsRecovery?: boolean;
    recoveryReason?: string | null;
    pruneRunning?: boolean;
    pruneCancelling?: boolean;
    pruneProgressMessage?: string | null;
    pruneAuthWaiting?: boolean;
    pruneAuthPromptHint?: string | null;
    onAddRemote?: (input: AddRemoteInput) => Promise<RemoteMutationExecutionResult>;
    onSetRemoteUrl?: (
      input: SetRemoteUrlInput,
    ) => Promise<RemoteMutationExecutionResult>;
    onRenameRemote?: (
      input: RenameRemoteInput,
    ) => Promise<RemoteMutationExecutionResult>;
    onDeleteRemote?: (
      input: DeleteRemoteInput,
    ) => Promise<RemoteMutationExecutionResult>;
    onPruneRemote?: (
      input: PruneRemoteInput,
    ) => Promise<RemotePruneExecutionResult>;
    onCancelPrune?: () => void | Promise<void>;
    onClose: () => void;
  }

  let {
    request,
    existingRemotes = [],
    repoId = null,
    selectionGeneration = 0,
    dialogOpenToken = 0,
    externalBusy = false,
    needsRecovery = false,
    recoveryReason = null,
    pruneRunning = false,
    pruneCancelling = false,
    pruneProgressMessage = null,
    pruneAuthWaiting = false,
    pruneAuthPromptHint = null,
    onAddRemote = undefined,
    onSetRemoteUrl = undefined,
    onRenameRemote = undefined,
    onDeleteRemote = undefined,
    onPruneRemote = undefined,
    onCancelPrune = undefined,
    onClose,
  }: RemoteDialogProps = $props();

  let dialogEl = $state<HTMLFormElement | null>(null);
  let primaryInputEl = $state<HTMLInputElement | null>(null);
  let cancelBtnEl = $state<HTMLButtonElement | null>(null);

  let addName = $state<string>('');
  let addFetchUrl = $state<string>('');
  let addPushUrl = $state<string>('');

  let selectedFetchEntryId = $state<string | null>(null);
  let editFetchUrl = $state<string>('');
  let selectedPushEntryId = $state<string | null>(null);
  let editPushUrl = $state<string>('');
  let resetPushToInherited = $state<boolean>(false);

  let renameNewName = $state<string>('');

  let submitting = $state<boolean>(false);
  let writeCompletedRefreshFailed = $state<boolean>(false);
  let pruneRecoveryLocked = $state<boolean>(false);
  let errorTitle = $state<string | null>(null);
  let errorMessage = $state<string | null>(null);
  let errorNextStep = $state<string | null>(null);
  let errorInspection = $state<RemoteErrorInspection | null>(null);
  let partialNotice = $state<string | null>(null);
  let pruneResult = $state<RemotePruneExecutionResult | null>(null);

  let isMounted = true;
  let submitSeq = 0;
  let prevNeedsRecoveryProp = false;

  const previousFocus = captureModalPreviousFocus();
  onDestroy(() => {
    isMounted = false;
    submitSeq += 1;
    previousFocus?.restore();
  });

  const targetRemote = $derived<RemoteEntry | null>(
    request.mode === 'add' ? null : request.remote,
  );
  const existingNames = $derived<readonly string[]>(
    existingRemotes.map((item) => item.name),
  );
  const fetchEntries = $derived(
    targetRemote !== null ? resolveFetchUrlEntries(targetRemote) : [],
  );
  const explicitPushEntries = $derived(
    targetRemote !== null ? resolveExplicitPushUrlEntries(targetRemote) : [],
  );

  const selectedFetchEntry = $derived(
    selectedFetchEntryId !== null
      ? (fetchEntries.find((e) => e.entryId === selectedFetchEntryId) ??
        fetchEntries[0] ??
        null)
      : (fetchEntries[0] ?? null),
  );
  const selectedPushEntry = $derived(
    selectedPushEntryId !== null
      ? (explicitPushEntries.find((e) => e.entryId === selectedPushEntryId) ??
        explicitPushEntries[0] ??
        null)
      : (explicitPushEntries[0] ?? null),
  );

  const isEffectiveBusy = $derived<boolean>(
    submitting || (request.mode === 'prune' && pruneRunning),
  );
  const isBlocked = $derived<boolean>(
    isEffectiveBusy ||
      needsRecovery ||
      writeCompletedRefreshFailed ||
      pruneRecoveryLocked ||
      (externalBusy && !isEffectiveBusy),
  );

  const addValidation = $derived(
    validateRemoteAddDraft({
      name: addName,
      fetchUrl: addFetchUrl,
      pushUrl: addPushUrl,
      existingNames,
    }),
  );
  const editValidation = $derived(
    targetRemote !== null
      ? validateRemoteEditDraft({
          remote: targetRemote,
          selectedFetchEntryId: selectedFetchEntry?.entryId ?? null,
          fetchUrlInput: editFetchUrl,
          selectedPushEntryId: selectedPushEntry?.entryId ?? null,
          pushUrlInput: editPushUrl,
          resetPushUrlToInherited: resetPushToInherited,
        })
      : null,
  );
  const renameValidation = $derived(
    targetRemote !== null
      ? validateRemoteRenameDraft({
          oldName: targetRemote.name,
          newName: renameNewName,
          existingNames,
        })
      : null,
  );

  const canSubmit = $derived.by<boolean>(() => {
    if (isBlocked) {
      return false;
    }
    switch (request.mode) {
      case 'add':
        return addValidation.ok && onAddRemote !== undefined;
      case 'edit':
        return (editValidation?.ok ?? false) && onSetRemoteUrl !== undefined;
      case 'rename':
        return (renameValidation?.ok ?? false) && onRenameRemote !== undefined;
      case 'delete':
        return targetRemote !== null && onDeleteRemote !== undefined;
      case 'prune':
        return targetRemote !== null && onPruneRemote !== undefined;
    }
  });

  const dialogTitle = $derived.by<string>(() => {
    switch (request.mode) {
      case 'add':
        return '添加远端仓库';
      case 'edit':
        return `编辑远端地址：${request.remote.name}`;
      case 'rename':
        return `重命名远端：${request.remote.name}`;
      case 'delete':
        return `删除远端：${request.remote.name}`;
      case 'prune':
        return `清理失效追踪分支 (Prune)：${request.remote.name}`;
    }
  });

  // 打开请求、仓库或代次切换时初始化表单并递增 submitSeq 作废旧提交
  let lastInitKey = '';
  $effect(() => {
    const remoteKey =
      request.mode === 'add'
        ? ''
        : `${request.remote.name}:${request.remote.configFingerprint}`;
    const initKey = `${repoId ?? ''}::${selectionGeneration}::${dialogOpenToken}::${request.mode}::${remoteKey}`;
    if (initKey === lastInitKey) {
      return;
    }
    lastInitKey = initKey;
    untrack(() => {
      submitSeq += 1;
      submitting = false;
      writeCompletedRefreshFailed = false;
      pruneRecoveryLocked = false;
      errorTitle = null;
      errorMessage = null;
      errorNextStep = null;
      errorInspection = null;
      partialNotice = null;
      pruneResult = null;

      if (request.mode === 'add') {
        addName = '';
        addFetchUrl = '';
        addPushUrl = '';
      } else if (request.mode === 'edit') {
        const fEntries = resolveFetchUrlEntries(request.remote);
        const pEntries = resolveExplicitPushUrlEntries(request.remote);
        selectedFetchEntryId = fEntries[0]?.entryId ?? null;
        editFetchUrl = fEntries[0]?.displayUrl ?? '';
        selectedPushEntryId = pEntries[0]?.entryId ?? null;
        editPushUrl = pEntries[0]?.displayUrl ?? '';
        resetPushToInherited = false;
      } else if (request.mode === 'rename') {
        renameNewName = request.remote.name;
      }
    });
  });

  // 外部明确完成恢复解锁（needsRecovery 由 true 降回 false）时解除组件局部 Prune 恢复保护锁
  $effect(() => {
    const current = needsRecovery;
    if (prevNeedsRecoveryProp && !current && pruneRecoveryLocked) {
      untrack(() => {
        pruneRecoveryLocked = false;
      });
    }
    prevNeedsRecoveryProp = current;
  });

  $effect(() => {
    const focusTarget =
      request.mode === 'delete' || request.mode === 'prune'
        ? cancelBtnEl
        : (primaryInputEl ?? cancelBtnEl);
    if (focusTarget !== null) {
      untrack(() => {
        focusTarget.focus?.();
      });
    }
  });

  function requestClose(): void {
    if (isEffectiveBusy) {
      return;
    }
    onClose();
  }

  $effect(() => {
    if (
      typeof window === 'undefined' ||
      typeof window.addEventListener !== 'function'
    ) {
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

  function handleSelectFetchSlot(entryId: string): void {
    selectedFetchEntryId = entryId;
    const matched = fetchEntries.find((item) => item.entryId === entryId);
    editFetchUrl = matched?.displayUrl ?? '';
  }

  function handleSelectPushSlot(entryId: string): void {
    selectedPushEntryId = entryId;
    const matched = explicitPushEntries.find((item) => item.entryId === entryId);
    editPushUrl = matched?.displayUrl ?? '';
  }

  async function handleSubmit(event?: Event): Promise<void> {
    event?.preventDefault();
    if (!canSubmit) {
      return;
    }

    const capturedRepoId = repoId;
    const capturedGen = selectionGeneration;
    const capturedToken = dialogOpenToken;
    const capturedSeq = ++submitSeq;
    const isStillCurrent = (): boolean =>
      isMounted &&
      repoId === capturedRepoId &&
      selectionGeneration === capturedGen &&
      dialogOpenToken === capturedToken &&
      submitSeq === capturedSeq;

    submitting = true;
    errorTitle = null;
    errorMessage = null;
    errorNextStep = null;
    errorInspection = null;
    partialNotice = null;

    try {
      if (request.mode === 'add' && onAddRemote !== undefined) {
        const res = await onAddRemote({
          repoId: capturedRepoId ?? undefined,
          name: addName,
          fetchUrl: addFetchUrl,
          pushUrl: addPushUrl.length > 0 ? addPushUrl : null,
        });
        if (!isStillCurrent()) {
          return;
        }
        if (res.refreshFailed) {
          writeCompletedRefreshFailed = true;
          partialNotice =
            res.refreshError ?? '远端已添加，但写后元信息刷新未完成，请刷新核对。';
        } else {
          onClose();
        }
      } else if (
        request.mode === 'edit' &&
        editValidation?.payload &&
        onSetRemoteUrl !== undefined
      ) {
        const res = await onSetRemoteUrl({
          ...editValidation.payload,
          repoId: capturedRepoId ?? undefined,
        });
        if (!isStillCurrent()) {
          return;
        }
        if (res.refreshFailed) {
          writeCompletedRefreshFailed = true;
          partialNotice =
            res.refreshError ?? '远端地址已更新，但写后元信息刷新未完成，请刷新核对。';
        } else {
          onClose();
        }
      } else if (
        request.mode === 'rename' &&
        targetRemote !== null &&
        onRenameRemote !== undefined
      ) {
        const res = await onRenameRemote({
          repoId: capturedRepoId ?? undefined,
          oldName: targetRemote.name,
          newName: renameNewName,
          expectedConfigFingerprint: targetRemote.configFingerprint,
        });
        if (!isStillCurrent()) {
          return;
        }
        if (res.refreshFailed) {
          writeCompletedRefreshFailed = true;
          partialNotice =
            res.refreshError ?? '远端已重命名，但写后元信息刷新未完成，请刷新核对。';
        } else {
          onClose();
        }
      } else if (
        request.mode === 'delete' &&
        targetRemote !== null &&
        onDeleteRemote !== undefined
      ) {
        const res = await onDeleteRemote({
          repoId: capturedRepoId ?? undefined,
          name: targetRemote.name,
          expectedConfigFingerprint: targetRemote.configFingerprint,
          confirmDelete: true,
        });
        if (!isStillCurrent()) {
          return;
        }
        if (res.refreshFailed) {
          writeCompletedRefreshFailed = true;
          partialNotice =
            res.refreshError ?? '远端已删除，但写后元信息刷新未完成，请刷新核对。';
        } else {
          onClose();
        }
      } else if (
        request.mode === 'prune' &&
        targetRemote !== null &&
        onPruneRemote !== undefined
      ) {
        const res = await onPruneRemote({
          repoId: capturedRepoId ?? undefined,
          name: targetRemote.name,
          expectedConfigFingerprint: targetRemote.configFingerprint,
        });
        if (!isStillCurrent()) {
          return;
        }
        pruneResult = res;
        // W4B-R2-P1-01：Prune 弹窗统一使用控制器裁定的恢复结论与提示文案，
        // 不再重新格式化原始 res.error，避免同时出现“禁止盲目重试”与“核对输入参数与错误详情后重试”冲突提示。
        errorTitle = null;
        errorMessage = null;
        errorNextStep = null;
        errorInspection = null;
        if (res.outcome === 'partial_refresh_failed') {
          writeCompletedRefreshFailed = true;
          pruneRecoveryLocked = true;
        } else if (res.needsRecovery || res.prunedTrackingBranchesUnknown) {
          pruneRecoveryLocked = true;
        }
      }
    } catch (err) {
      if (!isStillCurrent()) {
        return;
      }
      const safeErr = redactCommandError(normalizeCommandError(err));
      const formatted = formatRemoteOperationFailure(dialogTitle, safeErr);
      if (formatted.inspection.writeSucceededButRefreshFailed) {
        // W4B-R1-P1-06：已确认写入完成但写后重扫失败 -> 展示“操作已完成，刷新失败”警告横幅并禁用再次提交，绝不误报失败
        writeCompletedRefreshFailed = true;
        partialNotice = `${formatted.title}：${formatted.message}${formatted.nextStep ? ` ${formatted.nextStep}` : ''}`;
        errorTitle = null;
        errorMessage = null;
        errorNextStep = null;
        errorInspection = formatted.inspection;
      } else if (
        request.mode === 'prune' &&
        !formatted.inspection.needsRecovery &&
        isRemotePruneTimeoutOrUncertainFailure(safeErr)
      ) {
        pruneRecoveryLocked = true;
        errorTitle = isRemotePruneTimeoutFailure(safeErr)
          ? `${dialogTitle}超时（清理范围未知）`
          : `${dialogTitle}异常中断（清理范围未知）`;
        errorMessage = `[${safeErr.code}] ${safeErr.message}。远端 Prune 已进入执行阶段，实际追踪分支可能已发生变化且清理明细未知。`;
        errorNextStep =
          '禁止盲目重试；已锁定写入口，请点击顶部「刷新恢复」核对最新引用树与远端配置。';
        errorInspection = formatted.inspection;
      } else {
        errorTitle = formatted.title;
        errorMessage = formatted.message;
        errorNextStep = formatted.nextStep;
        errorInspection = formatted.inspection;
      }
    } finally {
      if (isStillCurrent()) {
        submitting = false;
      }
    }
  }
</script>

<div class="remote-dialog-layer" data-testid="remote-dialog-layer">
  <button
    type="button"
    class="remote-dialog-backdrop"
    tabindex={-1}
    aria-label={`关闭${dialogTitle}对话框`}
    data-testid="remote-dialog-backdrop"
    disabled={isEffectiveBusy}
    onclick={requestClose}
  ></button>

  <div
    class="remote-dialog-frame"
    role="dialog"
    aria-modal="true"
    aria-labelledby="remote-dialog-title"
  >
    <form
      {@attach (node) => {
        dialogEl = node;
        return () => {
          dialogEl = null;
        };
      }}
      class="remote-dialog"
      data-testid="remote-dialog"
      data-dialog-mode={request.mode}
      data-focus-scope="text_input"
      onsubmit={handleSubmit}
    >
    <header class="remote-dialog-header">
      <h2 id="remote-dialog-title" class="remote-dialog-title">
        {dialogTitle}
      </h2>
      <button
        type="button"
        class="remote-dialog-esc"
        data-testid="remote-dialog-close-btn"
        aria-label="关闭对话框"
        disabled={isEffectiveBusy}
        onclick={requestClose}
      >
        Esc
      </button>
    </header>

    <div class="remote-dialog-body">
      {#if needsRecovery}
        <div
          class="remote-alert remote-alert-error"
          role="alert"
          data-testid="remote-dialog-recovery-blocked"
        >
          <strong>仓库当前处于恢复阻断锁：</strong>
          {recoveryReason ?? '请先关闭弹窗并点击顶部「刷新恢复」核对仓库状态后再执行远端操作。'}
        </div>
      {/if}

      <RemoteDialogBody
        {request}
        {targetRemote}
        {fetchEntries}
        {explicitPushEntries}
        {selectedFetchEntry}
        {selectedPushEntry}
        {isBlocked}
        {isEffectiveBusy}
        {addName}
        {addFetchUrl}
        {addPushUrl}
        {addValidation}
        {editFetchUrl}
        {editPushUrl}
        {resetPushToInherited}
        {editValidation}
        {renameNewName}
        {renameValidation}
        {pruneProgressMessage}
        {pruneAuthWaiting}
        {pruneAuthPromptHint}
        {pruneResult}
        onPrimaryInputMount={(el) => {
          primaryInputEl = el;
        }}
        onAddNameChange={(val) => {
          addName = val;
        }}
        onAddFetchUrlChange={(val) => {
          addFetchUrl = val;
        }}
        onAddPushUrlChange={(val) => {
          addPushUrl = val;
        }}
        onSelectFetchSlot={handleSelectFetchSlot}
        onEditFetchUrlChange={(val) => {
          editFetchUrl = val;
        }}
        onSelectPushSlot={handleSelectPushSlot}
        onEditPushUrlChange={(val) => {
          editPushUrl = val;
        }}
        onResetPushChange={(checked) => {
          resetPushToInherited = checked;
        }}
        onRenameNewNameChange={(val) => {
          renameNewName = val;
        }}
      />

      {#if partialNotice}
        <div
          class="remote-alert remote-alert-warning"
          role="status"
          data-testid="remote-dialog-partial-notice"
        >
          <strong>部分完成提醒：</strong>
          {partialNotice}
        </div>
      {/if}

      {#if errorMessage}
        <div
          class={[
            'remote-alert',
            errorInspection?.partialWrite
              ? 'remote-alert-warning'
              : 'remote-alert-error',
          ]}
          role="alert"
          data-testid="remote-dialog-error"
        >
          {#if errorTitle}
            <strong>{errorTitle}</strong>
          {/if}
          <div>{errorMessage}</div>
          {#if errorInspection?.rollbackError}
            <div class="remote-rollback-detail" data-testid="remote-dialog-rollback-error">
              回滚异常详情：{errorInspection.rollbackError}
            </div>
          {/if}
          {#if errorNextStep}
            <div class="remote-alert-next">{errorNextStep}</div>
          {/if}
        </div>
      {/if}
    </div>

    <footer class="remote-dialog-footer">
      {#if request.mode === 'prune' && isEffectiveBusy && onCancelPrune !== undefined}
        <button
          type="button"
          class="remote-btn remote-btn-danger"
          data-testid="remote-prune-cancel-inflight-btn"
          disabled={pruneCancelling}
          onclick={() => {
            void onCancelPrune?.();
          }}
        >
          {pruneCancelling ? '正在取消 Prune…' : '取消 Prune'}
        </button>
      {/if}

      <button
        {@attach (node) => {
          cancelBtnEl = node;
          return () => {
            if (cancelBtnEl === node) {
              cancelBtnEl = null;
            }
          };
        }}
        type="button"
        class="remote-btn"
        data-testid="remote-dialog-cancel-btn"
        disabled={isEffectiveBusy}
        onclick={requestClose}
      >
        {pruneResult !== null || partialNotice !== null ? '关闭' : '取消'}
      </button>

      <button
        type="submit"
        class={[
          'remote-btn',
          request.mode === 'delete'
            ? 'remote-btn-danger'
            : 'remote-btn-primary',
        ]}
        data-testid="remote-dialog-submit-btn"
        disabled={!canSubmit}
        aria-busy={isEffectiveBusy ? 'true' : undefined}
      >
        {#if isEffectiveBusy}
          {request.mode === 'prune' ? '正在执行 Prune…' : '正在提交…'}
        {:else if request.mode === 'add'}
          确认添加远端
        {:else if request.mode === 'edit'}
          保存远端地址
        {:else if request.mode === 'rename'}
          确认重命名
        {:else if request.mode === 'delete'}
          确认删除远端
        {:else}
          {needsRecovery ||
          pruneRecoveryLocked ||
          pruneResult?.needsRecovery ||
          pruneResult?.prunedTrackingBranchesUnknown
            ? '需先刷新恢复'
            : pruneResult !== null
              ? '再次执行 Prune'
              : '开始清理 (Prune)'}
        {/if}
      </button>
    </footer>
    </form>
  </div>
</div>

<style>
  .remote-dialog-frame {
    position: relative;
    z-index: 1;
    width: 100%;
    max-width: var(--branch-dialog-max-width);
    max-height: var(--branch-dialog-max-height);
    display: flex;
  }
  .remote-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 66;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
  }

  .remote-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: var(--branch-dialog-backdrop);
    cursor: default;
  }

  .remote-dialog {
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

  .remote-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .remote-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .remote-dialog-esc {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .remote-dialog-body {
    display: flex;
    flex-direction: column;
    gap: var(--branch-dialog-gap);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    overflow-y: auto;
  }

  .remote-alert {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
  }

  .remote-alert-warning {
    background: var(--branch-notice-warning-bg);
    border-color: var(--branch-notice-warning-border);
    color: var(--branch-notice-warning-text);
  }

  .remote-alert-error {
    background: var(--branch-notice-error-bg);
    border-color: var(--branch-notice-error-border);
    color: var(--branch-notice-error-text);
  }

  .remote-rollback-detail,
  .remote-alert-next {
    font-size: var(--font-size-xs);
    opacity: 0.92;
  }

  .remote-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding: var(--branch-dialog-pad-y) var(--branch-dialog-pad-x);
    border-top: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
  }

  .remote-btn {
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

  .remote-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .remote-btn:focus-visible,
  .remote-dialog-esc:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .remote-btn:disabled,
  .remote-dialog-esc:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .remote-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .remote-btn-primary:hover:not(:disabled) {
    background: var(--splitter-active-color);
    border-color: var(--splitter-active-color);
  }

  .remote-btn-danger {
    background: var(--btn-danger-bg);
    border-color: var(--btn-danger-border);
    color: var(--btn-danger-text);
    font-weight: 600;
  }

  .remote-btn-danger:hover:not(:disabled) {
    background: var(--btn-danger-hover-bg);
    border-color: var(--btn-danger-hover-border);
  }
</style>
