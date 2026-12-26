// 远端同步 IPC 流式通道绑定：进度、鉴权等待、完成、失败与取消帧到 Activity 与按仓同步活动的统一投影。
import {
  createOperationIpcChannel,
  type CommandError,
  type OperationIpcChannel,
  type SyncStreamFrame,
} from '$lib/ipc';
import type { ActivityController } from './activity-types';
import { generateUniqueOperationId } from './operation-id';
import type { RepoOperationState } from './repo-operation-state.svelte';
import { isSyncAuthWaitingPhaseName } from './sync-outcome';

/** 创建同步流式通道所需依赖 */
export interface SyncStreamChannelDeps {
  activityController: ActivityController;
  repoOperationState: RepoOperationState;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  redactActivityText: (text: string) => string;
}

/** 创建并绑定指定同步任务的流式 IPC 通道，帧回调仅更新匹配 operationId 的仓库活动与任务进度 */
export async function createSyncOperationChannel(
  deps: SyncStreamChannelDeps,
  params: {
    operationId: string;
    targetRepoId: string;
    taskId: string;
  },
): Promise<OperationIpcChannel<SyncStreamFrame>> {
  const { activityController, repoOperationState, sanitizeToolbarError, redactActivityText } =
    deps;
  const { operationId, targetRepoId, taskId } = params;
  return await createOperationIpcChannel<SyncStreamFrame>(
    operationId,
    (frame) => {
      if (frame.operationId !== operationId) {
        return;
      }
      switch (frame.kind) {
        case 'progress': {
          const waiting = isSyncAuthWaitingPhaseName(frame.phase);
          const safeMsg =
            frame.message !== null ? redactActivityText(frame.message) : null;
          repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
            prev.operationId === operationId
              ? {
                  ...prev,
                  phase: frame.phase,
                  percent: frame.percent,
                  message: safeMsg,
                  authWaiting: waiting,
                  authPromptHint: waiting
                    ? (safeMsg ?? '正在等待系统凭据助手或 SSH 交互认证完成...')
                    : null,
                }
              : prev,
          );
          activityController.updateProgress(taskId, {
            phase: frame.phase,
            percent: frame.percent,
            message: safeMsg,
            seq: frame.seq,
          });
          break;
        }
        case 'authWaiting': {
          const safeHint = redactActivityText(
            frame.promptHint && frame.promptHint.trim().length > 0
              ? frame.promptHint
              : '正在等待系统凭据助手或 SSH 交互认证完成...',
          );
          repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
            prev.operationId === operationId
              ? {
                  ...prev,
                  phase: 'AuthWaiting',
                  authWaiting: true,
                  authPromptHint: safeHint,
                  message: safeHint,
                }
              : prev,
          );
          activityController.updateProgress(taskId, {
            phase: 'AuthWaiting',
            message: safeHint,
            seq: frame.seq,
          });
          break;
        }
        case 'completed': {
          repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
            prev.operationId === operationId
              ? {
                  ...prev,
                  phase: 'Completed',
                  percent: 100,
                  authWaiting: false,
                  authPromptHint: null,
                }
              : prev,
          );
          break;
        }
        case 'failed': {
          const safeErr = sanitizeToolbarError(frame.error);
          const streamErrorToken = generateUniqueOperationId('sync-stream-err');
          repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
            prev.operationId === operationId
              ? {
                  ...prev,
                  authWaiting: false,
                  authPromptHint: null,
                  lastError: safeErr,
                  lastErrorToken: streamErrorToken,
                }
              : prev,
          );
          break;
        }
        case 'cancelled': {
          repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
            prev.operationId === operationId
              ? {
                  ...prev,
                  phase: 'Cancelled',
                  authWaiting: false,
                  authPromptHint: null,
                }
              : prev,
          );
          break;
        }
      }
    },
  );
}
