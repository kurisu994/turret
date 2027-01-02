<script lang="ts">
  // 应用壳浮层、对话框、通知与设置抽屉群组装配：无外层包裹容器，保持与顶层 .turret-shell 完全一致的 Flex 直接子层级。
  import { onDestroy, untrack } from 'svelte';
  import { normalizeCommandError } from '$lib/ipc';
  import { repoStore } from '$stores/repo.svelte';
  import { settingsStore } from '$stores/settings.svelte';
  import { undoStore } from '$stores/undo.svelte';
  import CloneDialog from '../components/bookmarks/CloneDialog.svelte';
  import OpenQuickly, {
    type OpenQuicklyOpenResult,
  } from '../components/bookmarks/OpenQuickly.svelte';
  import ResetDialog, {
    type ResetDialogConfirmPayload,
  } from '../components/commit-list/ResetDialog.svelte';
  import RevertAbortConfirmDialog from '../components/commit-list/RevertAbortConfirmDialog.svelte';
  import RevertDialog, {
    type RevertDialogConfirmPayload,
  } from '../components/commit-list/RevertDialog.svelte';
  import { redactCommandError } from '../components/toolbar/Activity.redact';
  import ForcePushLeaseDialog from '../components/toolbar/ForcePushLeaseDialog.svelte';
  import RemoteDialog from '../components/sidebar/RemoteDialog.svelte';
  import TagDialog from '../components/sidebar/TagDialog.svelte';
  import Stash from '../components/toolbar/Stash.svelte';
  import UndoPreview from '../components/working-copy/UndoPreview.svelte';
  import type { AppAiConfigController } from './ai-config';
  import BranchOpDialog from './BranchOpDialog.svelte';
  import type { ShellBranchOperations } from './branch-operations-bundle';
  import { isRevertAbortBaselineMatching } from './history-operations';
  import type { RemoteOperations } from './remote-operations';
  import RepoDropOverlay from './RepoDropOverlay.svelte';
  import SettingsDrawer from './SettingsDrawer.svelte';
  import type { ShellDerivedState } from './shell-derived.svelte';
  import type { ShellRepoPipeline } from './shell-repo-pipeline';
  import type { ShellViewState } from './shell-view-state.svelte';
  import type {
    ShellBookmarkCloneWorkflow,
    ShellNavigation,
  } from './shell-workspace-interactions';
  import ShellNotices from './ShellNotices.svelte';
  import type { ShellSyncOperations } from './sync-operations-bundle';
  import type { TagOperations } from './tag-operations';

  let {
    ui,
    shellDerived,
    aiConfigController,
    repoPipeline,
    branchOps,
    syncOps = undefined,
    remoteOps = undefined,
    tagOps = undefined,
    invokeCancelBackendOperation = undefined,
    viewNav = undefined,
    bookmarkClone,
  }: {
    ui: ShellViewState;
    shellDerived: ShellDerivedState;
    aiConfigController: AppAiConfigController;
    repoPipeline: ShellRepoPipeline;
    branchOps: ShellBranchOperations;
    syncOps?: ShellSyncOperations;
    remoteOps?: RemoteOperations;
    tagOps?: TagOperations;
    invokeCancelBackendOperation?: (
      operationId: string,
      repoId: string | null,
    ) => Promise<void>;
    viewNav?: ShellNavigation;
    bookmarkClone: ShellBookmarkCloneWorkflow;
  } = $props();

  let revertSubmitting = $state<boolean>(false);
  let revertErrorMessage = $state<string | null>(null);
  let resetSubmitting = $state<boolean>(false);
  let resetErrorMessage = $state<string | null>(null);
  let revertAbortSubmitting = $state<boolean>(false);
  let revertAbortErrorMessage = $state<string | null>(null);
  let isMounted = true;
  let revertSubmitSeq = 0;
  let resetSubmitSeq = 0;
  let revertAbortSubmitSeq = 0;

  onDestroy(() => {
    isMounted = false;
    revertSubmitSeq += 1;
    resetSubmitSeq += 1;
    revertAbortSubmitSeq += 1;
  });

  $effect(() => {
    void ui.revertDialogTarget?.oid;
    void ui.revertDialogOpenToken;
    void repoStore.activeRepoId;
    void repoStore.selectionGeneration;
    untrack(() => {
      revertSubmitSeq += 1;
      revertSubmitting = false;
      revertErrorMessage = null;
    });
  });

  $effect(() => {
    void ui.resetDialogTarget?.oid;
    void ui.resetDialogOpenToken;
    void repoStore.activeRepoId;
    void repoStore.selectionGeneration;
    untrack(() => {
      resetSubmitSeq += 1;
      resetSubmitting = false;
      resetErrorMessage = null;
    });
  });

  $effect(() => {
    void ui.revertAbortDialogOpen;
    void ui.revertAbortOpenToken;
    void repoStore.activeRepoId;
    void repoStore.selectionGeneration;
    untrack(() => {
      revertAbortSubmitSeq += 1;
      revertAbortSubmitting = false;
      revertAbortErrorMessage = null;
    });
  });

  // W3B-R2-P1-03：Abort 确认框打开期间持续核对当前仓库快照与打开时冻结的 Revert 流程基线；
  // 一旦离开 Reverting、分支/HEAD 改变或快照/暂存区版本漂移（含同仓结束原流程后又新起另一 Revert），立即自动关闭并作废旧确认框。
  $effect(() => {
    const isOpen = ui.revertAbortDialogOpen;
    const capturedToken = ui.revertAbortOpenToken;
    const baseline = ui.revertAbortBaseline;
    const snap = repoStore.snapshot;
    const gen = repoStore.selectionGeneration;
    if (!isOpen || revertAbortSubmitting) {
      return;
    }
    const check = isRevertAbortBaselineMatching(baseline, snap, gen);
    if (!check.matched) {
      untrack(() => {
        ui.closeRevertAbortDialog(capturedToken);
        ui.setShellNotice({
          level: 'warning',
          category: 'rejected',
          title: '中止 Revert 确认已作废',
          message:
            check.reason ??
            '进行中的 Revert 流程或仓库快照已发生变化，已自动关闭旧中止确认框。',
          nextStep: '请核对最新仓库状态，如需中止新流程请重新点击「中止 Revert (Abort)」确认。',
        });
      });
    }
  });

  const activeRevertConflictCount = $derived<number>(
    Math.max(
      repoStore.snapshot?.conflictCount ?? 0,
      repoStore.snapshot?.conflictedPaths.length ?? 0,
    ),
  );

  /** 当前进行中 Revert 状态下除冲突文件外的已暂存文件数（Abort 通过 reset --merge 可能将其重置丢失，W3B-R1-P1-11） */
  const activeRevertStagedCount = $derived<number>(
    (repoStore.snapshot?.files ?? []).filter(
      (file) =>
        !file.isConflicted &&
        file.indexStatus !== 'Unmodified' &&
        file.indexStatus !== 'Untracked',
    ).length,
  );

  const activeRevertDirtyCount = $derived<number>(
    repoStore.snapshot?.files.length ?? 0,
  );

  async function handleConfirmRevert(
    payload: RevertDialogConfirmPayload,
  ): Promise<void> {
    if (
      revertSubmitting ||
      shellDerived.activeRepoNeedsRecovery ||
      shellDerived.isAnyOperationBusy
    ) {
      return;
    }
    const capturedRepoId = repoStore.activeRepoId;
    const capturedGen = repoStore.selectionGeneration;
    const capturedOpenToken = ui.revertDialogOpenToken;
    const capturedSubmitSeq = ++revertSubmitSeq;
    const isCurrentSubmit = (): boolean =>
      isMounted &&
      repoStore.activeRepoId === capturedRepoId &&
      repoStore.selectionGeneration === capturedGen &&
      ui.revertDialogOpenToken === capturedOpenToken &&
      revertSubmitSeq === capturedSubmitSeq;

    revertSubmitting = true;
    revertErrorMessage = null;
    try {
      await repoPipeline.historyOps.revertCommit({
        repoId: capturedRepoId ?? undefined,
        targetCommitOid: payload.targetCommitOid,
        parentCount: payload.parentCount,
        ...(payload.mainline !== undefined ? { mainline: payload.mainline } : {}),
        noCommit: payload.noCommit,
      });
      if (isCurrentSubmit()) {
        ui.closeRevertDialog(capturedOpenToken);
      }
    } catch (err) {
      if (isCurrentSubmit()) {
        const safeErr = redactCommandError(normalizeCommandError(err));
        revertErrorMessage = `[${safeErr.code}] ${safeErr.message}`;
      }
    } finally {
      if (isCurrentSubmit()) {
        revertSubmitting = false;
      }
    }
  }

  async function handleConfirmReset(
    payload: ResetDialogConfirmPayload,
  ): Promise<void> {
    if (
      resetSubmitting ||
      shellDerived.activeRepoNeedsRecovery ||
      shellDerived.isAnyOperationBusy
    ) {
      return;
    }
    const capturedRepoId = repoStore.activeRepoId;
    const capturedGen = repoStore.selectionGeneration;
    const capturedOpenToken = ui.resetDialogOpenToken;
    const capturedSubmitSeq = ++resetSubmitSeq;
    const isCurrentSubmit = (): boolean =>
      isMounted &&
      repoStore.activeRepoId === capturedRepoId &&
      repoStore.selectionGeneration === capturedGen &&
      ui.resetDialogOpenToken === capturedOpenToken &&
      resetSubmitSeq === capturedSubmitSeq;

    resetSubmitting = true;
    resetErrorMessage = null;
    try {
      await repoPipeline.historyOps.resetCommit({
        repoId: capturedRepoId ?? undefined,
        targetCommitOid: payload.targetCommitOid,
        mode: payload.mode,
        confirmHardReset: payload.confirmHardReset,
        ...(payload.mode === 'Hard'
          ? { confirmedHardResetBaseline: payload.confirmedBaseline ?? null }
          : {}),
      });
      if (isCurrentSubmit()) {
        ui.closeResetDialog(capturedOpenToken);
      }
    } catch (err) {
      if (isCurrentSubmit()) {
        const safeErr = redactCommandError(normalizeCommandError(err));
        resetErrorMessage = `[${safeErr.code}] ${safeErr.message}`;
      }
    } finally {
      if (isCurrentSubmit()) {
        resetSubmitting = false;
      }
    }
  }

  async function handleConfirmRevertAbort(): Promise<void> {
    if (
      revertAbortSubmitting ||
      shellDerived.activeRepoNeedsRecovery ||
      shellDerived.isAnyOperationBusy
    ) {
      return;
    }
    const capturedRepoId = repoStore.activeRepoId;
    const capturedGen = repoStore.selectionGeneration;
    const capturedOpenToken = ui.revertAbortOpenToken;
    const capturedBaseline = ui.revertAbortBaseline;
    // W3B-R2-P1-03：提交前二次比对冻结基线，失配时立即关闭旧确认并零 IPC 拦截
    const baselineCheck = isRevertAbortBaselineMatching(
      capturedBaseline,
      repoStore.snapshot,
      capturedGen,
    );
    if (!baselineCheck.matched) {
      ui.closeRevertAbortDialog(capturedOpenToken);
      ui.setShellNotice({
        level: 'warning',
        category: 'rejected',
        title: '中止 Revert 确认已作废',
        message:
          baselineCheck.reason ??
          '进行中的 Revert 流程或仓库快照在确认后已变化，已阻止中止操作。',
        nextStep: '请核对最新仓库状态后再重新确认。',
      });
      return;
    }
    const capturedSubmitSeq = ++revertAbortSubmitSeq;
    const isCurrentSubmit = (): boolean =>
      isMounted &&
      repoStore.activeRepoId === capturedRepoId &&
      repoStore.selectionGeneration === capturedGen &&
      ui.revertAbortOpenToken === capturedOpenToken &&
      revertAbortSubmitSeq === capturedSubmitSeq;

    revertAbortSubmitting = true;
    revertAbortErrorMessage = null;
    try {
      await repoPipeline.historyOps.revertAbort({
        repoId: capturedRepoId ?? undefined,
        confirmAbort: true,
        confirmedAbortBaseline: capturedBaseline,
      });
      if (isCurrentSubmit()) {
        ui.closeRevertAbortDialog(capturedOpenToken);
      }
    } catch (err) {
      if (isCurrentSubmit()) {
        const safeErr = redactCommandError(normalizeCommandError(err));
        revertAbortErrorMessage = `[${safeErr.code}] ${safeErr.message}`;
      }
    } finally {
      if (isCurrentSubmit()) {
        revertAbortSubmitting = false;
      }
    }
  }

  /** 确认执行本地撤销恢复，并在成功后同步快照、历史/贮藏视图与中文反馈提示；若命中写后恢复/部分恢复则接入按仓恢复锁（20C.3 / W1B-R1-P1-01） */
  async function handleConfirmUndo(): Promise<void> {
    if (
      undoStore.executing ||
      shellDerived.activeRepoNeedsRecovery ||
      shellDerived.isAnyOperationBusy
    ) {
      return;
    }
    const capturedRepoId = repoStore.activeRepoId;
    const capturedGen = repoStore.selectionGeneration;
    const result = await undoStore.executeUndo({
      expectedStateVersion: undoStore.preview?.observedStateVersion,
      expectedIndexVersion: undoStore.preview?.observedIndexVersion,
      onRecoveryRequired: ({ repoId, selectionGeneration, error, inspection }) => {
        if (!isMounted) {
          return;
        }
        repoPipeline.markRepoNeedsRecoveryForUndo({
          repoId,
          generation: selectionGeneration,
          reason: inspection.reason || error.message,
          error,
          partialRecovery: inspection.partialRecovery,
          headRollbackFailed: inspection.headRollbackFailed,
        });
      },
      onExecuted: (response) => {
        if (!isMounted || repoStore.activeRepoId !== response.snapshot.repoId) {
          return;
        }
        repoPipeline.handleIncomingSnapshot(response.snapshot, {
          verifiedCurrentWindowOwner: true,
        });
        ui.historyRefreshSeq += 1;
        ui.stashRefreshSeq += 1;
        void undoStore.refreshUndoState(response.snapshot.repoId);
        ui.setShellNotice({
          level: 'success',
          category: 'success',
          title: '本地撤销已完成',
          message: response.overwroteExternalChanges
            ? `已撤销「${response.summary}」（已按确认覆盖外部二次修改）。`
            : `已撤销「${response.summary}」。`,
          nextStep:
            response.remainingUndoCount > 0
              ? `当前仓库仍可继续撤销 ${response.remainingUndoCount} 步本地操作。`
              : null,
        });
      },
    });
    if (
      result.responseMismatch &&
      result.error !== null &&
      capturedRepoId !== null &&
      isMounted &&
      repoPipeline.isSameActiveRepoSession(capturedRepoId, capturedGen)
    ) {
      ui.setShellNotice({
        level: 'error',
        category: 'error',
        title: '撤销响应归属校验失败',
        message: result.error.message,
        nextStep: '已拒绝回写本地撤销栈，正在重新核对仓库快照与撤销状态。',
        errorCode: result.error.code,
      });
      void repoPipeline.rescanRepoSnapshot(capturedRepoId).catch(() => {});
    }
  }

  /** 绑定当前打开令牌的 Save Stash 关闭回调（防旧会话迟到回包误关新弹窗，W3B-R1-P1-08） */
  const activeStashSaveCloseHandler = $derived.by<() => void>(() => {
    const capturedToken = ui.stashSaveOpenToken;
    return () => {
      ui.closeStashSaveDialog(capturedToken);
    };
  });

  /** 绑定当前打开令牌的安全强推弹窗关闭回调（防 A 仓迟到成功回包误关 B 仓新弹窗，W3B-R1-P1-08） */
  const activeForcePushCloseHandler = $derived.by<() => void>(() => {
    const capturedToken = ui.forcePushOpenToken;
    return () => {
      ui.closeForcePushDialog(capturedToken);
    };
  });

  /** 绑定当前打开令牌的 Remotes 对话框关闭回调（12D.3） */
  const activeRemoteDialogCloseHandler = $derived.by<() => void>(() => {
    const capturedToken = ui.remoteDialogOpenToken;
    return () => {
      ui.closeRemoteDialog(capturedToken);
    };
  });

  /** 绑定当前打开令牌的 Tags 对话框关闭回调（12E.2） */
  const activeTagDialogCloseHandler = $derived.by<() => void>(() => {
    const capturedToken = ui.tagDialogOpenToken;
    return () => {
      ui.closeTagDialog(capturedToken);
    };
  });

  /** 绑定当前 OpenQuickly 会话代次的关闭回调（旧代次迟到回调绝不误关新打开面板，R1-P2-02） */
  const activeOpenQuicklyCloseHandler = $derived.by<() => void>(() => {
    const capturedGen = ui.openQuicklyGeneration;
    return () => {
      bookmarkClone.closeOpenQuicklyPanel(capturedGen);
    };
  });

  /** 绑定当前 OpenQuickly 会话代次的选仓回调（隔离跨代次迟到响应，R1-P2-02） */
  const activeOpenQuicklyRepoHandler = $derived.by<
    (result: OpenQuicklyOpenResult) => void
  >(() => {
    const capturedGen = ui.openQuicklyGeneration;
    return (result: OpenQuicklyOpenResult) => {
      bookmarkClone.handleOpenQuicklyRepoResult(result, capturedGen);
    };
  });
  /** 空仓窗口在快速打开面板打开仓库时原地复用当前窗口，已有仓库时交由后端按单仓单窗模型打开或聚焦 */
  const openQuicklyPreferredWindowLabel = $derived<string | null>(
    repoStore.hasRepo ? null : shellDerived.currentWindowLabel,
  );
</script>

<RepoDropOverlay visible={ui.fileDragHovering} />

<!-- 正式接入 OpenQuickly.svelte（listenGlobalShortcut=false 避免与 actionsStore 的 repo.open_quickly 双触发，每次激活均拉取权威快照） -->
<OpenQuickly
  open={ui.openQuicklyOpen}
  snapshot={ui.bookmarksSnapshot}
  activeRepoId={repoStore.activeRepoId}
  activeWorktreePath={repoStore.snapshot?.worktreePath ?? null}
  openRepoIds={shellDerived.openRepoIds}
  openRepoPaths={shellDerived.openRepoPaths}
  openWindowsByRepoId={shellDerived.openWindowsByRepoId}
  preferredWindowLabel={openQuicklyPreferredWindowLabel}
  autoLoadOnOpen={true}
  listenGlobalShortcut={false}
  platform={shellDerived.keyboardPlatform}
  onRequestOpen={bookmarkClone.openOpenQuicklyPanel}
  onClose={activeOpenQuicklyCloseHandler}
  onSnapshotChange={bookmarkClone.handleBookmarksSnapshotUpdated}
  onOpenRepo={activeOpenQuicklyRepoHandler}
/>

<!-- 11C 轻量分支操作确认/输入对话框（Rename / Delete / Merge / Rebase / Checkout，按仓库与代次隔离） -->
{#if ui.branchOpDialog !== null}
  <BranchOpDialog
    dialog={ui.branchOpDialog}
    checkoutOptions={shellDerived.checkoutDialogOptions}
    renameValidation={shellDerived.renameDialogValidation}
    headBranch={repoStore.snapshot?.headBranch ?? null}
    headKind={repoStore.snapshot?.headKind ?? null}
    headOid={repoStore.snapshot?.headOid ?? null}
    browsingRefName={shellDerived.sidebarSelectedRef}
    snapshot={repoStore.snapshot}
    onClose={branchOps.closeBranchOpDialog}
    onSubmit={branchOps.handleBranchOpDialogSubmit}
    onDialogChange={(next) => {
      ui.branchOpDialog = next;
    }}
  />
{/if}

<!-- 11D.1 正式接入 CloneDialog（独立分组选择、隔离模式自动禁用前台交互认证、原生窗口关闭协调在途 Clone 取消等待、成功校验交付身份并按单调序号刷新书签） -->
<CloneDialog
  open={ui.pendingCloneRequest !== null}
  folderId={ui.pendingCloneRequest?.folderId ?? null}
  suggestedTargetPath={ui.pendingCloneRequest?.suggestedTargetPath ?? null}
  folders={ui.bookmarksSnapshot?.folders ?? []}
  isolatedMode={repoStore.bootstrap?.isolatedMode === true}
  isolationStatePending={shellDerived.isCloneIsolationStatePending}
  isolationStateFailed={shellDerived.isCloneIsolationStateFailed}
  isolationErrorMessage={shellDerived.cloneIsolationErrorMessage}
  onRetryIsolationCheck={() => {
    void repoStore.bootstrapApp();
  }}
  onClose={bookmarkClone.handleCloneDialogClose}
  onCloseCoordinatorReady={(coordinator) => {
    ui.activeCloneCloseCoordinator = coordinator;
  }}
  onCloned={(result) => {
    void bookmarkClone.handleCloneDialogCloned(result);
  }}
/>

<ShellNotices
  showRecovery={shellDerived.activeRepoNeedsRecovery && repoStore.activeRepoId !== null}
  recoveryReason={shellDerived.activeRepoRecoveryReason}
  canVerifyRemoteWithFetch={shellDerived.activeRepoCanVerifyRemoteFetch && syncOps !== undefined}
  recoveryVerificationRemoteName={shellDerived.activeRepoRecoveryVerificationRemoteName}
  recoveryVerificationBusy={shellDerived.isAnyOperationBusy}
  recoveryRefreshBusy={shellDerived.activeRepoManualRefreshBusy}
  showRevertInProgress={repoStore.snapshot?.operationKind === 'Reverting'}
  revertConflictCount={activeRevertConflictCount}
  revertBusy={shellDerived.isAnyOperationBusy}
  revertBlockedByRecovery={shellDerived.activeRepoNeedsRecovery}
  modalOpen={shellDerived.isModalOpen}
  isWorkingCopyView={ui.activeView === 'working_copy'}
  notice={ui.activeShellNoticeMeta ?? ui.activeShellNotice}
  noticeMeta={ui.activeShellNoticeMeta}
  onRecover={() => {
    if (repoStore.activeRepoId !== null) {
      void repoPipeline.recoverRepoAfterBranchRefreshFailure(repoStore.activeRepoId);
    }
  }}
  onVerifyRemoteFetch={syncOps !== undefined
    ? () => {
        void syncOps
          .runSyncFetch({
            remoteName: shellDerived.activeRepoRecoveryVerificationRemoteName,
            allowDuringForcePushRecovery: true,
          })
          .catch(() => {});
      }
    : undefined}
  onContinueRevert={() => {
    void repoPipeline.historyOps.revertContinue().catch(() => {});
  }}
  onRequestAbortRevert={() => {
    if (!shellDerived.isWorkingCopyWriteBlocked && !shellDerived.isModalOpen) {
      ui.openRevertAbortDialog();
    }
  }}
  onOpenWorkingCopy={viewNav?.switchToWorkingCopyView}
  onDismissNotice={() => {
    ui.setShellNotice(null);
  }}
/>

<!-- 12B.4 Save Stash 确认对话框 -->
<Stash
  open={ui.stashSaveDialogOpen}
  snapshot={repoStore.snapshot}
  selectionGeneration={repoStore.selectionGeneration}
  dialogOpenToken={ui.stashSaveOpenToken}
  isWriteBlocked={shellDerived.activeRepoNeedsRecovery || shellDerived.isAnyOperationBusy}
  writeBlockedReason={shellDerived.activeRepoRecoveryReason}
  onClose={activeStashSaveCloseHandler}
  onSaveStash={(input) => repoPipeline.stashOps.saveStash(input)}
/>

<!-- 12C.2 Revert 提交确认对话框（含合并提交 mainline 与 noCommit） -->
{#if ui.revertDialogTarget !== null}
  <RevertDialog
    entry={ui.revertDialogTarget}
    headOid={repoStore.snapshot?.headOid ?? null}
    submitting={revertSubmitting}
    externalBusy={shellDerived.isAnyOperationBusy && !revertSubmitting}
    needsRecovery={shellDerived.activeRepoNeedsRecovery}
    recoveryReason={shellDerived.activeRepoRecoveryReason}
    errorMessage={revertErrorMessage}
    onCancel={() => {
      ui.closeRevertDialog(ui.revertDialogOpenToken);
    }}
    onConfirm={(payload) => void handleConfirmRevert(payload)}
  />
{/if}

<!-- 12C.2 Reset 到目标提交确认对话框（Soft / Mixed / Hard，Hard 强制冻结快照高危二次确认） -->
{#if ui.resetDialogTarget !== null}
  <ResetDialog
    entry={ui.resetDialogTarget}
    snapshot={repoStore.snapshot}
    selectionGeneration={repoStore.selectionGeneration}
    headOid={repoStore.snapshot?.headOid ?? null}
    headBranch={repoStore.snapshot?.headBranch ?? null}
    dirtyCount={repoStore.snapshot?.files.length ?? 0}
    submitting={resetSubmitting}
    externalBusy={shellDerived.isAnyOperationBusy && !resetSubmitting}
    needsRecovery={shellDerived.activeRepoNeedsRecovery}
    recoveryReason={shellDerived.activeRepoRecoveryReason}
    errorMessage={resetErrorMessage}
    onCancel={() => {
      ui.closeResetDialog(ui.resetDialogOpenToken);
    }}
    onConfirm={(payload) => void handleConfirmReset(payload)}
  />
{/if}

<!-- 12C.2 中止进行中 Revert 显式确认对话框 -->
{#if ui.revertAbortDialogOpen}
  <RevertAbortConfirmDialog
    conflictCount={activeRevertConflictCount}
    stagedCount={activeRevertStagedCount}
    dirtyCount={activeRevertDirtyCount}
    baseline={ui.revertAbortBaseline}
    snapshot={repoStore.snapshot}
    selectionGeneration={repoStore.selectionGeneration}
    submitting={revertAbortSubmitting}
    externalBusy={shellDerived.isAnyOperationBusy && !revertAbortSubmitting}
    needsRecovery={shellDerived.activeRepoNeedsRecovery}
    recoveryReason={shellDerived.activeRepoRecoveryReason}
    errorMessage={revertAbortErrorMessage}
    onCancel={() => {
      ui.closeRevertAbortDialog(ui.revertAbortOpenToken);
    }}
    onConfirm={() => void handleConfirmRevertAbort()}
  />
{/if}

<!-- 12C.3 安全 Force-Push with Lease 高危确认对话框 -->
{#if ui.forcePushDialogOpen && syncOps !== undefined}
  <ForcePushLeaseDialog
    snapshot={repoStore.snapshot}
    selectionGeneration={repoStore.selectionGeneration}
    dialogOpenToken={ui.forcePushOpenToken}
    refs={shellDerived.activeRepoRefs}
    running={shellDerived.activeSyncActivityForCurrentRepo.active &&
      shellDerived.activeSyncActivityForCurrentRepo.kind === 'push'}
    externalBusy={shellDerived.isAnyOperationBusy}
    cancelling={shellDerived.activeSyncActivityForCurrentRepo.cancelling}
    progressMessage={shellDerived.activeSyncActivityForCurrentRepo.message}
    authWaiting={shellDerived.activeSyncActivityForCurrentRepo.authWaiting}
    authPromptHint={shellDerived.activeSyncActivityForCurrentRepo.authPromptHint}
    needsRecovery={shellDerived.activeRepoNeedsRecovery}
    recoveryReason={shellDerived.activeRepoRecoveryReason}
    canVerifyRemoteWithFetch={shellDerived.activeRepoCanVerifyRemoteFetch}
    recoveryVerificationRemoteName={shellDerived.activeRepoRecoveryVerificationRemoteName}
    onExecute={(input) => syncOps.executeForcePushWithLease(input)}
    onCancelInFlight={() => {
      const opId = shellDerived.activeSyncActivityForCurrentRepo.operationId;
      void syncOps.cancelActiveSyncOperation(opId);
    }}
    onRequestFetch={(targetRemote) => {
      // W3B-R1-P1-05：处于强推不确定态恢复锁时，核验 Fetch 必须以原强推目标远端为准，绝不被表单后续修改覆盖
      const lockedRemote = shellDerived.activeRepoCanVerifyRemoteFetch
        ? shellDerived.activeRepoRecoveryVerificationRemoteName
        : null;
      void syncOps
        .runSyncFetch({
          remoteName: lockedRemote ?? targetRemote ?? null,
          allowDuringForcePushRecovery:
            shellDerived.activeRepoCanVerifyRemoteFetch,
        })
        .catch(() => {});
    }}
    onClose={activeForcePushCloseHandler}
  />
{/if}

<!-- 12D.3 远端管理统一模态对话框（Add / Edit Fetch & Push URL / Rename / Delete / Prune） -->
{#if ui.remoteDialog !== null && remoteOps !== undefined}
  <RemoteDialog
    request={ui.remoteDialog}
    existingRemotes={shellDerived.activeRepoRemotes ?? []}
    repoId={repoStore.activeRepoId}
    selectionGeneration={repoStore.selectionGeneration}
    dialogOpenToken={ui.remoteDialogOpenToken}
    externalBusy={shellDerived.isAnyOperationBusy}
    needsRecovery={shellDerived.activeRepoNeedsRecovery}
    recoveryReason={shellDerived.activeRepoRecoveryReason}
    pruneRunning={shellDerived.activeSyncActivityForCurrentRepo.active &&
      shellDerived.activeSyncActivityForCurrentRepo.kind === 'fetch'}
    pruneCancelling={shellDerived.activeSyncActivityForCurrentRepo.cancelling}
    pruneProgressMessage={shellDerived.activeSyncActivityForCurrentRepo.message}
    pruneAuthWaiting={shellDerived.activeSyncActivityForCurrentRepo.authWaiting}
    pruneAuthPromptHint={shellDerived.activeSyncActivityForCurrentRepo.authPromptHint}
    onAddRemote={(input) => remoteOps.addRemote(input)}
    onSetRemoteUrl={(input) => remoteOps.setRemoteUrl(input)}
    onRenameRemote={(input) => remoteOps.renameRemote(input)}
    onDeleteRemote={(input) => remoteOps.deleteRemote(input)}
    onPruneRemote={(input) => remoteOps.pruneRemote(input)}
    onCancelPrune={syncOps !== undefined
      ? () => {
          const opId = shellDerived.activeSyncActivityForCurrentRepo.operationId;
          void syncOps.cancelActiveSyncOperation(opId);
        }
      : undefined}
    onClose={activeRemoteDialogCloseHandler}
  />
{/if}

<!-- 12E.2 标签管理统一模态对话框（Create / Delete Local / Push Single & All / 两阶段 Delete Remote） -->
{#if ui.tagDialog !== null && tagOps !== undefined}
  <TagDialog
    request={ui.tagDialog}
    snapshot={repoStore.snapshot}
    refs={shellDerived.activeRepoRefs}
    existingTags={shellDerived.activeRepoTags ?? []}
    remotes={shellDerived.activeRepoRemotes ?? []}
    remotesLoaded={shellDerived.activeRepoRemotes !== null}
    remotesRevision={shellDerived.activeRepoRemotesRevision}
    tagsLoaded={shellDerived.activeRepoTags !== null}
    selectionGeneration={repoStore.selectionGeneration}
    dialogOpenToken={ui.tagDialogOpenToken}
    externalBusy={shellDerived.isAnyOperationBusy}
    needsRecovery={shellDerived.activeRepoNeedsRecovery}
    recoveryReason={shellDerived.activeRepoRecoveryReason}
    syncRunning={shellDerived.activeSyncActivityForCurrentRepo.active &&
      shellDerived.activeSyncActivityForCurrentRepo.kind === 'push'}
    syncCancelling={shellDerived.activeSyncActivityForCurrentRepo.cancelling}
    syncProgressMessage={shellDerived.activeSyncActivityForCurrentRepo.message}
    syncAuthWaiting={shellDerived.activeSyncActivityForCurrentRepo.authWaiting}
    syncAuthPromptHint={shellDerived.activeSyncActivityForCurrentRepo.authPromptHint}
    onCreateTag={(input) => tagOps.createTag(input)}
    onDeleteTagLocal={(input) => tagOps.deleteTagLocal(input)}
    onPushTags={(input) => tagOps.pushTags(input)}
    onPrepareDeleteTagRemote={(input) => tagOps.prepareDeleteTagRemote(input)}
    onCancelPrepareDeleteTagRemote={invokeCancelBackendOperation !== undefined
      ? (opId) => invokeCancelBackendOperation(opId, repoStore.activeRepoId)
      : undefined}
    onDeleteTagRemote={(input) => tagOps.deleteTagRemote(input)}
    onCancelSync={syncOps !== undefined
      ? () => {
          const opId = shellDerived.activeSyncActivityForCurrentRepo.operationId;
          void syncOps.cancelActiveSyncOperation(opId);
        }
      : undefined}
    onClose={activeTagDialogCloseHandler}
  />
{/if}

<!-- 20C.3 仓库级本地撤销预览对话框（仅在用户确认后才执行写入；取消与 Esc 零写入不消耗备份） -->
{#if undoStore.previewOpen}
  <UndoPreview
    open={undoStore.previewOpen}
    repoName={shellDerived.activeRepoLabel}
    headBranch={repoStore.snapshot?.headBranch ?? null}
    topEntry={undoStore.topEntry}
    previewLoading={undoStore.previewLoading}
    preview={undoStore.preview}
    previewError={undoStore.previewError}
    executing={undoStore.executing}
    executeError={undoStore.executeError}
    staleNotice={undoStore.staleNotice}
    overwriteConfirmed={undoStore.overwriteConfirmed}
    needsRecovery={shellDerived.activeRepoNeedsRecovery}
    recoveryReason={shellDerived.activeRepoRecoveryReason}
    externalBusy={shellDerived.isAnyOperationBusy && !undoStore.executing}
    onOverwriteConfirmedChange={(confirmed) => {
      undoStore.setOverwriteConfirmed(confirmed);
    }}
    onConfirm={() => void handleConfirmUndo()}
    onRefreshPreview={() => {
      const activeSnap =
        repoStore.snapshot !== null &&
        repoStore.snapshot.repoId === repoStore.activeRepoId
          ? repoStore.snapshot
          : null;
      void undoStore.refreshUndoPreview({
        baselineStateVersion: activeSnap?.stateVersion ?? null,
        baselineIndexVersion: activeSnap?.indexVersion ?? null,
      });
    }}
    onCancel={() => {
      undoStore.closeUndoPreview();
      ui.activeToolbarController?.clearActionDedup?.('edit.undo');
    }}
  />
{/if}

{#if ui.settingsOpen}
  <SettingsDrawer
    settingsTab={ui.settingsTab}
    repoIdentitySaving={ui.repoIdentitySaving}
    aiRecoveryBlocked={shellDerived.aiRecoveryBlocked}
    aiConfigState={ui.aiConfigState}
    {settingsStore}
    repoId={repoStore.activeRepoId}
    activeRepoLabel={shellDerived.activeRepoLabel}
    inert={shellDerived.isModalOpen}
    onSelectTab={(tab) => {
      ui.settingsTab = tab;
    }}
    onRequestClose={() => {
      ui.settingsOpen = false;
    }}
    onNotice={(notice) => {
      ui.setShellNotice(notice);
    }}
    onAiSaved={(savedAi) => {
      void aiConfigController.handleUserExplicitAiSave(savedAi);
    }}
    onAiReset={(resetAi) => {
      void aiConfigController.handleUserResetAi(resetAi);
    }}
    onApiKeyChange={() => {
      void aiConfigController.handleUserApiKeyChange();
    }}
    onIdentitySaved={bookmarkClone.handleRepoIdentitySaved}
    onIdentityRecover={repoPipeline.handleRepoIdentityRecover}
    onIdentitySavingChange={(saving) => {
      ui.repoIdentitySaving = saving;
    }}
  />
{/if}
