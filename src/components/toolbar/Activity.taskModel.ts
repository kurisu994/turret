import type {
  CommandError,
  CommandErrorCode,
  IpcChannelLike,
  IpcStreamFrame,
} from '$lib/ipc';
import { redactActivityText } from './Activity.redact';
import {
  isTerminalActivityStatus,
  type ActivityCancelHandler,
  type ActivityOutputLine,
  type ActivityOutputStream,
  type ActivityTaskRecord,
  type ActivityTaskStatus,
  type ActivityTaskSummary,
  type StartActivityTaskInput,
} from './Activity.types';

/** 活动控制器内部维护的可变任务会话实体（按 instanceId 隔离同 taskId 重启实例） */
export interface InternalActivityTaskEntry {
  readonly instanceId: number;
  taskId: string;
  operationId: string;
  requestId: string | null;
  repoId: string | null;
  title: string;
  operationType: string;
  status: ActivityTaskStatus;
  /** 调用方显式声明该任务是否可取消（默认严格 false） */
  cancellableFlag: boolean;
  /** 后端是否已为该 operationId 注册真实取消令牌 */
  backendCancellable: boolean;
  cancelling: boolean;
  phase: string | null;
  percent: number | null;
  startedAtMs: number;
  finishedAtMs: number | null;
  lines: ActivityOutputLine[];
  truncatedLineCount: number;
  errorSummary: string | null;
  errorCode: CommandErrorCode | null;
  exitCode: number | null;
  lastStreamSeq: number;
  lineSeqCounter: number;
  onCancel: ActivityCancelHandler | null;
  cleanups: Set<() => void>;
  channels: Set<IpcChannelLike<IpcStreamFrame>>;
}

/** 仅当事件未提供显式 stream 字段时执行的兜底流类型推断（排除 0 failed / 0 errors 等无错汇总） */
export function inferFallbackHookStream(line: string): ActivityOutputStream {
  // 先移除 "0 failed" / "0 errors" / "no errors" / "zero failures" 等非错误计数短语
  const scrubbed = line.replace(
    /\b(?:0|no|zero)\s+(?:errors?|failures?|failed)\b/gi,
    'zero_ok',
  );
  if (
    /^\s*(?:error|fatal|panic|stderr)\s*:/i.test(scrubbed) ||
    /\b(?:error|fatal|failed|denied|rejected)\b/i.test(scrubbed)
  ) {
    return 'stderr';
  }
  return 'stdout';
}

/** 计算活动任务集合的聚合计数与当前活跃摘要 */
export function computeActivitySummary(
  tasks: readonly ActivityTaskRecord[],
): ActivityTaskSummary {
  let runningCount = 0;
  let failedCount = 0;
  let completedCount = 0;
  let cancelledCount = 0;
  let activeTitle: string | null = null;

  for (const task of tasks) {
    switch (task.status) {
      case 'running':
        runningCount += 1;
        if (activeTitle === null) {
          activeTitle = task.title;
        }
        break;
      case 'failed':
        failedCount += 1;
        break;
      case 'completed':
        completedCount += 1;
        break;
      case 'cancelled':
        cancelledCount += 1;
        break;
    }
  }

  return {
    runningCount,
    failedCount,
    completedCount,
    cancelledCount,
    totalCount: tasks.length,
    activeTitle,
    hasRunning: runningCount > 0,
    hasFailure: failedCount > 0,
  };
}

/** 从结构化错误 details 中提取有限数值退出码 */
export function extractExitCodeFromError(error: CommandError): number | null {
  if (error.details === null || typeof error.details !== 'object') {
    return null;
  }
  const raw = Reflect.get(error.details, 'exitCode');
  return typeof raw === 'number' && Number.isFinite(raw) ? raw : null;
}

/** 从结构化错误 details 中提取非空 stderr 诊断文本 */
export function extractStderrFromError(error: CommandError): string | null {
  if (error.details === null || typeof error.details !== 'object') {
    return null;
  }
  const raw = Reflect.get(error.details, 'stderr');
  return typeof raw === 'string' && raw.trim().length > 0 ? raw : null;
}

/** 创建全新的内部任务会话记录（标题与阶段自动经脱敏规则处理） */
export function createInternalActivityTaskEntry(
  input: StartActivityTaskInput,
  ids: { instanceId: number; taskId: string; operationId: string },
  startedAtMs: number,
): InternalActivityTaskEntry {
  return {
    instanceId: ids.instanceId,
    taskId: ids.taskId,
    operationId: ids.operationId,
    requestId: input.requestId ?? null,
    repoId: input.repoId ?? null,
    title: redactActivityText(input.title),
    operationType: input.operationType,
    status: 'running',
    cancellableFlag: input.cancellable === true,
    backendCancellable: input.backendCancellable === true,
    cancelling: false,
    phase: input.phase ? redactActivityText(input.phase) : null,
    percent: null,
    startedAtMs,
    finishedAtMs: null,
    lines: [],
    truncatedLineCount: 0,
    errorSummary: null,
    errorCode: null,
    exitCode: null,
    lastStreamSeq: 0,
    lineSeqCounter: 0,
    onCancel: input.onCancel ?? null,
    cleanups: new Set(),
    channels: new Set(),
  };
}

/** 将内部任务会话实体投影为面向 UI 与订阅者的只读快照 */
export function toPublicActivityTaskRecord(
  entry: InternalActivityTaskEntry,
  nowMs: number,
  hasRealCancelPath: boolean,
): ActivityTaskRecord {
  const endMs = entry.finishedAtMs ?? nowMs;
  const durationMs = Math.max(0, endMs - entry.startedAtMs);
  const terminal = isTerminalActivityStatus(entry.status);
  return {
    taskId: entry.taskId,
    operationId: entry.operationId,
    requestId: entry.requestId,
    repoId: entry.repoId,
    title: entry.title,
    operationType: entry.operationType,
    status: entry.status,
    cancellable: entry.cancellableFlag && hasRealCancelPath,
    cancelling: entry.cancelling,
    phase: entry.phase,
    percent: entry.percent,
    startedAtMs: entry.startedAtMs,
    finishedAtMs: entry.finishedAtMs,
    durationMs,
    lines: [...entry.lines],
    truncatedLineCount: entry.truncatedLineCount,
    errorSummary: entry.errorSummary,
    errorCode: entry.errorCode,
    exitCode: entry.exitCode,
    subscriptionActive:
      !terminal && (entry.cleanups.size > 0 || entry.channels.size > 0),
  };
}

/** 释放并清空单个任务绑定的全部流监听句柄与 Channel，幂等且异常隔离 */
export function releaseActivityEntrySubscriptions(
  entry: InternalActivityTaskEntry,
  cancelChannels: boolean,
): void {
  const cleanups = [...entry.cleanups];
  entry.cleanups.clear();
  for (const cleanup of cleanups) {
    try {
      cleanup();
    } catch {
      // 单个解绑回调抛错绝不阻断其余句柄释放
    }
  }

  const channels = [...entry.channels];
  entry.channels.clear();
  for (const channel of channels) {
    try {
      if (cancelChannels) {
        channel.cancel();
      } else {
        channel.dispose();
      }
    } catch {
      // Channel 释放幂等兜底
    }
  }
}

/** 将原始文本按行切分、统一凭据脱敏并追加至任务输出缓冲，超出上限时从头部裁剪 */
export function pushSanitizedActivityLines(
  entry: InternalActivityTaskEntry,
  stream: ActivityOutputStream,
  rawText: string,
  maxLinesPerTask: number,
  nowMs: number,
  seqOverride?: number,
  timestampMs?: number,
): boolean {
  const normalized = rawText.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const splitLines = normalized.split('\n');
  if (splitLines.length > 1 && splitLines[splitLines.length - 1] === '') {
    splitLines.pop();
  }
  if (splitLines.length === 0) {
    return false;
  }

  const ts = timestampMs ?? nowMs;
  for (const segment of splitLines) {
    entry.lineSeqCounter += 1;
    const seq =
      seqOverride !== undefined && Number.isFinite(seqOverride)
        ? seqOverride
        : entry.lineSeqCounter;
    const line: ActivityOutputLine = {
      id: `${entry.taskId}:line:${entry.lineSeqCounter}`,
      seq,
      stream,
      text: redactActivityText(segment),
      timestampMs: ts,
    };
    entry.lines.push(line);
  }

  if (entry.lines.length > maxLinesPerTask) {
    const overflow = entry.lines.length - maxLinesPerTask;
    entry.lines.splice(0, overflow);
    entry.truncatedLineCount += overflow;
  }

  return true;
}
