import type { CommandErrorCode } from '$lib/ipc';
import type { DraftStore } from '$stores/draft.svelte';

// AI 流式生成与 Activity 面板任务协同器（10E P0-06 / 10I P0-09）。
// 最小结构化类型与 Activity.svelte 公开契约保持兼容（TS 模块无法直接命名导入 .svelte 导出）。

/** 活动任务只读快照（与 ActivityTaskRecord 兼容） */
export interface ActivityTaskRecord {
  taskId: string;
  operationId: string;
  requestId: string | null;
  repoId: string | null;
  title: string;
  operationType: string;
  status: 'running' | 'completed' | 'conflict' | 'failed' | 'cancelled';
  cancellable: boolean;
  cancelling: boolean;
  phase: string | null;
  percent: number | null;
  startedAtMs: number;
  finishedAtMs: number | null;
  durationMs: number;
  errorSummary: string | null;
  errorCode: CommandErrorCode | null;
  exitCode: number | null;
  subscriptionActive: boolean;
}

/** 主壳 AI 协同所需的最小活动控制器接口 */
export interface ActivityController {
  getTask(taskId: string): ActivityTaskRecord | null;
  startTask(input: {
    operationId?: string;
    requestId?: string | null;
    repoId?: string | null;
    title: string;
    operationType: string;
    cancellable?: boolean;
    backendCancellable?: boolean;
    phase?: string | null;
    onCancel?: (task: ActivityTaskRecord) => void | Promise<void>;
    select?: boolean;
  }): ActivityTaskRecord;
  completeTask(taskId: string, input?: { message?: string | null }): boolean;
  failTask(taskId: string, error: unknown): boolean;
  markCancelled(
    taskId: string,
    input?: { message?: string | null; stateVersion?: number | null },
  ): boolean;
  updateProgress(
    taskId: string,
    progress: {
      phase?: string | null;
      percent?: number | null;
      message?: string | null;
      seq?: number;
    },
  ): boolean;
  appendOutput(
    taskId: string,
    input: { stream: 'stdout' | 'stderr' | 'system'; text: string },
  ): boolean;
}

  /** AI 生成与 Activity 面板任务协同器入参（10E P0-06 / 10I P0-09，供 App.svelte 与测试共用真实生产回调） */
  export interface AiActivityCoordinatorOptions {
    draft: DraftStore;
    activity: ActivityController;
  }

  /** AI 生成与 Activity 面板任务协同器接口 */
  export interface AiActivityCoordinator {
    trackGeneration(request: {
      repoId: string;
      requestId: string;
      operationId: string;
    }): ActivityTaskRecord;
    reconcile(): void;
    getTrackedCount(): number;
    dispose(): void;
  }

  /**
   * 创建 AI 流式生成与 Activity 任务的生产级协同器（10E P0-06 / 10I P0-09）：
   * - 订阅 draftStore 终态与取消生命周期事件，通过真实生产回调收口 Activity；
   * - `uninvoked` 取消在本地直接收口为 `cancelled`；
   * - `in_flight` 取消保持 Channel 接收真实终态，直至收到后端 `completed` / `failed` / `cancelled` 帧
   *   或后端 `ai_cancel_generation` 确认取消，彻底杜绝 Activity 永久停留在 `running`；
   * - 底层取消短暂失败（且后端尚未交付终态）时保持任务可重试，绝不虚假标为已取消。
   */
  export function createAiActivityCoordinator(
    options: AiActivityCoordinatorOptions,
  ): AiActivityCoordinator {
    const { draft, activity } = options;

    interface TrackedAiActivityTask {
      taskId: string;
      requestId: string;
      operationId: string;
      repoId: string;
      lastLoggedPhase: string | null;
      lastLoggedAttempts: number;
    }

    const trackedTasks = new Map<string, TrackedAiActivityTask>();
    let disposed = false;

    const makeTupleKey = (requestId: string, operationId: string): string =>
      `${requestId}::${operationId}`;

    function reconcile(): void {
      if (disposed || trackedTasks.size === 0) {
        return;
      }

      for (const [tupleKey, tracked] of Array.from(trackedTasks.entries())) {
        const task = activity.getTask(tracked.taskId);
        if (
          task === null ||
          task.requestId !== tracked.requestId ||
          task.operationId !== tracked.operationId ||
          task.status !== 'running'
        ) {
          trackedTasks.delete(tupleKey);
          continue;
        }

        const terminal = draft.getRequestTerminal(tracked.requestId);
        if (terminal !== null && terminal.operationId === tracked.operationId) {
          if (terminal.terminal === 'completed') {
            activity.completeTask(tracked.taskId, {
              message: 'AI 提交信息生成完成',
            });
            trackedTasks.delete(tupleKey);
            continue;
          }
          if (terminal.terminal === 'failed') {
            activity.failTask(
              tracked.taskId,
              terminal.error ?? 'AI 提交信息生成失败',
            );
            trackedTasks.delete(tupleKey);
            continue;
          }
        }

        const lifecycle = draft.getCancelLifecycle(tracked.requestId);
        if (
          lifecycle !== null &&
          (lifecycle.operationId === null || lifecycle.operationId === tracked.operationId)
        ) {
          if (
            lifecycle.phase === 'cancelled' &&
            (lifecycle.backendConfirmed || lifecycle.cancelledBeforeInvoke === true)
          ) {
            activity.markCancelled(tracked.taskId, {
              message:
                lifecycle.cancelledBeforeInvoke === true
                  ? 'AI 提交信息生成在派发前已取消'
                  : 'AI 提交信息生成已取消',
            });
            trackedTasks.delete(tupleKey);
            continue;
          }

          if (
            lifecycle.phase === 'cancelling' &&
            (tracked.lastLoggedPhase !== 'cancelling' ||
              tracked.lastLoggedAttempts !== lifecycle.attempts)
          ) {
            tracked.lastLoggedPhase = 'cancelling';
            tracked.lastLoggedAttempts = lifecycle.attempts;
            activity.updateProgress(tracked.taskId, {
              phase: 'cancelling',
              message: '已停止更新草稿预览，正在等待底层终态或确认取消 AI 生成...',
            });
            continue;
          }

          if (
            lifecycle.phase === 'cancel_failed' &&
            (tracked.lastLoggedPhase !== 'cancel_failed' ||
              tracked.lastLoggedAttempts !== lifecycle.attempts)
          ) {
            tracked.lastLoggedPhase = 'cancel_failed';
            tracked.lastLoggedAttempts = lifecycle.attempts;
            const errDetail = lifecycle.error
              ? `[${lifecycle.error.code}] ${lifecycle.error.message}`
              : '未知底层取消错误';
            activity.updateProgress(tracked.taskId, {
              phase: 'cancel_failed',
            });
            activity.appendOutput(tracked.taskId, {
              stream: 'stderr',
              text: `底层取消 AI 生成失败（可重试取消）：${errDetail}`,
            });
          }
        }
      }
    }

    const unsubscribeDraft = draft.subscribeAiLifecycle(() => {
      reconcile();
    });

    function trackGeneration(request: {
      repoId: string;
      requestId: string;
      operationId: string;
    }): ActivityTaskRecord {
      const task = activity.startTask({
        operationId: request.operationId,
        requestId: request.requestId,
        repoId: request.repoId,
        title: 'AI Commit Message Generation',
        operationType: 'ai_generate',
        cancellable: true,
        phase: 'streaming',
        onCancel: async (taskRecord) => {
          const targetReqId = taskRecord.requestId;
          if (targetReqId === null || targetReqId.trim().length === 0) {
            return;
          }
          const cancelResult =
            draft.activeStream?.requestId === targetReqId && draft.isGenerating
              ? await draft.stopAiGeneration('user_cancel')
              : await draft.retryCancelAiGeneration(targetReqId);
          reconcile();
          if (!cancelResult.ok) {
            // 抛出底层失败错误，令 Activity 还原 cancelling=false 并保持该任务可重试，绝不虚假标为已取消
            throw (
              cancelResult.error ?? {
                code: 'Internal',
                message: '底层取消 AI 生成请求失败，请稍后重试取消。',
                retryable: true,
                details: {
                  requestId: targetReqId,
                  operationId: taskRecord.operationId,
                },
              }
            );
          }
        },
        select: false,
      });
      const tupleKey = makeTupleKey(request.requestId, request.operationId);
      trackedTasks.set(tupleKey, {
        taskId: task.taskId,
        requestId: request.requestId,
        operationId: request.operationId,
        repoId: request.repoId,
        lastLoggedPhase: 'streaming',
        lastLoggedAttempts: 0,
      });
      reconcile();
      return task;
    }

    function dispose(): void {
      if (disposed) {
        return;
      }
      disposed = true;
      unsubscribeDraft();
      trackedTasks.clear();
    }

    return {
      trackGeneration,
      reconcile,
      getTrackedCount(): number {
        return trackedTasks.size;
      },
      dispose,
    };
  }
