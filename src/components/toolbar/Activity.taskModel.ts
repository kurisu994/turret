import type {
  CommandError,
  CommandErrorCode,
  IpcChannelLike,
  IpcStreamFrame,
  RepoSnapshot,
} from '$lib/ipc';
import {
  classifyRepoConflictError,
  isSnapshotInConflictOrOperation,
  isSnapshotWithUnresolvedConflicts,
} from '../../app/sync-outcome';
import { redactActivityText } from './Activity.redact';
import {
  isTerminalActivityStatus,
  type ActivityCancelHandler,
  type ActivityOutputLine,
  type ActivityOutputStream,
  type ActivitySummaryContext,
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
  /** 显式绑定的仓库选择代次（同步任务传入，非同步任务为 null） */
  selectionGeneration: number | null;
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

/** 判断给定任务列表（按时间倒序，索引 0 最新）中指定仓库在无快照上下文时是否仍存在未通过 operation_exit 恢复的冲突 */
function hasUnrecoveredConflictTaskInOrder(
  tasks: readonly ActivityTaskRecord[],
  targetRepoId: string | null,
): boolean {
  for (const task of tasks) {
    if (task.repoId !== targetRepoId) {
      continue;
    }
    if (task.status === 'conflict') {
      return true;
    }
    if (task.status === 'completed' && task.operationType === 'operation_exit') {
      return false;
    }
  }
  return false;
}

/**
 * 计算活动任务集合的聚合计数与当前活跃摘要（可恢复冲突态单独计数，不计入红色失败数）：
 * - 历史冲突任务记录及其诊断输出原样保留，不通过删改历史状态消掉记录；
 * - 「当前待解决冲突」按仓库并结合该仓库最新快照独立计算：
 *   1. 若仓库最新快照已退出可恢复冲突中间态（operationKind === 'None' 且无冲突文件），待解决计数归零；
 *   2. 同一仓库多步 Rebase 等连续冲突只反映最新一步未解决状态（单仓最多计 1），不随历史冲突次数累加；
 *   3. 指定活跃仓库（activeRepoId / activeSnapshot）时，切仓后绝不将旧仓历史冲突计入新仓待解决徽标。
 */
export function computeActivitySummary(
  tasks: readonly ActivityTaskRecord[],
  context?: ActivitySummaryContext,
): ActivityTaskSummary {
  let runningCount = 0;
  let failedCount = 0;
  let completedCount = 0;
  let cancelledCount = 0;
  let activeTitle: string | null = null;
  const conflictRepoKeys = new Set<string | null>();

  for (const task of tasks) {
    switch (task.status) {
      case 'running':
        runningCount += 1;
        if (activeTitle === null) {
          activeTitle = task.title;
        }
        break;
      case 'conflict':
        conflictRepoKeys.add(task.repoId);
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

  const resolveRepoSnapshotConflictState = (repoId: string): boolean | null => {
    if (
      context?.activeSnapshot !== undefined &&
      context.activeSnapshot !== null &&
      context.activeSnapshot.repoId === repoId
    ) {
      return isSnapshotInConflictOrOperation(context.activeSnapshot);
    }
    if (context?.repoConflictStates?.has(repoId)) {
      return context.repoConflictStates.get(repoId) ?? null;
    }
    return null;
  };

  let conflictCount = 0;
  const hasActiveRepoScope =
    context?.activeRepoId !== undefined || context?.activeSnapshot !== undefined;

  if (hasActiveRepoScope) {
    const effectiveActiveRepoId =
      context?.activeRepoId !== undefined
        ? context.activeRepoId
        : (context?.activeSnapshot?.repoId ?? null);

    if (
      effectiveActiveRepoId !== null &&
      conflictRepoKeys.has(effectiveActiveRepoId)
    ) {
      const snapshotConflict = resolveRepoSnapshotConflictState(
        effectiveActiveRepoId,
      );
      if (snapshotConflict === true) {
        conflictCount = 1;
      } else if (
        snapshotConflict === null &&
        hasUnrecoveredConflictTaskInOrder(tasks, effectiveActiveRepoId)
      ) {
        conflictCount = 1;
      }
    }
  } else {
    for (const repoKey of conflictRepoKeys) {
      if (repoKey !== null) {
        const snapshotConflict = resolveRepoSnapshotConflictState(repoKey);
        if (snapshotConflict === true) {
          conflictCount += 1;
        } else if (
          snapshotConflict === null &&
          hasUnrecoveredConflictTaskInOrder(tasks, repoKey)
        ) {
          conflictCount += 1;
        }
      } else if (hasUnrecoveredConflictTaskInOrder(tasks, null)) {
        conflictCount += 1;
      }
    }
  }

  return {
    runningCount,
    conflictCount,
    failedCount,
    completedCount,
    cancelledCount,
    totalCount: tasks.length,
    activeTitle,
    hasRunning: runningCount > 0,
    hasConflict: conflictCount > 0,
    hasFailure: failedCount > 0,
  };
}

/**
 * 判断结构化命令错误是否代表「本次操作进入可恢复冲突中间态」（应记为 conflict 而非 failed）：
 * - 明确保护性拒绝（脏工作区覆盖保护、ignored_protection_output_paths_unverifiable 等）恒返回 false；
 * - 独立裁决本次错误自身与仓库快照状态：
 *   - 缺少重扫快照时，绝不默认当作冲突，仅当本次错误自身携带明确真实冲突证据（recoverable_conflict）才返回 true；
 *   - 提供操作后权威快照时，若快照无未解决冲突文件（例如合并提交被拒且 Merging 下冲突数为 0），恒返回 false；
 *   - 仅当本次错误自身为明确真实冲突且快照确实存在未解决冲突文件时返回 true。
 */
export function isRecoverableConflictError(
  error: CommandError,
  postOperationSnapshot?: RepoSnapshot | null,
): boolean {
  if (error.code !== 'RepoConflict') {
    return false;
  }
  const conflictKind = classifyRepoConflictError(error);
  if (
    conflictKind === 'dirty_worktree_overwrite' ||
    conflictKind === 'protective_rejection'
  ) {
    return false;
  }
  if (postOperationSnapshot !== undefined && postOperationSnapshot !== null) {
    if (!isSnapshotWithUnresolvedConflicts(postOperationSnapshot)) {
      return false;
    }
    return conflictKind === 'recoverable_conflict';
  }
  return conflictKind === 'recoverable_conflict';
}

/**
 * 组装可恢复冲突终态需要写入活动终端日志的 stderr / system 文本：
 * - 已有 details.stderr 或 details.diagnostic 时沿用并去重；
 * - 当两者均缺失（如后端 Continue 再次冲突直接把 Git 诊断写入 message 且 details 为 null）时，
 *   以已脱敏的 normalized.message 补充终端日志，避免面板出现「本次操作未产生终端输出」。
 */
export function resolveConflictLogOutputs(
  normalized: CommandError,
  extraMessage?: string | null,
): { stderrText: string | null; systemMessage: string | null } {
  const stderrText = extractStderrFromError(normalized);
  const diagnosticText = extractDiagnosticFromError(normalized);
  const systemParts: string[] = [];

  if (
    diagnosticText !== null &&
    (stderrText === null || !stderrText.includes(diagnosticText))
  ) {
    systemParts.push(diagnosticText);
  }

  // 无独立 stderr/diagnostic 字段时回退写入已脱敏的 Git message，确保终端日志区展示完整冲突诊断
  const fallbackMessage = normalized.message.trim();
  if (
    stderrText === null &&
    diagnosticText === null &&
    fallbackMessage.length > 0
  ) {
    systemParts.push(fallbackMessage);
  }

  const trimmedExtra = extraMessage?.trim() ?? '';
  if (
    trimmedExtra.length > 0 &&
    (stderrText === null || !stderrText.includes(trimmedExtra)) &&
    !systemParts.some((part) => part.includes(trimmedExtra))
  ) {
    systemParts.push(trimmedExtra);
  }

  return {
    stderrText,
    systemMessage: systemParts.length > 0 ? systemParts.join('\n') : null,
  };
}

/** 从结构化错误 details 中提取非空诊断输出文本（如合并/变基冲突时的 git 终端输出） */
export function extractDiagnosticFromError(error: CommandError): string | null {
  if (error.details === null || typeof error.details !== 'object') {
    return null;
  }
  const raw: unknown = Reflect.get(error.details, 'diagnostic');
  return typeof raw === 'string' && raw.trim().length > 0 ? raw : null;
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
    selectionGeneration:
      typeof input.selectionGeneration === 'number' &&
      Number.isFinite(input.selectionGeneration)
        ? input.selectionGeneration
        : null,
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
    selectionGeneration: entry.selectionGeneration,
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
