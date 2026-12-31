// 远端同步（Fetch / Pull / Push / 取消）与 Toolbar Sync/Push 触发适配器统一装配（11C）。
import type { CommandError, SyncOperationResponse } from '$lib/ipc';
import type { PushTriggerPayload } from '../components/toolbar/Push.types';
import type {
  SyncFetchTriggerPayload,
  SyncPullTriggerPayload,
} from '../components/toolbar/Sync.types';
import type { ActivityController } from './activity-types';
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
    isWorkingCopyDiscardModalOpen: () => derived.isWorkingCopyDiscardModalOpen,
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

  /** Sync.svelte Fetch 按钮触发回调（严格透传 payload.prune === false） */
  async function handleToolbarSyncFetch(
    payload: SyncFetchTriggerPayload,
  ): Promise<SyncOperationResponse | null> {
    return await syncOps.runSyncFetch({
      remoteName: payload.remoteName,
      prune: payload.prune,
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
