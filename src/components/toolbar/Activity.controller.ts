import {
  normalizeCommandError,
  type CommandError,
  type CommandErrorCode,
  type IpcEventEnvelope,
  type IpcStreamFrame,
  type RepoSnapshot,
} from '$lib/ipc';
import { REPO_COMMIT_HOOK_OUTPUT_EVENT } from '$stores/draft.svelte';
import { isSnapshotInConflictOrOperation } from '../../app/sync-outcome';
import {
  canCancelActivityTaskEntry,
  hasRealActivityCancelPath,
  isActivityTaskCancelAllowedInSession,
  requestActivityTaskCancel,
  type ActivityActiveSessionScope,
  type ActivityCancelHost,
} from './Activity.cancel';
import {
  ingestActivityHookOutputEvent,
  ingestActivityStreamFrame,
  subscribeActivityTaskIpcEvent,
  type ActivityIngestionHost,
} from './Activity.ingestion';
import { redactActivityText, redactCommandError } from './Activity.redact';
import { createActivitySubscriptionManager } from './Activity.subscriptions';
import {
  computeActivitySummary,
  createInternalActivityTaskEntry,
  extractExitCodeFromError,
  extractStderrFromError,
  pushSanitizedActivityLines,
  releaseActivityEntrySubscriptions,
  resolveConflictLogOutputs,
  toPublicActivityTaskRecord,
  type InternalActivityTaskEntry,
} from './Activity.taskModel';
import {
  DEFAULT_MAX_LINES_PER_TASK,
  DEFAULT_MAX_TASKS,
  isTerminalActivityStatus,
  type ActivityCancelContext,
  type ActivityCancelHandler,
  type ActivityController,
  type ActivityControllerOptions,
  type ActivityControllerState,
  type ActivityHookOutputPayload,
  type ActivityOutputStream,
  type ActivitySummaryContext,
  type ActivityTaskRecord,
  type ActivityTaskStatus,
  type ActivityTaskSummary,
  type AppendActivityOutputInput,
  type StartActivityTaskInput,
} from './Activity.types';

export { computeActivitySummary };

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

  const tasksMap = new Map<string, InternalActivityTaskEntry>();
  const taskOrder: string[] = [];
  const operationIndex = new Map<string, string>();
  const repoConflictStates = new Map<string, boolean>();
  const listeners = new Set<(state: ActivityControllerState) => void>();

  let hasActiveRepoScope = options.activeRepoId !== undefined;
  let activeRepoId: string | null = options.activeRepoId ?? null;
  let hasActiveSelectionGenerationScope = false;
  let activeSelectionGeneration: number | null = null;
  let selectedTaskId: string | null = null;
  let taskCounter = 0;
  let instanceCounter = 0;
  let disposed = false;

  const subscriptions = createActivitySubscriptionManager({
    isDisposed: () => disposed,
    getEntry: (taskId) => tasksMap.get(taskId),
    getSelectedTaskId: () => selectedTaskId,
    getAllEntries: () => tasksMap.values(),
    notify,
  });

  /** 合并显式调用上下文与控制器已同步的活跃会话，用于严格核对任务所属仓库与选择代次 */
  function resolveCancelSessionScope(
    context?: ActivityCancelContext,
  ): ActivityActiveSessionScope {
    const contextHasRepo =
      context !== undefined && context.activeRepoId !== undefined;
    const contextHasGen =
      context !== undefined && context.activeSelectionGeneration !== undefined;
    const contextGen =
      contextHasGen &&
      typeof context.activeSelectionGeneration === 'number' &&
      Number.isFinite(context.activeSelectionGeneration)
        ? context.activeSelectionGeneration
        : null;
    return {
      hasActiveRepoScope: contextHasRepo || hasActiveRepoScope,
      activeRepoId: contextHasRepo ? (context.activeRepoId ?? null) : activeRepoId,
      hasActiveSelectionGenerationScope:
        contextHasGen || hasActiveSelectionGenerationScope,
      activeSelectionGeneration: contextHasGen
        ? contextGen
        : activeSelectionGeneration,
    };
  }

  function toPublicRecord(entry: InternalActivityTaskEntry): ActivityTaskRecord {
    return toPublicActivityTaskRecord(
      entry,
      now(),
      hasRealActivityCancelPath(entry, defaultCancelHandler, false) &&
        isActivityTaskCancelAllowedInSession(entry, resolveCancelSessionScope()),
    );
  }

  function buildSummaryContext(
    override?: ActivitySummaryContext,
  ): ActivitySummaryContext {
    const base: ActivitySummaryContext = {
      repoConflictStates,
      ...(hasActiveRepoScope ? { activeRepoId } : {}),
    };
    if (!override) {
      return base;
    }
    return {
      ...base,
      ...override,
      repoConflictStates: override.repoConflictStates ?? repoConflictStates,
    };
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
      summary: computeActivitySummary(tasks, buildSummaryContext()),
      activeSubscriptionCount: subscriptions.countActiveSubscriptions(),
      disposed,
    };
  }

  function notify(): void {
    const snapshot = buildState();
    for (const listener of [...listeners]) {
      listener(snapshot);
    }
  }

  function pushSanitizedLine(
    entry: InternalActivityTaskEntry,
    stream: ActivityOutputStream,
    rawText: string,
    seqOverride?: number,
    timestampMs?: number,
  ): boolean {
    return pushSanitizedActivityLines(
      entry,
      stream,
      rawText,
      maxLinesPerTask,
      now(),
      seqOverride,
      timestampMs,
    );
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
        releaseActivityEntrySubscriptions(removed, false);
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
      releaseActivityEntrySubscriptions(existing, false);
      if (operationIndex.get(existing.operationId) === taskId) {
        operationIndex.delete(existing.operationId);
      }
      const existingIdx = taskOrder.indexOf(taskId);
      if (existingIdx >= 0) {
        taskOrder.splice(existingIdx, 1);
      }
    }

    const entry = createInternalActivityTaskEntry(
      input,
      { instanceId, taskId, operationId },
      input.startedAtMs ?? now(),
    );

    tasksMap.set(taskId, entry);
    taskOrder.unshift(taskId);
    operationIndex.set(operationId, taskId);

    if (input.select !== false || selectedTaskId === null) {
      if (selectedTaskId !== taskId) {
        subscriptions.releaseSelectionCleanups();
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
      subscriptions.releaseSelectionCleanups();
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
    subscriptions.releaseSelectionCleanups();
    selectedTaskId = taskId;
    notify();
    return true;
  }

  function appendOutputForEntry(
    entry: InternalActivityTaskEntry,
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
    releaseActivityEntrySubscriptions(entry, nextStatus === 'cancelled');
    if (selectedTaskId === entry.taskId) {
      subscriptions.releaseSelectionCleanups();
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

  function setActiveRepo(
    repoId: string | null,
    selectionGeneration?: number | null,
  ): void {
    if (disposed) {
      return;
    }
    const nextRepoId =
      typeof repoId === 'string' && repoId.trim().length > 0 ? repoId : null;
    const hasGenArg = selectionGeneration !== undefined;
    const nextGen =
      typeof selectionGeneration === 'number' &&
      Number.isFinite(selectionGeneration)
        ? selectionGeneration
        : null;
    const repoUnchanged = hasActiveRepoScope && activeRepoId === nextRepoId;
    const genUnchanged =
      !hasGenArg ||
      (hasActiveSelectionGenerationScope && activeSelectionGeneration === nextGen);
    if (repoUnchanged && genUnchanged) {
      return;
    }
    hasActiveRepoScope = true;
    activeRepoId = nextRepoId;
    if (hasGenArg) {
      hasActiveSelectionGenerationScope = true;
      activeSelectionGeneration = nextGen;
    }
    notify();
  }

  function syncRepoSnapshot(
    snapshot: RepoSnapshot | null,
    syncOptions?: { setActive?: boolean },
  ): void {
    if (disposed) {
      return;
    }
    const shouldSetActive = syncOptions?.setActive !== false;
    let changed = false;

    if (snapshot === null) {
      if (shouldSetActive && (!hasActiveRepoScope || activeRepoId !== null)) {
        hasActiveRepoScope = true;
        activeRepoId = null;
        changed = true;
      }
    } else {
      const nextConflict = isSnapshotInConflictOrOperation(snapshot);
      if (repoConflictStates.get(snapshot.repoId) !== nextConflict) {
        repoConflictStates.set(snapshot.repoId, nextConflict);
        changed = true;
      }
      if (
        shouldSetActive &&
        (!hasActiveRepoScope || activeRepoId !== snapshot.repoId)
      ) {
        hasActiveRepoScope = true;
        activeRepoId = snapshot.repoId;
        changed = true;
      }
    }

    if (changed) {
      notify();
    }
  }

  function markConflict(
    taskId: string,
    error: CommandError | string | unknown,
    opts?: { message?: string | null; exitCode?: number | null; finishedAtMs?: number },
  ): boolean {
    const entry = tasksMap.get(taskId);
    if (!entry) {
      return false;
    }
    const normalized = redactCommandError(normalizeCommandError(error));
    const effectiveCode: CommandErrorCode =
      typeof error === 'string' ? 'RepoConflict' : normalized.code;
    const { stderrText, systemMessage } = resolveConflictLogOutputs(
      normalized,
      opts?.message,
    );
    if (entry.repoId !== null) {
      repoConflictStates.set(entry.repoId, true);
    }
    return finalizeTask(entry, 'conflict', {
      errorCode: effectiveCode,
      errorSummary: normalized.message,
      exitCode: opts?.exitCode ?? extractExitCodeFromError(normalized),
      stderrText,
      systemMessage,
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
    return finalizeTask(entry, 'failed', {
      errorCode: normalized.code,
      errorSummary: normalized.message,
      exitCode: opts?.exitCode ?? extractExitCodeFromError(normalized),
      stderrText: extractStderrFromError(normalized),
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

  const ingestionHost: ActivityIngestionHost = {
    isDisposed: () => disposed,
    getEntry: (taskId) => tasksMap.get(taskId),
    getTaskIdByOperationId: (operationId) => operationIndex.get(operationId),
    pushLine: pushSanitizedLine,
    appendOutputForEntry,
    finalizeTask,
    markRepoConflictActive: (repoId: string | null) => {
      if (repoId !== null) {
        repoConflictStates.set(repoId, true);
      }
    },
    bindTaskCleanupForInstance: subscriptions.bindTaskCleanupForInstance,
    notify,
  };

  const cancelHost: ActivityCancelHost = {
    isDisposed: () => disposed,
    getEntry: (taskId) => tasksMap.get(taskId),
    getDefaultCancelHandler: () => defaultCancelHandler,
    toPublicRecord,
    pushLine: (entry, stream, rawText) => pushSanitizedLine(entry, stream, rawText),
    notify,
  };

  function clearFinishedTasks(): number {
    let removedCount = 0;
    for (let i = taskOrder.length - 1; i >= 0; i -= 1) {
      const id = taskOrder[i];
      const entry = tasksMap.get(id);
      if (entry && isTerminalActivityStatus(entry.status)) {
        releaseActivityEntrySubscriptions(entry, false);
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
    subscriptions.releaseSelectionCleanups();
    for (const entry of tasksMap.values()) {
      releaseActivityEntrySubscriptions(entry, entry.status === 'running');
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
    getSummary(context?: ActivitySummaryContext): ActivityTaskSummary {
      if (!context) {
        return buildState().summary;
      }
      const tasks: ActivityTaskRecord[] = [];
      for (const id of taskOrder) {
        const entry = tasksMap.get(id);
        if (entry) {
          tasks.push(toPublicRecord(entry));
        }
      }
      return computeActivitySummary(tasks, buildSummaryContext(context));
    },
    getActiveRepoId(): string | null {
      return activeRepoId;
    },
    getActiveSelectionGeneration(): number | null {
      return activeSelectionGeneration;
    },
    setActiveRepo,
    syncRepoSnapshot,
    getActiveSubscriptionCount: subscriptions.countActiveSubscriptions,
    canCancel(
      taskId: string,
      hasOverrideHandler = false,
      context?: ActivityCancelContext,
    ): boolean {
      return canCancelActivityTaskEntry(
        disposed,
        tasksMap.get(taskId),
        defaultCancelHandler,
        hasOverrideHandler,
        resolveCancelSessionScope(context),
      );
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
    ingestStreamFrame: (taskId: string, frame: IpcStreamFrame) =>
      ingestActivityStreamFrame(ingestionHost, taskId, frame),
    ingestHookOutputEvent: (
      envelope: IpcEventEnvelope<ActivityHookOutputPayload>,
    ) => ingestActivityHookOutputEvent(ingestionHost, envelope),
    bindTaskCleanup: subscriptions.bindTaskCleanup,
    bindSelectionCleanup: subscriptions.bindSelectionCleanup,
    attachIpcChannel: subscriptions.attachIpcChannel,
    subscribeTaskIpcEvent: <T = unknown>(
      taskId: string,
      eventName: string,
      handler: (envelope: IpcEventEnvelope<T>) => void,
    ) => subscribeActivityTaskIpcEvent(ingestionHost, taskId, eventName, handler),
    completeTask,
    markConflict,
    failTask,
    markCancelled,
    requestCancel: (
      taskId: string,
      overrideHandler?: ActivityCancelHandler,
      context?: ActivityCancelContext,
    ) =>
      requestActivityTaskCancel(
        cancelHost,
        taskId,
        overrideHandler,
        resolveCancelSessionScope(context),
      ),
    clearFinishedTasks,
    dispose,
  };
}

/** 导出后端 Hook 输出事件名以便测试与上层统一消费 */
export const ACTIVITY_COMMIT_HOOK_EVENT = REPO_COMMIT_HOOK_OUTPUT_EVENT;
