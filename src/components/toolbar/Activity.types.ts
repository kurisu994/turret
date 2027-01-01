import {
  IPC_COMMANDS,
  invokeCommand,
  normalizeCommandError,
  type CommandError,
  type CommandErrorCode,
  type IpcChannelLike,
  type IpcEventEnvelope,
  type IpcStreamFrame,
  type RepoOperationKind,
  type RepoSnapshot,
} from '$lib/ipc';
import type { CommitHookOutputEvent } from '$stores/draft.svelte';

/** 单个活动任务默认最大保留输出行数（超出裁剪头部防内存膨胀） */
export const DEFAULT_MAX_LINES_PER_TASK = 1000;

/** 活动历史默认最大保留任务数量 */
export const DEFAULT_MAX_TASKS = 50;

/** 活动任务生命周期状态（conflict 表示合并/变基/同步进入可恢复冲突中间态，非失败） */
export type ActivityTaskStatus =
  | 'running'
  | 'completed'
  | 'conflict'
  | 'failed'
  | 'cancelled';

/** 后端通过 action_dispatch 取消在途操作的动作前缀（与 Rust lib.rs 契约对齐） */
export const BACKEND_OPERATION_CANCEL_PREFIX = 'operation.cancel:';

/** 后端 Hook 输出事件兼容载荷（支持可选显式 stream 字段以优先采信真实流类型） */
export type ActivityHookOutputPayload = CommitHookOutputEvent & {
  stream?: ActivityOutputStream;
};

/** 活动流终态集合（进入终态后立即自动解绑全部监听并拒绝迟到输出） */
export const TERMINAL_ACTIVITY_STATUSES: ReadonlySet<ActivityTaskStatus> = new Set([
  'completed',
  'conflict',
  'failed',
  'cancelled',
]);

/** 活动输出流通道类型（stdout / stderr / system 分色渲染） */
export type ActivityOutputStream = 'stdout' | 'stderr' | 'system';

/** 单条已脱敏的活动输出行 */
export interface ActivityOutputLine {
  id: string;
  seq: number;
  stream: ActivityOutputStream;
  text: string;
  timestampMs: number;
}

/** 单个活动任务的完整只读快照 */
export interface ActivityTaskRecord {
  taskId: string;
  operationId: string;
  requestId: string | null;
  repoId: string | null;
  /** 任务发起时绑定的仓库选择代次（同步任务显式绑定用于防跨代次取消；非同步任务为 null 或省略） */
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
  lines: readonly ActivityOutputLine[];
  truncatedLineCount: number;
  errorSummary: string | null;
  errorCode: CommandErrorCode | null;
  exitCode: number | null;
  /** 冲突任务对应的进行中操作类型（Merging / Rebasing / CherryPicking / Reverting），用于隔离跨操作类型的新冲突（R3-P2-06） */
  conflictOperationKind?: RepoOperationKind | null;
  /** 标识该任务是否仍持有活跃流订阅句柄；终态时强制为 false */
  subscriptionActive: boolean;
}

/** 单个仓库在活动控制器中追踪的冲突周期与快照新鲜度状态（R2-P2-01） */
export interface ActivityRepoConflictState {
  /** 最近同步的权威快照是否包含未解决冲突文件 */
  hasUnresolvedConflicts: boolean;
  /** 最近同步的权威快照是否处于进行中操作（Merging/Rebasing/CherryPicking/Reverting） */
  hasActiveOperation: boolean;
  /** 最近同步的权威快照对应的进行中操作类型（无进行中操作时为 None） */
  activeOperationKind?: RepoOperationKind | null;
  /** 最近同步的快照 stateVersion（无快照时为 null） */
  snapshotStateVersion: number | null;
  /** 最近同步的快照 indexVersion（无快照时为 null） */
  snapshotIndexVersion: number | null;
  /** 发生真实冲突但写后重扫失败、尚未收到更新快照时的待决冲突标记 */
  pendingRescanConflict: boolean;
  /** 记录该次冲突时已知的快照 stateVersion（用于识别外部传入的旧干净快照） */
  conflictRecordedAtStateVersion: number | null;
  /** 记录该次冲突时已知的快照 indexVersion */
  conflictRecordedAtIndexVersion: number | null;
  /** 当前尚未恢复的最新冲突任务 ID；恢复干净或完成 operation_exit 后清空为 null */
  activeConflictTaskId: string | null;
  /** 当前活跃冲突任务对应的操作类型（与新快照进行中操作类型不匹配时禁止沿用或复活旧任务，R3-P2-06） */
  activeConflictOperationKind?: RepoOperationKind | null;
  /** 已确认恢复干净或经操作退出完结的历史冲突任务 ID 列表（禁止跨越恢复边界重新激活历史冲突任务，R3-P2-06） */
  recoveredConflictTaskIds?: readonly string[];
}

/** 冲突任务在活动面板列表与详情中的展示生命周期状态 */
export type ActivityConflictTaskDisplayState =
  | 'active_conflict'
  | 'pending_continue'
  | 'resolved_history';

/** 面向工具栏与状态区展示的活动聚合摘要（严格区分当前未解决冲突、等待 Continue 的进行中操作与历史冲突） */
export interface ActivityTaskSummary {
  runningCount: number;
  conflictCount: number;
  /** 冲突已清零（或无冲突）但当前仓库仍处于等待 Continue 的进行中操作计数 */
  pendingContinueCount?: number;
  failedCount: number;
  completedCount: number;
  cancelledCount: number;
  totalCount: number;
  activeTitle: string | null;
  hasRunning: boolean;
  hasConflict: boolean;
  /** 是否存在冲突已清零、等待 Continue 的进行中操作 */
  hasPendingContinue?: boolean;
  hasFailure: boolean;
}

/** 计算活动摘要时的按仓库上下文（用于切仓隔离、快照新鲜度校验与三态冲突收敛） */
export interface ActivitySummaryContext {
  /** 当前活跃仓库 ID；显式传入时仅统计该仓库当前仍未解决的冲突 */
  activeRepoId?: string | null;
  /** 当前活跃仓库最新快照；提供时结合快照新鲜度与控制器冲突周期状态综合裁决 */
  activeSnapshot?: RepoSnapshot | null;
  /** 兼容旧按 repoId 缓存的布尔冲突表 */
  repoConflictStates?: ReadonlyMap<string, boolean>;
  /** 按 repoId 缓存的完整冲突周期与快照新鲜度追踪表 */
  repoConflictTracking?: ReadonlyMap<string, ActivityRepoConflictState>;
}

/** 活动任务取消能力校验所需的活跃会话上下文 */
export interface ActivityCancelContext {
  /** 当前活跃仓库 ID（显式传入时优先于控制器内记录值） */
  activeRepoId?: string | null;
  /** 当前活跃仓库选择代次（显式传入时优先于控制器内记录值） */
  activeSelectionGeneration?: number | null;
}

/** 启动新活动任务的入参 */
export interface StartActivityTaskInput {
  taskId?: string;
  operationId?: string;
  requestId?: string | null;
  repoId?: string | null;
  /** 可选任务发起时的仓库选择代次（传入时仅允许在同一仓库与同一代次会话中取消） */
  selectionGeneration?: number | null;
  title: string;
  operationType: string;
  /** 是否允许取消（默认严格为 false；即使传 true 也必须同时绑定真实取消回调或后端取消路径） */
  cancellable?: boolean;
  /** 显式声明后端已为该 operationId 注册可取消令牌（经 action_dispatch operation.cancel:<id> 取消） */
  backendCancellable?: boolean;
  phase?: string | null;
  startedAtMs?: number;
  /** 绑定该任务专属的取消回调 */
  onCancel?: ActivityCancelHandler;
  /** 自动选中展示该任务（默认 true） */
  select?: boolean;
}

/** 追加单条活动输出行的入参 */
export interface AppendActivityOutputInput {
  stream: ActivityOutputStream;
  text: string;
  seq?: number;
  timestampMs?: number;
}

/** 任务取消处理器签名 */
export type ActivityCancelHandler = (
  task: ActivityTaskRecord,
) => void | Promise<void>;

/** 活动控制器状态快照 */
export interface ActivityControllerState {
  tasks: readonly ActivityTaskRecord[];
  selectedTaskId: string | null;
  summary: ActivityTaskSummary;
  /** 按 repoId 只读暴露当前冲突周期与快照新鲜度追踪表，确保工具栏与控制器摘要严格一致 */
  repoConflictTracking?: ReadonlyMap<string, ActivityRepoConflictState>;
  activeSubscriptionCount: number;
  disposed: boolean;
}

/** 活动控制器创建配置 */
export interface ActivityControllerOptions {
  maxLinesPerTask?: number;
  maxTasks?: number;
  /** 可选初始活跃仓库 ID */
  activeRepoId?: string | null;
  /** 可注入时钟函数，便于单元测试确定性验证耗时计算 */
  now?: () => number;
  /** 控制器级默认取消处理器 */
  onCancelTask?: ActivityCancelHandler;
}

/** 活动流与取消面板纯控制器接口 */
export interface ActivityController {
  getState(): ActivityControllerState;
  getTask(taskId: string): ActivityTaskRecord | null;
  getTaskByOperationId(operationId: string): ActivityTaskRecord | null;
  getSelectedTask(): ActivityTaskRecord | null;
  getSummary(context?: ActivitySummaryContext): ActivityTaskSummary;
  getActiveRepoId?(): string | null;
  getActiveSelectionGeneration?(): number | null;
  setActiveRepo?(
    repoId: string | null,
    selectionGeneration?: number | null,
  ): void;
  syncRepoSnapshot?(
    snapshot: RepoSnapshot | null,
    options?: { setActive?: boolean; selectionGeneration?: number | null },
  ): void;
  /** 判断给定快照是否严格落后于控制器中该仓库已记录的最新版本水位（R3-P2-06） */
  isRepoSnapshotStale?(snapshot: RepoSnapshot): boolean;
  getActiveSubscriptionCount(taskId?: string): number;
  canCancel(
    taskId: string,
    hasOverrideHandler?: boolean,
    context?: ActivityCancelContext,
  ): boolean;
  subscribe(listener: (state: ActivityControllerState) => void): () => void;
  startTask(input: StartActivityTaskInput): ActivityTaskRecord;
  selectTask(taskId: string | null): boolean;
  appendOutput(taskId: string, input: AppendActivityOutputInput): boolean;
  updateProgress(
    taskId: string,
    progress: {
      phase?: string | null;
      percent?: number | null;
      message?: string | null;
      seq?: number;
    },
  ): boolean;
  ingestStreamFrame(taskId: string, frame: IpcStreamFrame): boolean;
  ingestHookOutputEvent(
    envelope: IpcEventEnvelope<ActivityHookOutputPayload>,
  ): boolean;
  bindTaskCleanup(taskId: string, cleanup: () => void): () => void;
  bindSelectionCleanup(cleanup: () => void): () => void;
  attachIpcChannel(taskId: string, channel: IpcChannelLike<IpcStreamFrame>): () => void;
  subscribeTaskIpcEvent<T = unknown>(
    taskId: string,
    eventName: string,
    handler: (envelope: IpcEventEnvelope<T>) => void,
  ): Promise<() => void>;
  completeTask(
    taskId: string,
    options?: { message?: string | null; exitCode?: number | null; finishedAtMs?: number },
  ): boolean;
  markConflict(
    taskId: string,
    error: CommandError | string | unknown,
    options?: {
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
    error: CommandError | string | unknown,
    options?: { exitCode?: number | null; finishedAtMs?: number },
  ): boolean;
  markCancelled(
    taskId: string,
    options?: {
      message?: string | null;
      finishedAtMs?: number;
      stateVersion?: number | null;
    },
  ): boolean;
  requestCancel(
    taskId: string,
    overrideHandler?: ActivityCancelHandler,
    context?: ActivityCancelContext,
  ): Promise<boolean>;
  clearFinishedTasks(): number;
  dispose(): void;
}

/** 通过冻结 IPC action_dispatch 向后端发送基于 operationId 的真实操作取消指令 */
export async function invokeCancelBackendOperation(
  operationId: string,
  repoId: string | null = null,
): Promise<void> {
  const trimmed = operationId.trim();
  if (trimmed.length === 0) {
    throw normalizeCommandError({
      code: 'InvalidInput',
      message: 'Operation cancellation requires a non-empty operationId.',
      retryable: false,
      details: null,
    });
  }
  await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
    actionId: `${BACKEND_OPERATION_CANCEL_PREFIX}${trimmed}`,
    repoId,
  });
}

/** 判断任务状态是否为终态 */
export function isTerminalActivityStatus(status: ActivityTaskStatus): boolean {
  return TERMINAL_ACTIVITY_STATUSES.has(status);
}

/** 将活动任务状态映射为中文可读标签 */
export function getActivityStatusLabel(status: ActivityTaskStatus): string {
  switch (status) {
    case 'running':
      return '运行中';
    case 'completed':
      return '已完成';
    case 'conflict':
      return '冲突待解决';
    case 'failed':
      return '失败';
    case 'cancelled':
      return '已取消';
  }
}

/** 将毫秒耗时格式化为简洁可读字符串 */
export function formatActivityDuration(durationMs: number): string {
  if (!Number.isFinite(durationMs) || durationMs <= 0) {
    return '0ms';
  }
  const rounded = Math.round(durationMs);
  if (rounded < 1000) {
    return `${rounded}ms`;
  }
  const seconds = rounded / 1000;
  if (seconds < 60) {
    return `${seconds.toFixed(1)}s`;
  }
  const minutes = Math.floor(seconds / 60);
  const remSeconds = Math.round(seconds % 60);
  return `${minutes}m ${remSeconds}s`;
}
