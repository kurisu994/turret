// 仓库写操作执行：进行中操作出口、暂存/取消暂存与提交，统一接入 Activity 真实取消闭环与按仓忙碌态。
import {
  IPC_COMMANDS,
  invokeCommand,
  invokeRepoOperationExit,
  normalizeCommandError,
  type CommitRequest,
  type RepoOperationExitActionKind,
  type RepoSnapshot,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import type { ActivityController } from './activity-types';
import type { RepoOperationState } from './repo-operation-state.svelte';

/** 仓库写操作控制器显式依赖 */
export interface RepoWriteOperationsDeps {
  activityController: ActivityController;
  repoOperationState: RepoOperationState;
  invokeCancelBackendOperation: (operationId: string, repoId: string | null) => Promise<void>;
  isSameActiveRepoSession: (repoId: string, capturedGen: number) => boolean;
  rescanRepoSnapshot: (repoId: string) => Promise<RepoSnapshot>;
  syncStoresAfterSnapshotApplied: (
    nextSnap: RepoSnapshot,
    switchedRepo: boolean,
    options?: { skipRefsReload?: boolean },
  ) => void;
  nextOperationId: (prefix: string) => string;
}

/** 创建仓库写操作控制器 */
export function createRepoWriteOperations(deps: RepoWriteOperationsDeps) {
  const {
    activityController,
    repoOperationState,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    rescanRepoSnapshot,
    syncStoresAfterSnapshotApplied,
  } = deps;

  /** 执行进行中仓库操作出口（Continue / Skip / Abort）：接入后端真实 execute_operation_exit 与按仓隔离忙碌态 */
  async function runRepoOperationExit(
    action: RepoOperationExitActionKind,
  ): Promise<void> {
    const snap = repoStore.snapshot;
    if (!snap || snap.operationKind === 'None') {
      return;
    }
    if (action === 'continue' && !snap.allowedActions.canContinueOperation) {
      return;
    }
    if (
      action === 'skip' &&
      (snap.operationKind === 'Merging' || !snap.allowedActions.canSkipOperation)
    ) {
      return;
    }
    if (action === 'abort' && !snap.allowedActions.canAbortOperation) {
      return;
    }

    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const operationId = deps.nextOperationId(`operation-${action}`);
    const labelMap: Record<RepoOperationExitActionKind, string> = {
      continue: 'Continue Operation',
      skip: 'Skip Operation Step',
      abort: 'Abort Operation',
    };
    const cancellable = action !== 'abort';

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `${labelMap[action]} (${snap.operationKind})`,
      operationType: 'operation_exit',
      cancellable,
      backendCancellable: cancellable,
      onCancel: cancellable
        ? () => invokeCancelBackendOperation(operationId, targetRepoId)
        : undefined,
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      await invokeRepoOperationExit({
        repoId: targetRepoId,
        action,
        operationId,
        expectedStateVersion: snap.stateVersion,
        expectedIndexVersion: snap.indexVersion,
      });
      const rescanned = await rescanRepoSnapshot(targetRepoId);
      activityController.completeTask(task.taskId, {
        message: `${labelMap[action]} 完成 (state v${rescanned.stateVersion})`,
      });
    } catch (err) {
      const normalized = normalizeCommandError(err);
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 重扫失败不阻断已取消终态收口
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          repoStore.setError(normalized);
        }
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 执行暂存或取消暂存操作：按 operationId 接入 Activity 真实后端取消闭环，取消或失败后完成仓库重扫再落定终态 */
  async function runStageOrUnstagePaths(
    kind: 'stage' | 'unstage',
    paths: string[],
  ): Promise<void> {
    const snap = repoStore.snapshot;
    if (!snap || paths.length === 0) {
      return;
    }
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const operationId = deps.nextOperationId(kind);
    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `${kind === 'stage' ? 'Stage' : 'Unstage'} (${paths.length} file${paths.length > 1 ? 's' : ''})`,
      operationType: kind,
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const command =
        kind === 'stage'
          ? IPC_COMMANDS.REPO_STAGE_PATHS
          : IPC_COMMANDS.REPO_UNSTAGE_PATHS;
      const nextSnap = await invokeCommand(command, {
        request: {
          repoId: targetRepoId,
          paths,
          operationId,
          expectedStateVersion: snap.stateVersion,
          expectedIndexVersion: snap.indexVersion,
        },
      });
      if (
        isSameActiveRepoSession(targetRepoId, capturedGen) &&
        repoStore.applySnapshot(nextSnap, { generation: capturedGen })
      ) {
        syncStoresAfterSnapshotApplied(nextSnap, false);
      }
      activityController.completeTask(task.taskId, {
        message: `${kind === 'stage' ? '暂存' : '取消暂存'}完成 (state v${nextSnap.stateVersion})`,
      });
    } catch (err) {
      const normalized = normalizeCommandError(err);
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 重扫失败不阻断已取消终态收口，保留后端回报版本号
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 执行生产提交流程：将 repo_commit 的 operationId 绑定至 Activity 真实取消路径，按仓隔离忙碌态 */
  async function executeRepoCommit(request: CommitRequest): Promise<RepoSnapshot> {
    const capturedGen = repoStore.selectionGeneration;
    const task = activityController.startTask({
      operationId: request.operationId,
      repoId: request.repoId,
      title: request.amend ? 'Git Commit (Amend)' : 'Git Commit',
      operationType: 'commit',
      cancellable: true,
      backendCancellable: true,
      phase: 'running hooks & commit',
      onCancel: () => invokeCancelBackendOperation(request.operationId, request.repoId),
      select: true,
    });

    repoOperationState.setInFlightWriteOp(request.repoId, request.operationId);
    try {
      const committedSnap = await invokeCommand(IPC_COMMANDS.REPO_COMMIT, { request });
      activityController.completeTask(task.taskId, {
        message: `提交成功 (state v${committedSnap.stateVersion})`,
      });
      return committedSnap;
    } catch (err) {
      const normalized = normalizeCommandError(err);
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(request.repoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(request.repoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 重扫异常时沿用后端回传的最新状态版本
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoOperationState.clearInFlightWriteOp(request.repoId, request.operationId);
    }
  }

  return {
    runRepoOperationExit,
    runStageOrUnstagePaths,
    executeRepoCommit,
  };
}
