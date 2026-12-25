// 主壳远端同步/后端操作取消协调（P2-02 / C-R1-P1-09）。
import { normalizeCommandError, type CommandError } from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import type { ActivityController } from './activity-types';
import type { RepoOperationState } from './repo-operation-state.svelte';

/** 取消协调显式依赖 */
export interface SyncCancellationDeps {
  activityController: ActivityController;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  invokeCancelBackendOperation: (operationId: string, repoId: string | null) => Promise<void>;
  repoOperationState: RepoOperationState;
}

/** 创建同步取消协调器 */
export function createSyncCancellation(deps: SyncCancellationDeps) {
  const { activityController, sanitizeToolbarError, invokeCancelBackendOperation, repoOperationState } = deps;
  /**
   * 壳级后端操作取消封装（P2-02）：
   * 拒绝或异常时统一返回 `false`，成功发出取消请求返回 `true`，与 Sync.svelte / Push.svelte 取消失败回执严格对齐。
   */
  async function requestCancelBackendOperation(
    operationId: string,
    repoId: string | null = null,
  ): Promise<{ ok: boolean; error: CommandError | null }> {
    try {
      const result: unknown = await invokeCancelBackendOperation(operationId, repoId);
      if (result === false) {
        return { ok: false, error: null };
      }
      return { ok: true, error: null };
    } catch (err) {
      return {
        ok: false,
        error: sanitizeToolbarError(normalizeCommandError(err)),
      };
    }
  }

  /**
   * 取消当前进行中的远端同步操作（R1-P1-03 / C-R1-P1-09 / P2-02）：
   * 经既有 `operation.cancel:<operationId>` 通知后端取消；按仓库隔离定位目标操作，
   * 绝不提前伪造已取消终态，拒绝或异常时复位 `cancelling` 并明确返回 `false`。
   */
  async function cancelActiveSyncOperation(
    requestedOperationId?: string | null,
    explicitRepoId?: string | null,
  ): Promise<boolean> {
    const targetRepoId = explicitRepoId ?? repoStore.activeRepoId;
    if (targetRepoId === null) {
      return false;
    }
    const currentSync = repoOperationState.getStoredSyncActivity(targetRepoId);
    if (!currentSync || !currentSync.active || currentSync.operationId === null || currentSync.cancelling) {
      return false;
    }
    const targetOpId = currentSync.operationId;
    if (
      typeof requestedOperationId === 'string' &&
      requestedOperationId.trim().length > 0 &&
      requestedOperationId.trim() !== targetOpId
    ) {
      return false;
    }
    const taskBinding = repoOperationState.getSyncTaskBinding(targetRepoId);
    const targetTaskId =
      taskBinding !== undefined && taskBinding.operationId === targetOpId
        ? taskBinding.taskId
        : null;

    repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
      prev.operationId === targetOpId
        ? {
            ...prev,
            cancelling: true,
            phase: 'Cancelling',
            message: '正在取消远端同步操作，等待底层退出与状态重扫...',
          }
        : prev,
    );
    if (targetTaskId !== null) {
      activityController.updateProgress(targetTaskId, {
        phase: 'cancelling',
        message: '正在请求取消远端同步操作...',
      });
    }

    const cancelResult = await requestCancelBackendOperation(targetOpId, targetRepoId);
    if (cancelResult.ok) {
      return true;
    }

    const normalized = cancelResult.error ?? {
      code: 'Internal',
      message: '取消远端同步请求未能生效，请重试。',
      retryable: true,
      details: null,
    };
    repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
      prev.operationId === targetOpId
        ? {
            ...prev,
            cancelling: false,
            lastError: normalized,
          }
        : prev,
    );
    if (targetTaskId !== null) {
      activityController.appendOutput(targetTaskId, {
        stream: 'stderr',
        text: `取消同步请求失败 [${normalized.code}]：${normalized.message}`,
      });
    }
    return false;
  }


  return { requestCancelBackendOperation, cancelActiveSyncOperation };
}
