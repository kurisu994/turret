import {
  IPC_COMMANDS,
  invokeCommand,
  listenIpcEvent,
  normalizeCommandError,
  type CommandError,
  type CommandErrorCode,
  type IpcChannelLike,
  type IpcEventEnvelope,
  type IpcStreamFrame,
  type UnlistenFn,
} from '$lib/ipc';
import { REPO_COMMIT_HOOK_OUTPUT_EVENT } from '$stores/draft.svelte';
import {
  type ActivityOutputStream,
  type ActivityTaskRecord,
  type ActivityTaskSummary,
  type ActivityTaskStatus,
  type ActivityOutputLine,
  type ActivityCancelHandler,
  type ActivityControllerOptions,
  type ActivityController,
  DEFAULT_MAX_LINES_PER_TASK,
  DEFAULT_MAX_TASKS,
  type ActivityControllerState,
  isTerminalActivityStatus,
  type StartActivityTaskInput,
  type AppendActivityOutputInput,
  type ActivityHookOutputPayload,
  invokeCancelBackendOperation,
} from './Activity.types';
import { redactActivityText, redactCommandError } from './Activity.redact';

/** 仅当事件未提供显式 stream 字段时执行的兜底流类型推断（排除 0 failed / 0 errors 等无错汇总） */
function inferFallbackHookStream(line: string): ActivityOutputStream {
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

function extractExitCodeFromError(error: CommandError): number | null {
  if (error.details === null || typeof error.details !== 'object') {
    return null;
  }
  const raw = Reflect.get(error.details, 'exitCode');
  return typeof raw === 'number' && Number.isFinite(raw) ? raw : null;
}

function extractStderrFromError(error: CommandError): string | null {
  if (error.details === null || typeof error.details !== 'object') {
    return null;
  }
  const raw = Reflect.get(error.details, 'stderr');
  return typeof raw === 'string' && raw.trim().length > 0 ? raw : null;
}

interface InternalTaskEntry {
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

/**
 * 创建活动流与取消面板纯控制器：
 * - 支持多任务并发追踪、stdout/stderr/system 分流与实时追加；
 * - 全部输出与错误摘要强制经 redactActivityText 兜底脱敏；
 * - 任务进入终态（completed / failed / cancelled）或 dispose 时立即自动解绑全部订阅句柄，
 *   之后到达的任何迟到事件/输出一律严格忽略，绝不泄漏或污染其他任务。
 */
export function createActivityController(
  options: ActivityControllerOptions = {},
): ActivityController {
  const maxLinesPerTask = Math.max(
    1,
    Math.floor(options.maxLinesPerTask ?? DEFAULT_MAX_LINES_PER_TASK),
  );
  const maxTasks = Math.max(1, Math.floor(options.maxTasks ?? DEFAULT_MAX_TASKS));
  const now = options.now ?? (() => Date.now());
  const defaultCancelHandler = options.onCancelTask ?? null;

  const tasksMap = new Map<string, InternalTaskEntry>();
  const taskOrder: string[] = [];
  const operationIndex = new Map<string, string>();
  const listeners = new Set<(state: ActivityControllerState) => void>();
  const selectionCleanups = new Set<() => void>();

  let selectedTaskId: string | null = null;
  let taskCounter = 0;
  let instanceCounter = 0;
  let disposed = false;

  /** 判断指定任务是否具备真实底层取消路径（禁止无 handler 或无真实后端取消路径的虚假取消） */
  function hasRealCancelPath(
    entry: InternalTaskEntry,
    hasOverrideHandler: boolean,
  ): boolean {
    if (hasOverrideHandler) {
      return true;
    }
    if (entry.onCancel !== null || defaultCancelHandler !== null) {
      return true;
    }
    if (
      entry.operationType === 'ai_generate' &&
      entry.requestId !== null &&
      entry.requestId.trim().length > 0
    ) {
      return true;
    }
    if (entry.backendCancellable && entry.operationId.trim().length > 0) {
      return true;
    }
    return false;
  }

  function canCancelTaskEntry(
    entry: InternalTaskEntry | undefined,
    hasOverrideHandler: boolean,
  ): boolean {
    if (disposed || !entry || isTerminalActivityStatus(entry.status)) {
      return false;
    }
    if (!entry.cancellableFlag || entry.cancelling) {
      return false;
    }
    return hasRealCancelPath(entry, hasOverrideHandler);
  }

  /** 释放跟随当前选中任务绑定的全部视图级监听句柄（切任务、选中任务终结或控制器销毁时调用） */
  function releaseSelectionCleanups(): void {
    if (selectionCleanups.size === 0) {
      return;
    }
    const pending = [...selectionCleanups];
    selectionCleanups.clear();
    for (const cleanup of pending) {
      try {
        cleanup();
      } catch {
        // 单个解绑抛错不阻断其余句柄释放
      }
    }
  }

  function toPublicRecord(entry: InternalTaskEntry): ActivityTaskRecord {
    const endMs = entry.finishedAtMs ?? now();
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
      cancellable: entry.cancellableFlag && hasRealCancelPath(entry, false),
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

  function countActiveSubscriptions(targetTaskId?: string): number {
    if (targetTaskId !== undefined) {
      const entry = tasksMap.get(targetTaskId);
      return entry ? entry.cleanups.size + entry.channels.size : 0;
    }
    let total = selectionCleanups.size;
    for (const entry of tasksMap.values()) {
      total += entry.cleanups.size + entry.channels.size;
    }
    return total;
  }

  function buildState(): ActivityControllerState {
    const tasks: ActivityTaskRecord[] = [];
    for (const id of taskOrder) {
      const entry = tasksMap.get(id);
      if (entry) {
        tasks.push(toPublicRecord(entry));
      }
    }
    return {
      tasks,
      selectedTaskId,
      summary: computeActivitySummary(tasks),
      activeSubscriptionCount: countActiveSubscriptions(),
      disposed,
    };
  }

  function notify(): void {
    const snapshot = buildState();
    for (const listener of [...listeners]) {
      listener(snapshot);
    }
  }

  /** 释放并清空单个任务绑定的全部流监听句柄与 Channel，幂等且异常隔离 */
  function releaseTaskSubscriptions(
    entry: InternalTaskEntry,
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

  function pushSanitizedLine(
    entry: InternalTaskEntry,
    stream: ActivityOutputStream,
    rawText: string,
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

    const ts = timestampMs ?? now();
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

  function pruneOverflowTasks(): void {
    while (taskOrder.length > maxTasks) {
      // 优先裁剪最早的已终结历史任务，避免误裁正在运行中的活跃任务
      let removeIdx = -1;
      for (let i = taskOrder.length - 1; i >= 0; i -= 1) {
        const candidate = tasksMap.get(taskOrder[i]);
        if (candidate && isTerminalActivityStatus(candidate.status)) {
          removeIdx = i;
          break;
        }
      }
      if (removeIdx === -1) {
        break;
      }
      const [removedId] = taskOrder.splice(removeIdx, 1);
      const removed = tasksMap.get(removedId);
      if (removed) {
        releaseTaskSubscriptions(removed, false);
        if (operationIndex.get(removed.operationId) === removedId) {
          operationIndex.delete(removed.operationId);
        }
        tasksMap.delete(removedId);
        if (selectedTaskId === removedId) {
          selectedTaskId = taskOrder[0] ?? null;
        }
      }
    }
  }

  function startTask(input: StartActivityTaskInput): ActivityTaskRecord {
    taskCounter += 1;
    instanceCounter += 1;
    const instanceId = instanceCounter;
    const taskId =
      input.taskId && input.taskId.trim().length > 0
        ? input.taskId.trim()
        : `activity-task-${taskCounter}`;
    const operationId =
      input.operationId && input.operationId.trim().length > 0
        ? input.operationId.trim()
        : `op-activity-${taskCounter}`;

    // 若存在同 taskId 旧记录，先彻底释放旧句柄并立即清除旧 operationId 映射，杜绝旧操作迟到输出串入新任务
    const existing = tasksMap.get(taskId);
    if (existing) {
      releaseTaskSubscriptions(existing, false);
      if (operationIndex.get(existing.operationId) === taskId) {
        operationIndex.delete(existing.operationId);
      }
      const existingIdx = taskOrder.indexOf(taskId);
      if (existingIdx >= 0) {
        taskOrder.splice(existingIdx, 1);
      }
    }

    const entry: InternalTaskEntry = {
      instanceId,
      taskId,
      operationId,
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
      startedAtMs: input.startedAtMs ?? now(),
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

    tasksMap.set(taskId, entry);
    taskOrder.unshift(taskId);
    operationIndex.set(operationId, taskId);

    if (input.select !== false || selectedTaskId === null) {
      if (selectedTaskId !== taskId) {
        releaseSelectionCleanups();
      }
      selectedTaskId = taskId;
    }

    pruneOverflowTasks();
    notify();
    return toPublicRecord(entry);
  }

  function selectTask(taskId: string | null): boolean {
    if (taskId === null) {
      if (selectedTaskId === null) {
        return false;
      }
      releaseSelectionCleanups();
      selectedTaskId = null;
      notify();
      return true;
    }
    if (!tasksMap.has(taskId)) {
      return false;
    }
    if (selectedTaskId === taskId) {
      return true;
    }
    releaseSelectionCleanups();
    selectedTaskId = taskId;
    notify();
    return true;
  }

  function appendOutputForEntry(
    entry: InternalTaskEntry,
    input: AppendActivityOutputInput,
  ): boolean {
    if (disposed || isTerminalActivityStatus(entry.status)) {
      return false;
    }
    if (tasksMap.get(entry.taskId)?.instanceId !== entry.instanceId) {
      return false;
    }

    if (input.seq !== undefined) {
      if (!Number.isFinite(input.seq) || input.seq <= entry.lastStreamSeq) {
        return false;
      }
      entry.lastStreamSeq = input.seq;
    }

    const appended = pushSanitizedLine(
      entry,
      input.stream,
      input.text,
      input.seq,
      input.timestampMs,
    );
    if (appended) {
      notify();
    }
    return appended;
  }

  function appendOutput(taskId: string, input: AppendActivityOutputInput): boolean {
    if (disposed) {
      return false;
    }
    const entry = tasksMap.get(taskId);
    if (!entry) {
      return false;
    }
    return appendOutputForEntry(entry, input);
  }

  function updateProgress(
    taskId: string,
    progress: {
      phase?: string | null;
      percent?: number | null;
      message?: string | null;
      seq?: number;
    },
  ): boolean {
    if (disposed) {
      return false;
    }
    const entry = tasksMap.get(taskId);
    if (!entry || isTerminalActivityStatus(entry.status)) {
      return false;
    }

    if (progress.seq !== undefined) {
      if (!Number.isFinite(progress.seq) || progress.seq <= entry.lastStreamSeq) {
        return false;
      }
      entry.lastStreamSeq = progress.seq;
    }

    if (progress.phase !== undefined) {
      entry.phase = progress.phase !== null ? redactActivityText(progress.phase) : null;
    }
    if (progress.percent !== undefined) {
      entry.percent =
        progress.percent !== null && Number.isFinite(progress.percent)
          ? Math.min(100, Math.max(0, Math.round(progress.percent)))
          : null;
    }
    if (progress.message && progress.message.trim().length > 0) {
      pushSanitizedLine(entry, 'system', progress.message, progress.seq);
    }

    notify();
    return true;
  }

  function finalizeTask(
    entry: InternalTaskEntry,
    nextStatus: Exclude<ActivityTaskStatus, 'running'>,
    optionsFinal: {
      errorSummary?: string | null;
      errorCode?: CommandErrorCode | null;
      exitCode?: number | null;
      systemMessage?: string | null;
      stderrText?: string | null;
      finishedAtMs?: number;
    },
  ): boolean {
    if (isTerminalActivityStatus(entry.status)) {
      return false;
    }

    if (optionsFinal.stderrText && optionsFinal.stderrText.trim().length > 0) {
      pushSanitizedLine(entry, 'stderr', optionsFinal.stderrText);
    }
    if (optionsFinal.systemMessage && optionsFinal.systemMessage.trim().length > 0) {
      pushSanitizedLine(entry, 'system', optionsFinal.systemMessage);
    }

    entry.status = nextStatus;
    entry.cancelling = false;
    entry.finishedAtMs = optionsFinal.finishedAtMs ?? now();
    if (optionsFinal.exitCode !== undefined) {
      entry.exitCode = optionsFinal.exitCode;
    }
    if (optionsFinal.errorCode !== undefined) {
      entry.errorCode = optionsFinal.errorCode;
    }
    if (optionsFinal.errorSummary !== undefined) {
      entry.errorSummary =
        optionsFinal.errorSummary !== null
          ? redactActivityText(optionsFinal.errorSummary)
          : null;
    }
    if (nextStatus === 'completed') {
      entry.percent = 100;
    }

    // 终态立即自动解绑该任务全部流监听与 Channel 句柄，杜绝泄漏与迟到事件回流
    releaseTaskSubscriptions(entry, nextStatus === 'cancelled');
    if (selectedTaskId === entry.taskId) {
      releaseSelectionCleanups();
    }
    notify();
    return true;
  }

  function completeTask(
    taskId: string,
    opts?: { message?: string | null; exitCode?: number | null; finishedAtMs?: number },
  ): boolean {
    const entry = tasksMap.get(taskId);
    if (!entry) {
      return false;
    }
    return finalizeTask(entry, 'completed', {
      exitCode: opts?.exitCode ?? 0,
      systemMessage: opts?.message ?? null,
      finishedAtMs: opts?.finishedAtMs,
    });
  }

  function failTask(
    taskId: string,
    error: CommandError | string | unknown,
    opts?: { exitCode?: number | null; finishedAtMs?: number },
  ): boolean {
    const entry = tasksMap.get(taskId);
    if (!entry) {
      return false;
    }
    const normalized = redactCommandError(normalizeCommandError(error));
    const stderrText = extractStderrFromError(normalized);
    const exitCode = opts?.exitCode ?? extractExitCodeFromError(normalized);
    return finalizeTask(entry, 'failed', {
      errorCode: normalized.code,
      errorSummary: normalized.message,
      exitCode,
      stderrText,
      finishedAtMs: opts?.finishedAtMs,
    });
  }

  function markCancelled(
    taskId: string,
    opts?: {
      message?: string | null;
      finishedAtMs?: number;
      stateVersion?: number | null;
    },
  ): boolean {
    const entry = tasksMap.get(taskId);
    if (!entry) {
      return false;
    }
    const defaultMessage =
      typeof opts?.stateVersion === 'number' && Number.isFinite(opts.stateVersion)
        ? `操作已取消，仓库状态已重扫 (state v${opts.stateVersion})`
        : '操作已取消';
    return finalizeTask(entry, 'cancelled', {
      errorCode: 'Cancelled',
      systemMessage: opts?.message ?? defaultMessage,
      finishedAtMs: opts?.finishedAtMs,
    });
  }

  function ingestStreamFrame(taskId: string, frame: IpcStreamFrame): boolean {
    if (disposed) {
      return false;
    }
    const entry = tasksMap.get(taskId);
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
          pushSanitizedLine(entry, 'system', frame.message, frame.seq);
        }
        notify();
        return true;

      case 'delta':
        if (frame.chunk.length > 0) {
          pushSanitizedLine(entry, 'stdout', frame.chunk, frame.seq);
          notify();
        }
        return true;

      case 'completed':
        return finalizeTask(entry, 'completed', {
          exitCode: 0,
          systemMessage: `操作已完成 (state v${frame.stateVersion})`,
        });

      case 'failed': {
        const normalized = redactCommandError(normalizeCommandError(frame.error));
        return finalizeTask(entry, 'failed', {
          errorCode: normalized.code,
          errorSummary: normalized.message,
          exitCode: extractExitCodeFromError(normalized),
          stderrText: extractStderrFromError(normalized),
        });
      }

      case 'cancelled':
        return finalizeTask(entry, 'cancelled', {
          errorCode: 'Cancelled',
          systemMessage: '操作已取消',
        });
    }
  }

  function ingestHookOutputEvent(
    envelope: IpcEventEnvelope<ActivityHookOutputPayload>,
  ): boolean {
    if (disposed) {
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
    const taskId = operationIndex.get(payload.operationId);
    if (!taskId) {
      return false;
    }
    const entry = tasksMap.get(taskId);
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

    return appendOutputForEntry(entry, {
      stream,
      text: payload.line,
      seq: payload.seq,
    });
  }

  function bindTaskCleanupForInstance(
    entry: InternalTaskEntry,
    cleanup: () => void,
  ): () => void {
    if (
      disposed ||
      isTerminalActivityStatus(entry.status) ||
      tasksMap.get(entry.taskId)?.instanceId !== entry.instanceId
    ) {
      // 若任务已终结、已被新实例替换或控制器已销毁，立即执行清理绝不悬挂泄漏
      try {
        cleanup();
      } catch {
        // 忽略单次清理错误
      }
      return () => {};
    }

    let released = false;
    const wrappedCleanup = (): void => {
      if (released) {
        return;
      }
      released = true;
      entry.cleanups.delete(wrappedCleanup);
      cleanup();
    };

    entry.cleanups.add(wrappedCleanup);
    notify();

    return () => {
      if (!released) {
        wrappedCleanup();
        notify();
      }
    };
  }

  function bindTaskCleanup(taskId: string, cleanup: () => void): () => void {
    const entry = tasksMap.get(taskId);
    if (disposed || !entry || isTerminalActivityStatus(entry.status)) {
      try {
        cleanup();
      } catch {
        // 忽略单次清理错误
      }
      return () => {};
    }
    return bindTaskCleanupForInstance(entry, cleanup);
  }

  /** 绑定跟随当前选中任务生命周期的视图级清理句柄（切换任务、选中任务进入终态或控制器销毁时自动解绑） */
  function bindSelectionCleanup(cleanup: () => void): () => void {
    const currentSelected = selectedTaskId !== null ? tasksMap.get(selectedTaskId) : null;
    if (disposed || !currentSelected || isTerminalActivityStatus(currentSelected.status)) {
      try {
        cleanup();
      } catch {
        // 忽略单次清理错误
      }
      return () => {};
    }

    let released = false;
    const wrappedCleanup = (): void => {
      if (released) {
        return;
      }
      released = true;
      selectionCleanups.delete(wrappedCleanup);
      cleanup();
    };

    selectionCleanups.add(wrappedCleanup);
    notify();

    return () => {
      if (!released) {
        wrappedCleanup();
        notify();
      }
    };
  }

  function attachIpcChannel(
    taskId: string,
    channel: IpcChannelLike<IpcStreamFrame>,
  ): () => void {
    const entry = tasksMap.get(taskId);
    if (disposed || !entry || isTerminalActivityStatus(entry.status)) {
      channel.dispose();
      return () => {};
    }

    entry.channels.add(channel);
    notify();

    let detached = false;
    return () => {
      if (detached) {
        return;
      }
      detached = true;
      entry.channels.delete(channel);
      channel.dispose();
      notify();
    };
  }

  async function subscribeTaskIpcEvent<T = unknown>(
    taskId: string,
    eventName: string,
    handler: (envelope: IpcEventEnvelope<T>) => void,
  ): Promise<() => void> {
    const entry = tasksMap.get(taskId);
    if (disposed || !entry || isTerminalActivityStatus(entry.status)) {
      return () => {};
    }

    const capturedInstanceId = entry.instanceId;
    const capturedOperationId = entry.operationId;
    const capturedRepoId = entry.repoId;

    const unlisten: UnlistenFn = await listenIpcEvent<T>(eventName, (envelope) => {
      const current = tasksMap.get(taskId);
      if (
        disposed ||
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
    const afterEntry = tasksMap.get(taskId);
    if (
      disposed ||
      !afterEntry ||
      afterEntry.instanceId !== capturedInstanceId ||
      afterEntry.operationId !== capturedOperationId ||
      isTerminalActivityStatus(afterEntry.status)
    ) {
      unlisten();
      return () => {};
    }

    return bindTaskCleanupForInstance(afterEntry, unlisten);
  }

  async function requestCancel(
    taskId: string,
    overrideHandler?: ActivityCancelHandler,
  ): Promise<boolean> {
    if (disposed) {
      return false;
    }
    const entry = tasksMap.get(taskId);
    if (!canCancelTaskEntry(entry, overrideHandler !== undefined) || !entry) {
      return false;
    }

    const capturedInstanceId = entry.instanceId;
    const handler = overrideHandler ?? entry.onCancel ?? defaultCancelHandler;
    const hasAiBackendCancel =
      entry.operationType === 'ai_generate' &&
      entry.requestId !== null &&
      entry.requestId.trim().length > 0;
    const hasOperationBackendCancel =
      entry.backendCancellable && entry.operationId.trim().length > 0;

    // 双重守卫：无真实取消回调且无真实后端取消路径时严禁进入 cancelling 或虚假取消
    if (handler === null && !hasAiBackendCancel && !hasOperationBackendCancel) {
      return false;
    }

    entry.cancelling = true;
    pushSanitizedLine(entry, 'system', '正在取消操作...');
    notify();

    const snapshotBeforeCancel = toPublicRecord(entry);

    try {
      if (handler !== null) {
        await handler(snapshotBeforeCancel);
      } else if (hasAiBackendCancel && entry.requestId !== null) {
        await invokeCommand(IPC_COMMANDS.AI_CANCEL_GENERATION, {
          requestId: entry.requestId,
        });
      } else if (hasOperationBackendCancel) {
        await invokeCancelBackendOperation(entry.operationId, entry.repoId);
      }
    } catch (err) {
      const current = tasksMap.get(taskId);
      if (
        current &&
        current.instanceId === capturedInstanceId &&
        !isTerminalActivityStatus(current.status)
      ) {
        const normalized = redactCommandError(normalizeCommandError(err));
        current.cancelling = false;
        pushSanitizedLine(
          current,
          'stderr',
          `取消操作失败 [${normalized.code}]: ${normalized.message}`,
        );
        notify();
      }
      return false;
    }

    // 绝不在此处虚假 finalizeTask(..., 'cancelled')：
    // 保持 cancelling 中间态与监听绑定，等待底层真实终态及仓库状态重扫完成后再正式收口解绑。
    return true;
  }

  function clearFinishedTasks(): number {
    let removedCount = 0;
    for (let i = taskOrder.length - 1; i >= 0; i -= 1) {
      const id = taskOrder[i];
      const entry = tasksMap.get(id);
      if (entry && isTerminalActivityStatus(entry.status)) {
        releaseTaskSubscriptions(entry, false);
        if (operationIndex.get(entry.operationId) === id) {
          operationIndex.delete(entry.operationId);
        }
        tasksMap.delete(id);
        taskOrder.splice(i, 1);
        removedCount += 1;
      }
    }

    if (selectedTaskId !== null && !tasksMap.has(selectedTaskId)) {
      selectedTaskId = taskOrder[0] ?? null;
    }
    if (removedCount > 0) {
      notify();
    }
    return removedCount;
  }

  function dispose(): void {
    if (disposed) {
      return;
    }
    disposed = true;
    releaseSelectionCleanups();
    for (const entry of tasksMap.values()) {
      releaseTaskSubscriptions(entry, entry.status === 'running');
    }
    notify();
    listeners.clear();
  }

  return {
    getState: buildState,
    getTask(taskId: string): ActivityTaskRecord | null {
      const entry = tasksMap.get(taskId);
      return entry ? toPublicRecord(entry) : null;
    },
    getTaskByOperationId(operationId: string): ActivityTaskRecord | null {
      const taskId = operationIndex.get(operationId);
      if (!taskId) {
        return null;
      }
      const entry = tasksMap.get(taskId);
      return entry ? toPublicRecord(entry) : null;
    },
    getSelectedTask(): ActivityTaskRecord | null {
      if (selectedTaskId === null) {
        return null;
      }
      const entry = tasksMap.get(selectedTaskId);
      return entry ? toPublicRecord(entry) : null;
    },
    getSummary(): ActivityTaskSummary {
      return buildState().summary;
    },
    getActiveSubscriptionCount: countActiveSubscriptions,
    canCancel(taskId: string, hasOverrideHandler = false): boolean {
      return canCancelTaskEntry(tasksMap.get(taskId), hasOverrideHandler);
    },
    subscribe(listener: (state: ActivityControllerState) => void): () => void {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    startTask,
    selectTask,
    appendOutput,
    updateProgress,
    ingestStreamFrame,
    ingestHookOutputEvent,
    bindTaskCleanup,
    bindSelectionCleanup,
    attachIpcChannel,
    subscribeTaskIpcEvent,
    completeTask,
    failTask,
    markCancelled,
    requestCancel,
    clearFinishedTasks,
    dispose,
  };
}

/** 导出后端 Hook 输出事件名以便测试与上层统一消费 */
export const ACTIVITY_COMMIT_HOOK_EVENT = REPO_COMMIT_HOOK_OUTPUT_EVENT;
