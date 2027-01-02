// 分支写操作与对话框控制统一装配（11C）：复用同一份 BranchOperationDeps 消除四次重复构造。
import type { CommandError } from '$lib/ipc';
import type { ActivityController } from './activity-types';
import { createBranchDeleteOperations } from './branch-delete-operations';
import { createBranchDialogController } from './branch-dialog-controller';
import { createBranchMergeOperations } from './branch-merge-operations';
import {
  createBranchOperationSupport,
  type BranchOperationDeps,
} from './branch-operation-support';
import { createBranchWriteOperations } from './branch-write-operations';
import type { RepoOperationState } from './repo-operation-state.svelte';
import type { ShellDerivedState } from './shell-derived.svelte';
import type { ShellRepoPipeline } from './shell-repo-pipeline';
import type { ShellViewState } from './shell-view-state.svelte';

/** 分支操作域装配显式依赖 */
export interface ShellBranchOperationsDeps {
  ui: ShellViewState;
  derived: ShellDerivedState;
  repoOperationState: RepoOperationState;
  activityController: ActivityController;
  repoPipeline: ShellRepoPipeline;
  switchToWorkingCopyView: () => void;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  invokeCancelBackendOperation: (
    operationId: string,
    repoId: string | null,
  ) => Promise<void>;
}

/** 装配分支 Create/Checkout/Rename、Delete、Merge/Rebase 与对话框控制器 */
export function createShellBranchOperations(deps: ShellBranchOperationsDeps) {
  const { ui, derived, repoPipeline } = deps;

  const sharedBranchDeps: BranchOperationDeps = {
    activityController: deps.activityController,
    sanitizeToolbarError: deps.sanitizeToolbarError,
    invokeCancelBackendOperation: deps.invokeCancelBackendOperation,
    isSameActiveRepoSession: repoPipeline.isSameActiveRepoSession,
    isAnyOperationBusy: () => derived.isAnyOperationBusy,
    repoOperationState: deps.repoOperationState,
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    setStructuredNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    getHistoryRefName: () => ui.historyRefName,
    setHistoryRefName: (ref) => {
      ui.historyRefName = ref;
    },
    clearSelectedCommitOid: () => {
      ui.selectedCommitOid = null;
    },
    applyTransactionalRepoAndRefs: repoPipeline.applyTransactionalRepoAndRefs,
    loadRefsForActiveRepo: repoPipeline.loadRefsForActiveRepo,
    rescanRepoSnapshot: repoPipeline.rescanRepoSnapshot,
    refreshUndoStateForSession: repoPipeline.refreshUndoStateForSession,
    switchToWorkingCopyView: deps.switchToWorkingCopyView,
    closeAllBranchDialogs: () => {
      ui.resetBranchCreateDialogState();
      ui.branchOpDialog = null;
    },
    clearBranchDefaultStartPoint: () => {
      ui.branchDefaultStartPoint = null;
      ui.branchDefaultStartPointKind = 'auto';
      ui.branchDefaultName = null;
      ui.branchDefaultTrackUpstream = false;
      ui.branchDefaultUpstreamLabel = null;
    },
  };

  const support = createBranchOperationSupport(sharedBranchDeps);
  const writeOps = createBranchWriteOperations(sharedBranchDeps);
  const deleteOps = createBranchDeleteOperations(sharedBranchDeps);
  const mergeOps = createBranchMergeOperations(sharedBranchDeps);

  const dialogController = createBranchDialogController({
    guardBranchRecoveryBlocked: (repoId) =>
      support.guardBranchRecoveryBlocked(repoId),
    isAnyOperationBusy: () => derived.isAnyOperationBusy,
    isCanNewBranchNow: () => derived.canNewBranchNow,
    isCanCreateBranchFromExplicitRefNow: () =>
      derived.canCreateBranchFromExplicitRefNow,
    isCanCheckoutBranchNow: () => derived.canCheckoutBranchNow,
    getActiveRepoRefs: () => derived.activeRepoRefs,
    getActiveLocalBranchNames: () => derived.activeLocalBranchNames,
    getBranchOpDialog: () => ui.branchOpDialog,
    setBranchOpDialog: (dialog) => {
      ui.branchOpDialog = dialog;
    },
    getBranchCreateOpenToken: () => ui.branchCreateOpenToken,
    resetBranchCreateDialogState: () => {
      ui.resetBranchCreateDialogState();
    },
    openBranchCreateDialogState: (params) =>
      ui.openBranchCreateDialogState(params),
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    setStructuredNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    switchToWorkingCopyView: deps.switchToWorkingCopyView,
    sanitizeToolbarError: deps.sanitizeToolbarError,
    isSameActiveRepoSession: repoPipeline.isSameActiveRepoSession,
    executeRenameBranch: writeOps.executeRenameBranch,
    executeDeleteBranch: deleteOps.executeDeleteBranch,
    executeMergeOrRebaseBranch: mergeOps.executeMergeOrRebaseBranch,
    executeCheckoutRef: writeOps.executeCheckoutRef,
  });

  return {
    executeCreateBranch: writeOps.executeCreateBranch,
    executeCheckoutRef: writeOps.executeCheckoutRef,
    openNewBranchDialog: dialogController.openNewBranchDialog,
    openCreateTrackingBranchDialog:
      dialogController.openCreateTrackingBranchDialog,
    handleBranchCreateDialogOpenChange:
      dialogController.handleBranchCreateDialogOpenChange,
    openCheckoutBranchDialog: dialogController.openCheckoutBranchDialog,
    openRenameBranchDialog: dialogController.openRenameBranchDialog,
    openDeleteBranchDialog: dialogController.openDeleteBranchDialog,
    openMergeBranchDialog: dialogController.openMergeBranchDialog,
    openRebaseBranchDialog: dialogController.openRebaseBranchDialog,
    closeBranchOpDialog: dialogController.closeBranchOpDialog,
    handleBranchOpDialogSubmit: dialogController.handleBranchOpDialogSubmit,
  };
}

/** 分支操作域装配返回类型 */
export type ShellBranchOperations = ReturnType<typeof createShellBranchOperations>;
