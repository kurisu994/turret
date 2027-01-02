// 仓库快照、引用树、写操作、提交/AI 与分支刷新恢复管线装配（复用现有 src/app/* 控制器）。
import {
  normalizeCommandError,
  type CommandError,
  type RepoSnapshot,
} from '$lib/ipc';
import type { FocusStore } from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import { undoStore } from '$stores/undo.svelte';
import type { ActivityController } from './activity-types';
import type { AiActivityCoordinator } from './ai-activity-coordinator';
import type { AppAiConfigController } from './ai-config';
import { createCommitAiController } from './commit-ai-controller';
import { createHistoryOperations } from './history-operations';
import { generateUniqueOperationId } from './operation-id';
import { isRefTreeConsistentWithSnapshot } from './ref-tree';
import type { RepoOperationState } from './repo-operation-state.svelte';
import { createRepoSnapshotController } from './repo-snapshot-controller';
import { createRepoWriteOperations } from './repo-write-operations';
import { createRefsLoader } from './refs-loader';
import { createRemotesTagsLoader } from './remotes-tags-loader';
import type { ShellDerivedState } from './shell-derived.svelte';
import type { ShellViewState } from './shell-view-state.svelte';
import { createSnapshotSyncController } from './snapshot-sync-controller';
import { createStashOperations } from './stash-operations';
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

  /**
   * 按原仓库与会话代次补发一次撤销栈摘要查询（W1B-R1-P1-02 / P1-01）：
   * - 解决写操作后端先广播快照、后入栈导致同版本快照被单调性跳过而未刷新撤销摘要的竞态窗口；
   * - 仅在仍归属原仓库与原会话代次且当前未处于撤销执行中时发起，防止跨仓污染或干扰正在完成的撤销执行。
   */
  const refreshUndoStateForSession = (
    targetRepoId: string,
    capturedGen: number,
  ): void => {
    if (!isSameActiveRepoSession(targetRepoId, capturedGen)) {
      return;
    }
    if (
      undoStore.activeRepoId !== targetRepoId ||
      undoStore.activeSelectionGeneration !== capturedGen
    ) {
      undoStore.setActiveRepo(targetRepoId, {
        selectionGeneration: capturedGen,
        refresh: false,
      });
    }
    if (undoStore.getRepoState(targetRepoId).executing) {
      return;
    }
    void undoStore.refreshUndoState(targetRepoId);
  };

  /**
   * 撤销执行命中写后恢复/部分恢复/回滚失败错误时接入现有按仓恢复锁与中文告警通知（W1B-R1-P1-01）：
   * - 仅在仍归属原仓库与原会话代次时施加工作副本恢复锁，防止旧会话迟到错误覆盖新会话；
   * - 恢复锁解锁后由恢复刷新链路同步重拉快照与权威撤销栈。
   */
  const markRepoNeedsRecoveryForUndo = (params: {
    readonly repoId: string;
    readonly generation: number;
    readonly reason: string;
    readonly error: CommandError;
    readonly partialRecovery?: boolean;
    readonly headRollbackFailed?: boolean;
  }): void => {
    if (!isSameActiveRepoSession(params.repoId, params.generation)) {
      return;
    }
    repoOperationState.markRepoNeedsRecovery(params.repoId, params.reason, {
      scope: 'working_copy',
      generation: params.generation,
    });
    const title = params.headRollbackFailed
      ? '本地撤销回滚失败（需刷新恢复）'
      : params.partialRecovery
        ? '本地撤销部分恢复（需刷新恢复）'
        : '本地撤销需要刷新恢复';
    ui.setShellNotice({
      level: 'error',
      category: 'error',
      title,
      message: params.reason,
      nextStep:
        '已锁定仓库写入口并清除旧撤销预览，请点击顶部「刷新恢复」或工具栏「刷新」核对仓库与撤销栈最新状态，切勿重复执行已落盘的撤销。',
      errorCode: params.error.code,
    });
  };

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

  const remotesTagsLoader = createRemotesTagsLoader({
    isSameActiveRepoSession,
    setRemotesState: (next) => {
      ui.repoRemotesRepoId = next.repoId;
      if (next.remotes !== null || next.repoId === null || (!next.loading && next.error === null)) {
        ui.repoRemotes = next.remotes;
      }
      ui.repoRemotesStateVersion = next.stateVersion;
      ui.repoRemotesLoading = next.loading;
      ui.repoRemotesError = next.error;
    },
    getRemotesRepoId: () => ui.repoRemotesRepoId,
    getRemotesStateVersion: () => ui.repoRemotesStateVersion,
    setTagsState: (next) => {
      ui.repoTagsRepoId = next.repoId;
      if (next.tags !== null || next.repoId === null || (!next.loading && next.error === null)) {
        ui.repoTags = next.tags;
      }
      ui.repoTagsStateVersion = next.stateVersion;
      ui.repoTagsLoading = next.loading;
      ui.repoTagsError = next.error;
    },
    getTagsRepoId: () => ui.repoTagsRepoId,
    getTagsStateVersion: () => ui.repoTagsStateVersion,
    getVerifyTagSignatures: () => ui.repoTagsVerifySignatures,
    sanitizeError: deps.sanitizeToolbarError,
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
    resetRemotesTagsForRepoSwitch: remotesTagsLoader.resetForRepoSwitch,
    loadRemotesForActiveRepo: remotesTagsLoader.loadRemotesForActiveRepo,
    loadTagsForActiveRepo: remotesTagsLoader.loadTagsForActiveRepo,
    syncUndoForSnapshot: (nextSnap, switchedRepo) => {
      if (switchedRepo) {
        undoStore.setActiveRepo(nextSnap.repoId, {
          selectionGeneration: repoStore.selectionGeneration,
          refresh: true,
          snapshot: nextSnap,
        });
      } else {
        if (
          undoStore.activeRepoId !== nextSnap.repoId ||
          undoStore.activeSelectionGeneration !== repoStore.selectionGeneration
        ) {
          undoStore.setActiveRepo(nextSnap.repoId, {
            selectionGeneration: repoStore.selectionGeneration,
            refresh: false,
            snapshot: nextSnap,
          });
        }
        // W1B-R1-P1-03：收到更新版本快照时立即作废旧预览与覆盖勾选并重新预览；执行期间记录版本推进并跳过中断
        const snapshotUpdate = undoStore.handleRepoSnapshotUpdated(nextSnap, {
          selectionGeneration: repoStore.selectionGeneration,
        });
        if (!snapshotUpdate.skippedWhileExecuting) {
          void undoStore.refreshUndoState(nextSnap.repoId);
        }
      }
    },
    bumpHistoryRefreshSeq: () => {
      ui.historyRefreshSeq += 1;
    },
    bumpStashRefreshSeq: () => {
      ui.stashRefreshSeq += 1;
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
    resetWave4Dialogs: () => {
      ui.resetWave4Dialogs();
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
    loadRemotesForActiveRepo: remotesTagsLoader.loadRemotesForActiveRepo,
    loadTagsForActiveRepo: remotesTagsLoader.loadTagsForActiveRepo,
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
    refreshUndoStateForSession,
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
    refreshUndoStateForSession,
    sanitizeToolbarError: deps.sanitizeToolbarError,
    getActiveModalState: () => ({
      anyModalOpen: ui.isModalOpen(),
      hunkDiscardDialogOpen: ui.hunkDiscardDialogOpen,
      fileDiscardDialogOpen: ui.fileDiscardDialogOpen,
      otherModalOpen:
        ui.openQuicklyOpen ||
        ui.pendingCloneRequest !== null ||
        ui.branchCreateDialogOpen ||
        ui.branchOpDialog !== null ||
        ui.stashSaveDialogOpen ||
        ui.stashDropDialogOpen ||
        ui.revertDialogTarget !== null ||
        ui.resetDialogTarget !== null ||
        ui.revertAbortDialogOpen ||
        ui.forcePushDialogOpen ||
        ui.remoteDialog !== null ||
        ui.tagDialog !== null ||
        undoStore.previewOpen,
    }),
  });

  const stashOps = createStashOperations({
    activityController,
    repoOperationState,
    invokeCancelBackendOperation: deps.invokeCancelBackendOperation,
    isSameActiveRepoSession,
    rescanRepoSnapshot: repoSnapshot.rescanRepoSnapshot,
    syncStoresAfterSnapshotApplied: snapshotSync.syncStoresAfterSnapshotApplied,
    refreshUndoStateForSession,
    bumpStashRefreshSeq: () => {
      ui.stashRefreshSeq += 1;
    },
    bumpHistoryRefreshSeq: () => {
      ui.historyRefreshSeq += 1;
    },
    switchToWorkingCopyView: () => {
      ui.activeView = 'working_copy';
    },
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    sanitizeToolbarError: deps.sanitizeToolbarError,
    nextOperationId: (prefix) => generateUniqueOperationId(prefix),
  });

  const historyOps = createHistoryOperations({
    activityController,
    repoOperationState,
    invokeCancelBackendOperation: deps.invokeCancelBackendOperation,
    isSameActiveRepoSession,
    rescanRepoSnapshot: repoSnapshot.rescanRepoSnapshot,
    loadRefsForActiveRepo: refsLoader.loadRefsForActiveRepo,
    syncStoresAfterSnapshotApplied: snapshotSync.syncStoresAfterSnapshotApplied,
    refreshUndoStateForSession,
    bumpHistoryRefreshSeq: () => {
      ui.historyRefreshSeq += 1;
    },
    switchToWorkingCopyView: () => {
      ui.activeView = 'working_copy';
    },
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    sanitizeToolbarError: deps.sanitizeToolbarError,
    nextOperationId: (prefix) => generateUniqueOperationId(prefix),
    isRevertAbortModalOpen: () => ui.revertAbortDialogOpen,
    isBlockingModalOpen: () => ui.isModalOpen(),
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
    refreshUndoStateForSession,
    bumpHistoryRefreshSeq: () => {
      ui.historyRefreshSeq += 1;
    },
  });

  /** 刷新并恢复指定仓库在写后刷新失败或强推不确定态后的状态与引用树（C-R1-P1-04 / R6-P1-04 / R6-P1-03 路径 A / W3B-R1-P1-05） */
  async function recoverRepoAfterBranchRefreshFailure(
    repoId: string,
  ): Promise<boolean> {
    const capturedGen = repoStore.selectionGeneration;
    if (!isSameActiveRepoSession(repoId, capturedGen)) {
      return false;
    }
    // W4B-R1-P1-05：先确保跨切仓持久未核实远端状态已在当前会话实例化，再采样锁代次与确认需求
    repoOperationState.rehydratePersistentRecoveryForSession?.(
      repoId,
      capturedGen,
    );
    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      repoId,
      capturedGen,
    );
    const needsRemotesConfirm =
      repoOperationState.isWorkingCopyRemotesConfirmationRequired(
        repoId,
        capturedGen,
      );
    // R6-P1-03 路径 A：恢复横幅发起刷新恢复的同步时刻立即推进刷新尝试代次，瞬间作废早于本次尝试的旧自动补偿与旧手动刷新确认资格
    const initiatedRefreshAttemptSeq =
      repoOperationState.beginRepoRefreshAttempt(repoId, capturedGen);
    const manualRefreshBusyToken =
      repoOperationState.beginInFlightManualRefresh(repoId, capturedGen);
    try {
      const rescanResult = await repoSnapshot.rescanRepoSnapshotWithStatus(
        repoId,
        {
          initiatedRefreshAttemptSeq,
          skipRefsReload: true,
          skipMetadataReload: true,
          explicitManualRefresh: true,
        },
      );
      // R6-P1-04 / W3B-R1-P1-05：快照未被当前会话真正接纳、已被更新的刷新尝试取代或会话已变更时立即中止恢复流程，
      // 绝不凭未接纳或已失去确认资格的旧尝试继续发起引用树加载或解除任何恢复锁
      const latestAttemptSeq = repoOperationState.getRepoRefreshAttemptSeq(
        repoId,
        capturedGen,
      );
      if (
        rescanResult.staleSession ||
        !rescanResult.applied ||
        !rescanResult.snapshot ||
        initiatedRefreshAttemptSeq < latestAttemptSeq ||
        !isSameActiveRepoSession(repoId, capturedGen)
      ) {
        rescanResult.flushDeferredBroadcastRefs?.();
        return false;
      }
      const refreshedSnap = rescanResult.snapshot;
      // W4B-R1-P1-05：恢复核验同时等待同批次引用树与远端列表结果，严禁仅靠快照或 void 启动就提前解除恢复锁
      const refsPromise =
        rescanResult.reusedRefsLoad !== null &&
        rescanResult.reusedRefsLoad !== undefined
          ? rescanResult.reusedRefsLoad.promise
          : refsLoader.loadRefsForActiveRepoWithStatus(repoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
              snapshotOverride: refreshedSnap,
            });
      const remotesPromise = remotesTagsLoader.loadRemotesForActiveRepo(
        repoId,
        capturedGen,
        { silentFallbackOnUnsupported: !needsRemotesConfirm },
      );
      void remotesTagsLoader.loadTagsForActiveRepo(repoId, capturedGen);
      const [refsResult, remotesResult] = await Promise.all([
        refsPromise,
        remotesPromise,
      ]);

      const freshRefs = refsResult.status === 'accepted' ? refsResult.refs : null;
      const refsVerified =
        freshRefs !== null &&
        isSameActiveRepoSession(repoId, capturedGen) &&
        (freshRefs.stateVersion === 0 ||
          freshRefs.stateVersion === refreshedSnap.stateVersion) &&
        freshRefs.headOid === refreshedSnap.headOid &&
        isRefTreeConsistentWithSnapshot(refreshedSnap, freshRefs);

      const activeStoreSnap =
        repoStore.snapshot?.repoId === repoId ? repoStore.snapshot : null;
      const storeAdvancedBeyondExpected =
        activeStoreSnap !== null &&
        (activeStoreSnap.stateVersion > refreshedSnap.stateVersion ||
          (activeStoreSnap.stateVersion === refreshedSnap.stateVersion &&
            activeStoreSnap.headOid !== refreshedSnap.headOid));
      const remotesVerified =
        remotesResult.status === 'accepted' &&
        remotesResult.stateVersion === refreshedSnap.stateVersion &&
        !storeAdvancedBeyondExpected &&
        isSameActiveRepoSession(repoId, capturedGen);

      if (refsVerified) {
        // R6-P1-04 / W3B-R1-P1-05：引用树与快照 `(stateVersion, headOid)` 双确认后解除分支锁并原子确认引用树恢复，绝不越权清除未满足 Diff/Remotes 确认的工作副本锁
        repoOperationState.clearRepoNeedsRecovery(repoId, {
          scope: 'branch',
        });
        repoOperationState.recordRepoRefsRecoveryAccepted(repoId, capturedGen, {
          minLockSeq: initiatedLockSeq,
          confirmedRefreshAttemptSeq: initiatedRefreshAttemptSeq,
          expectedStateVersion: refreshedSnap.stateVersion,
          expectedHeadOid: refreshedSnap.headOid,
        });
      }
      if (remotesVerified) {
        // W4B-R1-P1-05：远端列表与对应仓库、会话及快照版本严格一致后才确认远端配置恢复
        repoOperationState.recordRepoRemotesRecoveryAccepted(
          repoId,
          capturedGen,
          {
            minLockSeq: initiatedLockSeq,
            confirmedRefreshAttemptSeq: initiatedRefreshAttemptSeq,
            expectedStateVersion: refreshedSnap.stateVersion,
            expectedHeadOid: refreshedSnap.headOid,
          },
        );
      }

      if (
        isSameActiveRepoSession(repoId, capturedGen) &&
        !repoOperationState.isRepoNeedsRecovery(repoId, capturedGen)
      ) {
        repoStore.setError(null);
        // W1B-R1-P1-01：写后恢复解锁完成后重新同步权威撤销栈，确保与最新快照保持一致
        refreshUndoStateForSession(repoId, capturedGen);
        ui.setShellNotice({
          level: 'success',
          category: 'success',
          title: '仓库状态已恢复',
          message: `仓库状态、引用树与远端配置已刷新恢复 (state v${refreshedSnap.stateVersion})，可继续执行仓库与远端操作。`,
          nextStep: null,
        });
        return true;
      }

      if (
        isSameActiveRepoSession(repoId, capturedGen) &&
        repoOperationState.isRepoNeedsRecovery(repoId, capturedGen)
      ) {
        if (needsRemotesConfirm && !remotesVerified) {
          ui.setShellNotice({
            level: 'warning',
            category: 'partial',
            title: '远端配置核验未完成（恢复锁仍生效）',
            message:
              remotesResult.error !== null
                ? `本地仓库快照已刷新，但远端配置列表核验失败：${remotesResult.error.message}，已继续保持恢复锁。`
                : '本地仓库快照已刷新，但远端配置列表未能按当前版本成功接纳，已继续保持恢复锁。',
            nextStep: '请点击「刷新恢复」重试，待远端配置与引用树均核实完成后再继续写操作。',
          });
        } else if (!refsVerified) {
          ui.setShellNotice({
            level: 'warning',
            category: 'partial',
            title: '引用树核验未完成（恢复锁仍生效）',
            message:
              '本地仓库快照已刷新，但引用树加载失败或未能与最新快照对齐，已继续保持恢复锁。',
            nextStep:
              '请点击「刷新恢复」重试，或通过「Fetch 核对远端」同步最新远端引用状态。',
          });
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
    } finally {
      repoOperationState.endInFlightManualRefresh(
        repoId,
        manualRefreshBusyToken,
      );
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
    loadRemotesForActiveRepo: remotesTagsLoader.loadRemotesForActiveRepo,
    loadTagsForActiveRepo: remotesTagsLoader.loadTagsForActiveRepo,
    acceptTransactionalRemotes: remotesTagsLoader.acceptTransactionalRemotes,
    resetRemotesTagsForRepoSwitch: remotesTagsLoader.resetForRepoSwitch,
    clearRemotesTagsIfRepoMismatch: remotesTagsLoader.clearIfRepoMismatch,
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
    stashOps,
    historyOps,
    handleComposerAmendChange: commitAi.handleComposerAmendChange,
    handleToggleAmendAction: commitAi.handleToggleAmendAction,
    handleCommitSuccess: commitAi.handleCommitSuccess,
    handleCommitAction: commitAi.handleCommitAction,
    handleAiGenerateStart: commitAi.handleAiGenerateStart,
    recoverRepoAfterBranchRefreshFailure,
    handleRepoIdentityRecover,
    handleStatusBannerRetryError,
    refreshUndoStateForSession,
    markRepoNeedsRecoveryForUndo,
  };
}

/** 仓库快照与写入管线返回类型 */
export type ShellRepoPipeline = ReturnType<typeof createShellRepoPipeline>;
