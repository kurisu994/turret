// 主壳远端同步/后端操作取消协调（P2-02 / C-R1-P1-09）。
import { normalizeCommandError, type CommandError } from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import type { ActivityController } from './activity-types';
import { generateUniqueOperationId } from './operation-id';
import type { RepoOperationState } from './repo-operation-state.svelte';

/** 取消协调可选作用域校验参数 */
export interface CancelActiveSyncOptions {
  /** 显式期望的仓库选择代次（传入时必须与当前活跃会话及目标操作发起代次一致） */
  expectedGeneration?: number | null;
}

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
   * 取消当前进行中的远端同步操作（R1-P1-03 / C-R1-P1-09 / P2-02 / r2d）：
   * - 取消前无条件核对发起仓库、当前活跃仓库、选择代次与操作 ID，任何入口（工具栏、底栏或 Activity 抽屉）
   *   均不得向非当前仓或旧代次操作派发取消 IPC；
   * - 取消回执返回后再次核对当前活跃仓库、选择代次与操作 ID：切仓或 A→B→A 回切后迟到的取消失败
   *   绝不向新代次底栏或外置反馈条写入 lastError，仅复位原操作 cancelling 并将诊断追加至 Activity。
   */
  async function cancelActiveSyncOperation(
    requestedOperationId?: string | null,
    explicitRepoId?: string | null,
    options?: CancelActiveSyncOptions,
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

    const opGeneration =
      typeof currentSync.selectionGeneration === 'number'
        ? currentSync.selectionGeneration
        : null;
    const expectedGeneration =
      typeof options?.expectedGeneration === 'number'
        ? options.expectedGeneration
        : null;

    // 取消前无条件严格校验当前活跃仓库与选择代次一致，杜绝后台绕过向旧代次操作发取消 IPC
    if (repoStore.activeRepoId !== targetRepoId) {
      return false;
    }
    const activeGen = repoStore.selectionGeneration;
    if (opGeneration !== null && opGeneration !== activeGen) {
      return false;
    }
    if (expectedGeneration !== null && expectedGeneration !== activeGen) {
      return false;
    }
    if (
      expectedGeneration !== null &&
      opGeneration !== null &&
      opGeneration !== expectedGeneration
    ) {
      return false;
    }

    const taskBinding = repoOperationState.getSyncTaskBinding(targetRepoId);
    const targetTaskId =
      taskBinding !== undefined && taskBinding.operationId === targetOpId
        ? taskBinding.taskId
        : null;

    repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
      prev.operationId === targetOpId &&
      (opGeneration === null || prev.selectionGeneration === opGeneration)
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
    const isStillCurrentSession =
      repoStore.activeRepoId === targetRepoId &&
      (opGeneration === null || repoStore.selectionGeneration === opGeneration);
    const cancelErrorToken = isStillCurrentSession
      ? generateUniqueOperationId('sync-cancel-err')
      : null;

    repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
      prev.operationId === targetOpId &&
      (opGeneration === null || prev.selectionGeneration === opGeneration)
        ? isStillCurrentSession
          ? {
              ...prev,
              cancelling: false,
              lastError: normalized,
              lastErrorToken: cancelErrorToken,
            }
          : {
              ...prev,
              cancelling: false,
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
