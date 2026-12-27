import {
  listenIpcEvent,
  normalizeCommandError,
  type CommandErrorCode,
  type IpcEventEnvelope,
  type IpcStreamFrame,
  type RepoOperationKind,
  type UnlistenFn,
} from '$lib/ipc';
import { redactActivityText, redactCommandError } from './Activity.redact';
import {
  extractExitCodeFromError,
  inferConflictOperationKind,
  inferFallbackHookStream,
  isRecoverableConflictError,
  resolveErrorLogOutputs,
  type InternalActivityTaskEntry,
} from './Activity.taskModel';
import {
  isTerminalActivityStatus,
  type ActivityHookOutputPayload,
  type ActivityOutputStream,
  type ActivityTaskStatus,
  type AppendActivityOutputInput,
} from './Activity.types';

/** 流与事件摄入模块所需的最小控制器访问接口（避免反向依赖完整控制器状态） */
export interface ActivityIngestionHost {
  isDisposed(): boolean;
  getEntry(taskId: string): InternalActivityTaskEntry | undefined;
  getTaskIdByOperationId(operationId: string): string | undefined;
  pushLine(
    entry: InternalActivityTaskEntry,
    stream: ActivityOutputStream,
    rawText: string,
    seqOverride?: number,
    timestampMs?: number,
  ): boolean;
  appendOutputForEntry(
    entry: InternalActivityTaskEntry,
    input: AppendActivityOutputInput,
  ): boolean;
  finalizeTask(
    entry: InternalActivityTaskEntry,
    nextStatus: Exclude<ActivityTaskStatus, 'running'>,
    optionsFinal: {
      errorSummary?: string | null;
      errorCode?: CommandErrorCode | null;
      exitCode?: number | null;
      systemMessage?: string | null;
      stderrText?: string | null;
      finishedAtMs?: number;
    },
  ): boolean;
  bindTaskCleanupForInstance(
    entry: InternalActivityTaskEntry,
    cleanup: () => void,
  ): () => void;
  markRepoConflictActive?: (
    repoId: string | null,
    taskId?: string,
    conflictOperationKind?: RepoOperationKind | null,
  ) => void;
  notify(): void;
}

/**
 * 消费来自后端 IpcStreamFrame 的进度、增量输出与终态帧：
 * 严格核对 operationId、requestId 与单调递增 seq，拒绝跨任务或乱序迟到帧。
 */
export function ingestActivityStreamFrame(
  host: ActivityIngestionHost,
  taskId: string,
  frame: IpcStreamFrame,
): boolean {
  if (host.isDisposed()) {
    return false;
  }
  const entry = host.getEntry(taskId);
  if (!entry || isTerminalActivityStatus(entry.status)) {
    return false;
  }

  // 严格校验 operationId 与已绑定 requestId，防止跨任务串流污染
  if (frame.operationId !== entry.operationId) {
    return false;
  }
  if (entry.requestId !== null) {
    const frameRequestId =
      'requestId' in frame && typeof frame.requestId === 'string'
        ? frame.requestId
        : null;
    if (frame.kind === 'progress') {
      // progress 帧允许省略 requestId；一旦携带则必须精确匹配
      if (frameRequestId !== null && frameRequestId !== entry.requestId) {
        return false;
      }
    } else if (frameRequestId !== entry.requestId) {
      return false;
    }
  }

  if (!Number.isFinite(frame.seq) || frame.seq <= entry.lastStreamSeq) {
    return false;
  }
  entry.lastStreamSeq = frame.seq;

  switch (frame.kind) {
    case 'progress':
      entry.phase = redactActivityText(frame.phase);
      entry.percent =
        frame.percent !== null && Number.isFinite(frame.percent)
          ? Math.min(100, Math.max(0, Math.round(frame.percent)))
          : entry.percent;
      if (frame.message && frame.message.trim().length > 0) {
        host.pushLine(entry, 'system', frame.message, frame.seq);
      }
      host.notify();
      return true;

    case 'delta':
      if (frame.chunk.length > 0) {
        host.pushLine(entry, 'stdout', frame.chunk, frame.seq);
        host.notify();
      }
      return true;

    case 'completed':
      return host.finalizeTask(entry, 'completed', {
        exitCode: 0,
        systemMessage: `操作已完成 (state v${frame.stateVersion})`,
      });

    case 'failed': {
      const normalized = redactCommandError(normalizeCommandError(frame.error));
      const { stderrText, systemMessage } = resolveErrorLogOutputs(normalized);
      const recoverableConflict = isRecoverableConflictError(normalized);
      if (recoverableConflict) {
        const inferredOpKind = inferConflictOperationKind({
          error: normalized,
          operationType: entry.operationType,
          title: entry.title,
        });
        entry.conflictOperationKind = inferredOpKind;
        host.markRepoConflictActive?.(entry.repoId, entry.taskId, inferredOpKind);
        return host.finalizeTask(entry, 'conflict', {
          errorCode: normalized.code,
          errorSummary: normalized.message,
          exitCode: extractExitCodeFromError(normalized),
          stderrText,
          systemMessage,
        });
      }
      return host.finalizeTask(entry, 'failed', {
        errorCode: normalized.code,
        errorSummary: normalized.message,
        exitCode: extractExitCodeFromError(normalized),
        stderrText,
        systemMessage,
      });
    }

    case 'cancelled':
      return host.finalizeTask(entry, 'cancelled', {
        errorCode: 'Cancelled',
        systemMessage: '操作已取消',
      });
  }
}

/**
 * 消费后端提交 Hook 输出事件：
 * 同时核对 operationId 索引、当前实例真实 operationId 与仓库归属，并优先采信载荷显式 stream 字段。
 */
export function ingestActivityHookOutputEvent(
  host: ActivityIngestionHost,
  envelope: IpcEventEnvelope<ActivityHookOutputPayload>,
): boolean {
  if (host.isDisposed()) {
    return false;
  }
  const payload = envelope.payload;
  if (
    payload === null ||
    payload === undefined ||
    typeof payload !== 'object' ||
    typeof payload.operationId !== 'string' ||
    typeof payload.line !== 'string' ||
    typeof payload.seq !== 'number'
  ) {
    return false;
  }
  const taskId = host.getTaskIdByOperationId(payload.operationId);
  if (!taskId) {
    return false;
  }
  const entry = host.getEntry(taskId);
  if (!entry || isTerminalActivityStatus(entry.status)) {
    return false;
  }
  // 同时核对当前任务实例真实 operationId 与仓库归属，彻底隔离同 taskId 替换后的旧操作迟到输出
  if (entry.operationId !== payload.operationId) {
    return false;
  }
  if (
    envelope.repoId !== null &&
    envelope.repoId !== undefined &&
    envelope.repoId !== payload.repoId
  ) {
    return false;
  }
  if (entry.repoId !== null && payload.repoId !== entry.repoId) {
    return false;
  }

  // 优先采信后端或事件载荷显式携带的 stream 类型，避免把 "0 failed" 等汇总误判为 stderr
  const explicitStream = Reflect.get(payload, 'stream');
  const stream: ActivityOutputStream =
    explicitStream === 'stdout' ||
    explicitStream === 'stderr' ||
    explicitStream === 'system'
      ? explicitStream
      : inferFallbackHookStream(payload.line);

  return host.appendOutputForEntry(entry, {
    stream,
    text: payload.line,
    seq: payload.seq,
  });
}

/**
 * 为指定任务绑定带实例/操作/仓库身份隔离的 IPC 事件订阅：
 * 订阅 await 完成后再次核对 instanceId 与终态，确保任务提前结束或被替换时立即解绑零泄漏。
 */
export async function subscribeActivityTaskIpcEvent<T = unknown>(
  host: ActivityIngestionHost,
  taskId: string,
  eventName: string,
  handler: (envelope: IpcEventEnvelope<T>) => void,
): Promise<() => void> {
  const entry = host.getEntry(taskId);
  if (host.isDisposed() || !entry || isTerminalActivityStatus(entry.status)) {
    return () => {};
  }

  const capturedInstanceId = entry.instanceId;
  const capturedOperationId = entry.operationId;
  const capturedRepoId = entry.repoId;

  const unlisten: UnlistenFn = await listenIpcEvent<T>(eventName, (envelope) => {
    const current = host.getEntry(taskId);
    if (
      host.isDisposed() ||
      !current ||
      current.instanceId !== capturedInstanceId ||
      current.operationId !== capturedOperationId ||
      isTerminalActivityStatus(current.status)
    ) {
      return;
    }
    // 同时核对仓库归属与载荷 operationId，拒绝异仓或旧操作迟到输出
    if (
      capturedRepoId !== null &&
      envelope.repoId !== null &&
      envelope.repoId !== undefined &&
      envelope.repoId !== capturedRepoId
    ) {
      return;
    }
    if (envelope.payload !== null && typeof envelope.payload === 'object') {
      const payloadOpId = Reflect.get(envelope.payload, 'operationId');
      if (typeof payloadOpId === 'string' && payloadOpId !== capturedOperationId) {
        return;
      }
      const payloadRepoId = Reflect.get(envelope.payload, 'repoId');
      if (
        capturedRepoId !== null &&
        typeof payloadRepoId === 'string' &&
        payloadRepoId !== capturedRepoId
      ) {
        return;
      }
    }
    handler(envelope);
  });

  // await 期间任务可能已进入终态、被同 taskId 新实例替换或控制器已销毁，严格复检并立即解绑
  const afterEntry = host.getEntry(taskId);
  if (
    host.isDisposed() ||
    !afterEntry ||
    afterEntry.instanceId !== capturedInstanceId ||
    afterEntry.operationId !== capturedOperationId ||
    isTerminalActivityStatus(afterEntry.status)
  ) {
    unlisten();
    return () => {};
  }

  return host.bindTaskCleanupForInstance(afterEntry, unlisten);
}
