// 应用壳工作流所需的最小 Activity 控制器结构化契约（与 Activity.svelte 公开接口兼容）。
import type { CommandErrorCode, RepoOperationKind, RepoSnapshot } from '$lib/ipc';

/** 活动任务状态（conflict 表示操作进入可恢复冲突中间态，非失败） */
export type ActivityTaskStatus =
  | 'running'
  | 'completed'
  | 'conflict'
  | 'failed'
  | 'cancelled';

/** 单个活动任务只读快照（与 ActivityTaskRecord 字段兼容） */
export interface ActivityTaskRecord {
  taskId: string;
  operationId: string;
  requestId: string | null;
  repoId: string | null;
  selectionGeneration?: number | null;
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
  /** 冲突任务对应的进行中操作类型（如 Merging / Rebasing），用于防止跨操作类型复活旧冲突任务（R3-P2-06） */
  conflictOperationKind?: RepoOperationKind | null;
  subscriptionActive: boolean;
}

/** 启动活动任务入参（兼容 Activity.svelte） */
export interface StartActivityTaskInput {
  operationId?: string;
  requestId?: string | null;
  repoId?: string | null;
  selectionGeneration?: number | null;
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
  markConflict(
    taskId: string,
    error: unknown,
    input?: {
      message?: string | null;
      exitCode?: number | null;
      finishedAtMs?: number;
      snapshotStateVersion?: number | null;
      snapshotIndexVersion?: number | null;
      operationKind?: RepoOperationKind | null;
      stale?: boolean;
    },
  ): boolean;
  failTask(
    taskId: string,
    error: unknown,
    input?: { exitCode?: number | null; finishedAtMs?: number },
  ): boolean;
  markCancelled(
    taskId: string,
    input?: { message?: string | null; stateVersion?: number | null },
  ): boolean;
  /** 判断某仓库快照是否已严格落后于控制器已确认的最新快照版本（R3-P2-06） */
  isRepoSnapshotStale?: (snapshot: RepoSnapshot) => boolean;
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
  /** 同步某仓库的最新快照状态，用于按仓与最新快照独立收敛当前待解决冲突计数（P2-01 / W3B-R1-P1-08） */
  syncRepoSnapshot?: (
    snapshot: RepoSnapshot | null,
    options?: { setActive?: boolean; selectionGeneration?: number | null },
  ) => void;
  /** 切换当前活跃仓库 ID 及可选选择代次，确保旧仓历史冲突不串入且旧代次同步任务不可取消（P2-01 / r2d） */
  setActiveRepo?: (
    repoId: string | null,
    selectionGeneration?: number | null,
  ) => void;
}
