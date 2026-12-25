// 应用壳工作流所需的最小 Activity 控制器结构化契约（与 Activity.svelte 公开接口兼容）。
import type { CommandErrorCode } from '$lib/ipc';

/** 活动任务状态 */
export type ActivityTaskStatus = 'running' | 'completed' | 'failed' | 'cancelled';

/** 单个活动任务只读快照（与 ActivityTaskRecord 字段兼容） */
export interface ActivityTaskRecord {
  taskId: string;
  operationId: string;
  requestId: string | null;
  repoId: string | null;
  title: string;
  operationType: string;
  status: ActivityTaskStatus;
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

/** 启动活动任务入参（兼容 Activity.svelte） */
export interface StartActivityTaskInput {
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
}

/** 应用壳工作流使用的活动控制器最小接口 */
export interface ActivityController {
  getTask(taskId: string): ActivityTaskRecord | null;
  subscribe(listener: (state: unknown) => void): () => void;
  startTask(input: StartActivityTaskInput): ActivityTaskRecord;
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
  bindTaskCleanup(taskId: string, cleanup: () => void): () => void;
}
