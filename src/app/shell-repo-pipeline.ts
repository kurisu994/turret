// 仓库快照、引用树、写操作、提交/AI 与分支刷新恢复管线装配（复用现有 src/app/* 控制器）。
import {
  normalizeCommandError,
  type CommandError,
  type RepoSnapshot,
} from '$lib/ipc';
import type { FocusStore } from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import type { ActivityController } from './activity-types';
import type { AiActivityCoordinator } from './ai-activity-coordinator';
import type { AppAiConfigController } from './ai-config';
import { createCommitAiController } from './commit-ai-controller';
import { generateUniqueOperationId } from './operation-id';
import { isRefTreeConsistentWithSnapshot } from './ref-tree';
import type { RepoOperationState } from './repo-operation-state.svelte';
import { createRepoSnapshotController } from './repo-snapshot-controller';
import { createRepoWriteOperations } from './repo-write-operations';
import { createRefsLoader } from './refs-loader';
import type { ShellDerivedState } from './shell-derived.svelte';
import type { ShellViewState } from './shell-view-state.svelte';
import { createSnapshotSyncController } from './snapshot-sync-controller';
import { createWorkingCopyM12Operations } from './working-copy-m12-operations';

/** 仓库快照与写入管线显式依赖 */
export interface ShellRepoPipelineDeps {
  ui: ShellViewState;
  derived: ShellDerivedState;
  focusStore: FocusStore;
  repoOperationState: RepoOperationState;
  activityController: ActivityController;
  aiConfigController: AppAiConfigController;
  aiActivityCoordinator: AiActivityCoordinator;
  cancelVerticalDrag: () => void;
  loadAndRestoreRepoLayout: (
    repoId: string | null,
    targetSelectionEpoch?: number,
  ) => Promise<void>;
  invokeRefreshRepoSnapshot: (repoId: string) => Promise<RepoSnapshot>;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  invokeCancelBackendOperation: (
    operationId: string,
    repoId: string | null,
  ) => Promise<void>;
}

/** 组装仓库快照加载、跨 Store 同步、Git 写入与提交/AI 协同管线 */
export function createShellRepoPipeline(deps: ShellRepoPipelineDeps) {
  const { ui, derived, repoOperationState, activityController } = deps;

  const isSameActiveRepoSession = (
    targetRepoId: string,
    capturedGen: number,
  ): boolean => ui.isSameActiveRepoSession(targetRepoId, capturedGen);

  const refsLoader = createRefsLoader({
    isSameActiveRepoSession,
    getRepoRefs: () => ui.repoRefs,
    setRepoRefs: (refs) => {
      ui.repoRefs = refs;
    },
    bumpHistoryRefreshSeq: () => {
      ui.historyRefreshSeq += 1;
    },
    repoOperationState,
  });

  const snapshotSync = createSnapshotSyncController({
    focusStore: deps.focusStore,
    repoOperationState,
    getHasUpstream: () => derived.hasUpstream,
    getIsAnyOperationBusy: () => derived.isAnyOperationBusy,
    getSelectedFilePath: () => ui.selectedFilePath,
    setSelectedFilePath: (path) => {
      ui.selectedFilePath = path;
    },
    getDiffBasis: () => ui.diffBasis,
    setDiffBasis: (basis) => {
      ui.diffBasis = basis;
    },
    getLastAppliedRepoMeta: () => ui.lastAppliedRepoMeta,
    setLastAppliedRepoMeta: (meta) => {
      ui.lastAppliedRepoMeta = meta;
    },
    cancelVerticalDrag: deps.cancelVerticalDrag,
    resetRefsForRepoSwitch: refsLoader.resetRefsForRepoSwitch,
    bumpHistoryRefreshSeq: () => {
      ui.historyRefreshSeq += 1;
    },
    setHistoryRefName: (ref) => {
      ui.historyRefName = ref;
    },
    setSelectedCommitOid: (oid) => {
      ui.selectedCommitOid = oid;
    },
    resetBranchCreateDialogState: () => {
      ui.resetBranchCreateDialogState();
    },
    setBranchOpDialog: (dialog) => {
      ui.branchOpDialog = dialog;
    },
    getActiveView: () => ui.activeView,
    setActiveView: (view) => {
      ui.activeView = view;
    },
    setBookmarksSnapshot: (snapshot) => {
      ui.bookmarksSnapshot = snapshot;
    },
    setExternalBookmarksSnapshot: (snapshot) => {
      ui.externalBookmarksSnapshot = snapshot;
    },
    getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
    setExternalOpenWindowRegistry: (next) => {
      ui.externalOpenWindowRegistry = next;
    },
    loadRefsForActiveRepo: refsLoader.loadRefsForActiveRepo,
    loadAndRestoreRepoLayout: deps.loadAndRestoreRepoLayout,
  });

  const repoSnapshot = createRepoSnapshotController({
    activityController,
    repoOperationState,
    isSameActiveRepoSession,
    getRepoRefs: () => ui.repoRefs,
    acceptTransactionalRefs: refsLoader.acceptTransactionalRefs,
    syncStoresAfterSnapshotApplied: snapshotSync.syncStoresAfterSnapshotApplied,
    bumpHistoryRefreshSeq: () => {
      ui.historyRefreshSeq += 1;
    },
    getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
    getWindowLabel: () => derived.currentWindowLabel,
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    getPendingManualRefresh: () => ui.pendingManualRefresh,
    setPendingManualRefresh: (next) => {
      ui.pendingManualRefresh = next;
    },
    loadRefsForActiveRepo: refsLoader.loadRefsForActiveRepo,
    nextOperationId: (prefix) => generateUniqueOperationId(prefix),
    invokeRefreshRepoSnapshot: deps.invokeRefreshRepoSnapshot,
  });

  const workingCopyM12 = createWorkingCopyM12Operations({
    activityController,
    repoOperationState,
    invokeCancelBackendOperation: deps.invokeCancelBackendOperation,
    isSameActiveRepoSession,
    rescanRepoSnapshot: repoSnapshot.rescanRepoSnapshot,
    rescanRepoSnapshotWithStatus: repoSnapshot.rescanRepoSnapshotWithStatus,
    syncStoresAfterSnapshotApplied: snapshotSync.syncStoresAfterSnapshotApplied,
    sanitizeToolbarError: deps.sanitizeToolbarError,
    getActiveModalState: () => ({
      anyModalOpen: ui.isModalOpen(),
      hunkDiscardDialogOpen: ui.hunkDiscardDialogOpen,
      fileDiscardDialogOpen: ui.fileDiscardDialogOpen,
      otherModalOpen:
        ui.openQuicklyOpen ||
        ui.pendingCloneRequest !== null ||
        ui.branchCreateDialogOpen ||
        ui.branchOpDialog !== null,
    }),
  });

  const repoWrite = createRepoWriteOperations({
    activityController,
    repoOperationState,
    invokeCancelBackendOperation: deps.invokeCancelBackendOperation,
    isSameActiveRepoSession,
    rescanRepoSnapshot: repoSnapshot.rescanRepoSnapshot,
    syncStoresAfterSnapshotApplied: snapshotSync.syncStoresAfterSnapshotApplied,
    nextOperationId: (prefix) => generateUniqueOperationId(prefix),
    sanitizeToolbarError: deps.sanitizeToolbarError,
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    refreshRepoAfterRecovery: (ctx) => workingCopyM12.refreshRepoForM12(ctx),
    isModalOpen: () => ui.isModalOpen(),
  });

  const commitAi = createCommitAiController({
    aiConfigController: deps.aiConfigController,
    aiActivityCoordinator: deps.aiActivityCoordinator,
    sanitizeToolbarError: deps.sanitizeToolbarError,
    getIsAnyOperationBusy: () => derived.isAnyOperationBusy,
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    handleIncomingSnapshot: repoSnapshot.handleIncomingSnapshot,
    executeRepoCommit: repoWrite.executeRepoCommit,
    rescanRepoSnapshot: repoSnapshot.rescanRepoSnapshot,
    loadRefsForActiveRepo: refsLoader.loadRefsForActiveRepo,
    bumpHistoryRefreshSeq: () => {
      ui.historyRefreshSeq += 1;
    },
  });

  /** 刷新并恢复指定仓库在写后刷新失败后的状态与引用树（C-R1-P1-04 / R6-P1-04 / R6-P1-03 路径 A） */
  async function recoverRepoAfterBranchRefreshFailure(
    repoId: string,
  ): Promise<boolean> {
    const capturedGen = repoStore.selectionGeneration;
    if (!isSameActiveRepoSession(repoId, capturedGen)) {
      return false;
    }
    // R6-P1-03 路径 A：恢复横幅发起刷新恢复的同步时刻立即推进刷新尝试代次，瞬间作废早于本次尝试的旧自动补偿 Diff 确认资格
    const initiatedRefreshAttemptSeq =
      repoOperationState.beginRepoRefreshAttempt(repoId, capturedGen);
    try {
      const rescanResult = await repoSnapshot.rescanRepoSnapshotWithStatus(
        repoId,
        { initiatedRefreshAttemptSeq },
      );
      // R6-P1-04：快照未被当前会话真正接纳或会话已变更时立即中止恢复流程，绝不凭未接纳快照解除任何恢复锁
      if (
        rescanResult.staleSession ||
        !rescanResult.applied ||
        !rescanResult.snapshot ||
        !isSameActiveRepoSession(repoId, capturedGen)
      ) {
        return false;
      }
      const refreshedSnap = rescanResult.snapshot;
      const freshRefs = await refsLoader.loadRefsForActiveRepo(
        repoId,
        capturedGen,
        {
          invalidateHistoryOnRefChange: true,
          snapshotOverride: refreshedSnap,
        },
      );
      if (
        freshRefs !== null &&
        isSameActiveRepoSession(repoId, capturedGen) &&
        isRefTreeConsistentWithSnapshot(refreshedSnap, freshRefs)
      ) {
        // R6-P1-04：引用树加载成功仅允许解除分支级恢复锁，绝不越权执行 scope: 'all' 清除工作副本锁
        repoOperationState.clearRepoNeedsRecovery(repoId, {
          scope: 'branch',
        });
        if (!repoOperationState.isRepoNeedsRecovery(repoId, capturedGen)) {
          repoStore.setError(null);
          ui.setShellNotice({
            level: 'success',
            category: 'success',
            title: '仓库状态已恢复',
            message: `仓库状态与引用树已刷新恢复 (state v${refreshedSnap.stateVersion})，可继续执行分支操作。`,
            nextStep: null,
          });
          return true;
        }
      }
      return false;
    } catch (err) {
      const normalized = deps.sanitizeToolbarError(normalizeCommandError(err));
      if (isSameActiveRepoSession(repoId, capturedGen)) {
        repoStore.setError(normalized);
        ui.setShellNotice({
          level: 'error',
          category: 'error',
          title: '刷新恢复失败',
          message: `刷新恢复失败 [${normalized.code}]：${normalized.message}`,
          nextStep: '请确认仓库目录可访问且无外部 Git 锁后再次点击「刷新恢复」。',
          errorCode: normalized.code,
        });
      }
      return false;
    }
  }

  /** 单仓身份设置触发仓库恢复重扫：经由冻结 repo_get_snapshot 触发 recover_snapshot 并同步最新快照（RES-R1-P1-01） */
  async function handleRepoIdentityRecover(targetRepoId: string): Promise<void> {
    const capturedGen = repoStore.selectionGeneration;
    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      targetRepoId,
      capturedGen,
    );
    const recovered = await repoSnapshot.recoverSnapshotForRepo(targetRepoId);
    if (!ui.isShellMounted || repoStore.activeRepoId !== targetRepoId) {
      return;
    }
    repoSnapshot.handleIncomingSnapshot(recovered, {
      verifiedCurrentWindowOwner: true,
      initiatedLockSeq,
    });
  }

  /** StatusBanner 错误重试回调：恢复阻断态下执行分支刷新恢复，否则重扫仓库快照 */
  async function handleStatusBannerRetryError(): Promise<void> {
    if (repoStore.activeRepoId === null) {
      return;
    }
    if (derived.activeRepoNeedsRecovery) {
      await recoverRepoAfterBranchRefreshFailure(repoStore.activeRepoId);
    } else {
      await repoSnapshot.rescanRepoSnapshot(repoStore.activeRepoId);
    }
  }

  return {
    isSameActiveRepoSession,
    loadRefsForActiveRepo: refsLoader.loadRefsForActiveRepo,
    loadRefsForActiveRepoWithStatus: refsLoader.loadRefsForActiveRepoWithStatus,
    syncStoresAfterSnapshotApplied: snapshotSync.syncStoresAfterSnapshotApplied,
    applyTransactionalRepoAndRefs: repoSnapshot.applyTransactionalRepoAndRefs,
    handleBroadcastSnapshot: repoSnapshot.handleBroadcastSnapshot,
    handleIncomingSnapshot: repoSnapshot.handleIncomingSnapshot,
    handleRefreshRepo: repoSnapshot.handleRefreshRepo,
    rescanRepoSnapshot: repoSnapshot.rescanRepoSnapshot,
    rescanRepoSnapshotWithStatus: repoSnapshot.rescanRepoSnapshotWithStatus,
    runRepoOperationExit: repoWrite.runRepoOperationExit,
    runStageOrUnstagePaths: repoWrite.runStageOrUnstagePaths,
    executeRepoCommit: repoWrite.executeRepoCommit,
    applyHunk: workingCopyM12.applyHunk,
    prepareDiscardFiles: workingCopyM12.prepareDiscardFiles,
    discardFiles: workingCopyM12.discardFiles,
    appendGitignore: workingCopyM12.appendGitignore,
    refreshRepoForM12: workingCopyM12.refreshRepoForM12,
    refreshActiveRepoForM12: workingCopyM12.refreshActiveRepoForM12,
    handleComposerAmendChange: commitAi.handleComposerAmendChange,
    handleToggleAmendAction: commitAi.handleToggleAmendAction,
    handleCommitSuccess: commitAi.handleCommitSuccess,
    handleCommitAction: commitAi.handleCommitAction,
    handleAiGenerateStart: commitAi.handleAiGenerateStart,
    recoverRepoAfterBranchRefreshFailure,
    handleRepoIdentityRecover,
    handleStatusBannerRetryError,
  };
}

/** 仓库快照与写入管线返回类型 */
export type ShellRepoPipeline = ReturnType<typeof createShellRepoPipeline>;
