// 远端同步（Fetch / Pull / Push / 取消）与 Toolbar Sync/Push 触发适配器统一装配（11C）。
import type { CommandError, SyncOperationResponse } from '$lib/ipc';
import type { PushTriggerPayload } from '../components/toolbar/Push.types';
import type {
  SyncFetchTriggerPayload,
  SyncPullTriggerPayload,
} from '../components/toolbar/Sync.types';
import type { ActivityController } from './activity-types';
import { createForcePushOperations } from './force-push-operations';
import type { RepoOperationState } from './repo-operation-state.svelte';
import type { ShellDerivedState } from './shell-derived.svelte';
import type { ShellRepoPipeline } from './shell-repo-pipeline';
import type { ShellViewState } from './shell-view-state.svelte';
import { createSyncCancellation } from './sync-cancellation';
import { createSyncOperations } from './sync-operations';
import type { createSyncOperationChannel } from './sync-stream-channel';

/** 远端同步操作域装配显式依赖 */
export interface ShellSyncOperationsDeps {
  ui: ShellViewState;
  derived: ShellDerivedState;
  repoOperationState: RepoOperationState;
  activityController: ActivityController;
  repoPipeline: ShellRepoPipeline;
  switchToWorkingCopyView: () => void;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  redactActivityText: (text: string) => string;
  invokeCancelBackendOperation: (
    operationId: string,
    repoId: string | null,
  ) => Promise<void>;
  /** 可选同步通道构造器（缺省使用生产默认实现，供通道初始化竞态测试注入屏障） */
  createSyncChannel?: typeof createSyncOperationChannel;
}

/** 装配同步取消、同步执行控制器与 Toolbar Sync/Push 回调适配 */
export function createShellSyncOperations(deps: ShellSyncOperationsDeps) {
  const { ui, derived, repoPipeline } = deps;

  const syncCancellation = createSyncCancellation({
    activityController: deps.activityController,
    sanitizeToolbarError: deps.sanitizeToolbarError,
    invokeCancelBackendOperation: deps.invokeCancelBackendOperation,
    repoOperationState: deps.repoOperationState,
  });

  const syncOps = createSyncOperations({
    activityController: deps.activityController,
    sanitizeToolbarError: deps.sanitizeToolbarError,
    redactActivityText: deps.redactActivityText,
    isSameActiveRepoSession: repoPipeline.isSameActiveRepoSession,
    isAnyOperationBusy: () => derived.isAnyOperationBusy,
    isSyncWriteBlocked: () => derived.isSyncWriteBlocked,
    isModalOpen: () => derived.isModalOpen,
    isWorkingCopyDiscardModalOpen: () => derived.isWorkingCopyDiscardModalOpen,
    isSyncBlockingModalOpen: () => derived.isSyncBlockingModalOpen,
    createSyncChannel: deps.createSyncChannel,
    getActiveRepoRefs: () => derived.activeRepoRefs,
    getActivePullStrategy: () => derived.activePullStrategy,
    repoOperationState: deps.repoOperationState,
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    clearSyncNoticeForSession: (params) => ui.clearSyncNoticeForSession(params),
    switchToWorkingCopyView: deps.switchToWorkingCopyView,
    loadRefsForActiveRepo: repoPipeline.loadRefsForActiveRepo,
    loadRefsForActiveRepoWithStatus: repoPipeline.loadRefsForActiveRepoWithStatus,
    rescanRepoSnapshot: repoPipeline.rescanRepoSnapshot,
    rescanRepoSnapshotWithStatus: repoPipeline.rescanRepoSnapshotWithStatus,
    applyTransactionalRepoAndRefs: repoPipeline.applyTransactionalRepoAndRefs,
    cancelActiveSyncOperation: syncCancellation.cancelActiveSyncOperation,
  });

  // W3B-R2-P1-02：安全强推自身在 ForcePushLeaseDialog 内授权提交，仅受忙碌态、恢复锁与除安全强推弹窗之外的其他高危模态阻断
  const isOtherDangerousModalBlockingForcePush = (): boolean =>
    ui.isWorkingCopyDiscardModalOpen() ||
    (ui.isWave3DangerousModalOpen() && !ui.forcePushDialogOpen);

  const forcePushOps = createForcePushOperations({
    activityController: deps.activityController,
    repoOperationState: deps.repoOperationState,
    sanitizeToolbarError: deps.sanitizeToolbarError,
    redactActivityText: deps.redactActivityText,
    isSameActiveRepoSession: repoPipeline.isSameActiveRepoSession,
    isAnyOperationBusy: () => derived.isAnyOperationBusy,
    isSyncWriteBlocked: () =>
      derived.isAnyOperationBusy ||
      derived.activeRepoNeedsRecovery ||
      isOtherDangerousModalBlockingForcePush(),
    isWorkingCopyDiscardModalOpen: isOtherDangerousModalBlockingForcePush,
    createSyncChannel: deps.createSyncChannel,
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    loadRefsForActiveRepo: repoPipeline.loadRefsForActiveRepo,
    rescanRepoSnapshot: repoPipeline.rescanRepoSnapshot,
    applyTransactionalRepoAndRefs: repoPipeline.applyTransactionalRepoAndRefs,
    cancelActiveSyncOperation: syncCancellation.cancelActiveSyncOperation,
  });

  /** Sync.svelte Fetch 按钮触发回调（严格透传 payload.prune === false；强推不确定态恢复期优先核验原强推目标远端，W3B-R1-P1-05） */
  async function handleToolbarSyncFetch(
    payload: SyncFetchTriggerPayload,
  ): Promise<SyncOperationResponse | null> {
    const verificationRemote = derived.activeRepoCanVerifyRemoteFetch
      ? derived.activeRepoRecoveryVerificationRemoteName
      : null;
    return await syncOps.runSyncFetch({
      remoteName: verificationRemote ?? payload.remoteName,
      prune: payload.prune,
      allowDuringForcePushRecovery: derived.activeRepoCanVerifyRemoteFetch,
    });
  }

  /** Sync.svelte Pull 按钮触发回调（C-R1-P1-01：普通 Pull 保持 remoteName/branchName 为 null 尊重异名上游） */
  async function handleToolbarSyncPull(
    payload: SyncPullTriggerPayload,
  ): Promise<SyncOperationResponse | null> {
    syncOps.handlePullStrategyChange(payload.strategy);
    return await syncOps.runSyncPull({
      remoteName: payload.remoteName ?? null,
      branchName: payload.branchName ?? null,
      strategy: payload.strategy,
    });
  }

  /** Push.svelte Push / 显式 Publish 按钮触发回调（C-R1-P0-03：普通 Push 恒传 remoteName: null） */
  async function handleToolbarSyncPush(
    payload: PushTriggerPayload,
  ): Promise<SyncOperationResponse | null> {
    return await syncOps.runSyncPush({
      remoteName: null,
      explicitRemote: false,
      branchName: payload.publish ? (payload.branchName ?? null) : null,
      setUpstream: payload.setUpstream,
      publish: payload.publish,
    });
  }

  return {
    runSyncFetch: syncOps.runSyncFetch,
    runSyncPull: syncOps.runSyncPull,
    runSyncPush: syncOps.runSyncPush,
    executeForcePushWithLease: forcePushOps.executeForcePushWithLease,
    handlePullStrategyChange: syncOps.handlePullStrategyChange,
    handleDismissSyncError: syncOps.handleDismissSyncError,
    handleRequestPullAfterNff: syncOps.handleRequestPullAfterNff,
    cancelActiveSyncOperation: syncCancellation.cancelActiveSyncOperation,
    handleToolbarSyncFetch,
    handleToolbarSyncPull,
    handleToolbarSyncPush,
  };
}

/** 远端同步操作域装配返回类型 */
export type ShellSyncOperations = ReturnType<typeof createShellSyncOperations>;
