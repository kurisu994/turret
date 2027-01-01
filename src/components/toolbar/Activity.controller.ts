import {
  normalizeCommandError,
  type CommandError,
  type CommandErrorCode,
  type IpcEventEnvelope,
  type IpcStreamFrame,
  type RepoOperationKind,
  type RepoSnapshot,
} from '$lib/ipc';
import { REPO_COMMIT_HOOK_OUTPUT_EVENT } from '$stores/draft.svelte';
import {
  isSnapshotWithActiveOperation,
  isSnapshotWithUnresolvedConflicts,
} from '../../app/sync-outcome';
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
  inferConflictOperationKind,
  isConflictOperationKindCompatible,
  isSnapshotStaleForPendingConflict,
  normalizeActiveOperationKind,
  pushSanitizedActivityLines,
  releaseActivityEntrySubscriptions,
  resolveErrorLogOutputs,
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
  type ActivityRepoConflictState,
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
  const repoConflictTracking = new Map<string, ActivityRepoConflictState>();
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

  function cloneRepoConflictTracking(): Map<string, ActivityRepoConflictState> {
    const copy = new Map<string, ActivityRepoConflictState>();
    for (const [repoId, state] of repoConflictTracking.entries()) {
      copy.set(repoId, {
        ...state,
        recoveredConflictTaskIds: state.recoveredConflictTaskIds
          ? [...state.recoveredConflictTaskIds]
          : [],
      });
    }
    return copy;
  }

  /** 判断两个已恢复冲突任务 ID 数组内容是否一致 */
  function areTaskIdListsEqual(
    a: readonly string[] | undefined,
    b: readonly string[] | undefined,
  ): boolean {
    const listA = a ?? [];
    const listB = b ?? [];
    if (listA.length !== listB.length) {
      return false;
    }
    for (let i = 0; i < listA.length; i += 1) {
      if (listA[i] !== listB[i]) {
        return false;
      }
    }
    return true;
  }

  /** 将指定仓库当前全部已存在冲突任务归入「已确认恢复」历史边界（禁止后续外部新冲突跨越边界复活旧任务，R3-P2-06） */
  function collectRecoveredConflictTaskIds(
    repoId: string,
    prev?: ActivityRepoConflictState,
  ): string[] {
    const merged = new Set<string>(prev?.recoveredConflictTaskIds ?? []);
    if (prev?.activeConflictTaskId !== null && prev?.activeConflictTaskId !== undefined) {
      merged.add(prev.activeConflictTaskId);
    }
    for (const id of taskOrder) {
      const entry = tasksMap.get(id);
      if (entry && entry.repoId === repoId && entry.status === 'conflict') {
        merged.add(entry.taskId);
      }
    }
    return [...merged];
  }

  /** 判断传入仓库快照相较于该仓库已记录的最新版本水位是否为乱序迟到的过期旧快照（R3-P2-06） */
  function isStaleRepoSnapshot(
    snapshot: RepoSnapshot,
    prev?: ActivityRepoConflictState,
  ): boolean {
    if (prev === undefined || prev.snapshotStateVersion === null) {
      return false;
    }
    if (snapshot.stateVersion < prev.snapshotStateVersion) {
      return true;
    }
    if (
      snapshot.stateVersion === prev.snapshotStateVersion &&
      prev.snapshotIndexVersion !== null &&
      snapshot.indexVersion < prev.snapshotIndexVersion
    ) {
      return true;
    }
    return false;
  }

  function recordRepoConflictMarked(
    repoId: string | null,
    taskId: string,
    conflictOperationKind?: RepoOperationKind | null,
  ): void {
    if (repoId === null) {
      return;
    }
    const prev = repoConflictTracking.get(repoId);
    const alreadyUnresolved = prev?.hasUnresolvedConflicts === true;
    const nextRecoveredIds = (prev?.recoveredConflictTaskIds ?? []).filter(
      (id) => id !== taskId,
    );
    const resolvedConflictOpKind =
      normalizeActiveOperationKind(conflictOperationKind) ??
      normalizeActiveOperationKind(prev?.activeOperationKind) ??
      null;
    const nextState: ActivityRepoConflictState = {
      hasUnresolvedConflicts: alreadyUnresolved,
      hasActiveOperation: prev?.hasActiveOperation ?? false,
      activeOperationKind: prev?.activeOperationKind ?? null,
      snapshotStateVersion: prev?.snapshotStateVersion ?? null,
      snapshotIndexVersion: prev?.snapshotIndexVersion ?? null,
      // 尚未收到显示未解决冲突的权威快照（例如写后重扫失败）时，置位 pendingRescanConflict 并锚定冲突前快照版本
      pendingRescanConflict: !alreadyUnresolved,
      conflictRecordedAtStateVersion: prev?.snapshotStateVersion ?? null,
      conflictRecordedAtIndexVersion: prev?.snapshotIndexVersion ?? null,
      activeConflictTaskId: taskId,
      activeConflictOperationKind: resolvedConflictOpKind,
      recoveredConflictTaskIds: nextRecoveredIds,
    };
    repoConflictTracking.set(repoId, nextState);
    repoConflictStates.set(repoId, true);
  }

  /** 将已确认过期的历史冲突任务写入恢复边界但不激活当前冲突或 pendingRescanConflict（R3-P2-06） */
  function recordStaleConflictTaskAsRecovered(
    repoId: string | null,
    taskId: string,
  ): void {
    if (repoId === null) {
      return;
    }
    const prev = repoConflictTracking.get(repoId);
    if (prev === undefined) {
      return;
    }
    const prevIds = prev.recoveredConflictTaskIds ?? [];
    if (prevIds.includes(taskId)) {
      return;
    }
    repoConflictTracking.set(repoId, {
      ...prev,
      recoveredConflictTaskIds: [...prevIds, taskId],
    });
  }

  /** 判断给定快照版本号是否严格落后于控制器已确认的仓库版本水位（R3-P2-06） */
  function isConflictVersionStaleAgainstTracking(
    repoId: string | null,
    snapshotStateVersion: number | null | undefined,
    snapshotIndexVersion: number | null | undefined,
  ): boolean {
    if (
      repoId === null ||
      typeof snapshotStateVersion !== 'number' ||
      !Number.isFinite(snapshotStateVersion)
    ) {
      return false;
    }
    const prev = repoConflictTracking.get(repoId);
    if (prev === undefined || prev.snapshotStateVersion === null) {
      return false;
    }
    if (snapshotStateVersion < prev.snapshotStateVersion) {
      return true;
    }
    if (
      snapshotStateVersion === prev.snapshotStateVersion &&
      typeof snapshotIndexVersion === 'number' &&
      Number.isFinite(snapshotIndexVersion) &&
      prev.snapshotIndexVersion !== null &&
      snapshotIndexVersion < prev.snapshotIndexVersion
    ) {
      return true;
    }
    return false;
  }

  function buildSummaryContext(
    override?: ActivitySummaryContext,
  ): ActivitySummaryContext {
    const base: ActivitySummaryContext = {
      repoConflictStates,
      repoConflictTracking,
      ...(hasActiveRepoScope ? { activeRepoId } : {}),
    };
    if (!override) {
      return base;
    }
    return {
      ...base,
      ...override,
      repoConflictStates: override.repoConflictStates ?? repoConflictStates,
      repoConflictTracking: override.repoConflictTracking ?? repoConflictTracking,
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
    const trackingSnapshot = cloneRepoConflictTracking();
    return {
      tasks,
      selectedTaskId,
      summary: computeActivitySummary(tasks, {
        ...buildSummaryContext(),
        repoConflictTracking: trackingSnapshot,
      }),
      repoConflictTracking: trackingSnapshot,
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

    // 若同 taskId 被重启，同步解除该 taskId 此前在恢复边界中的历史标记，避免新实例被误判
    if (entry.repoId !== null) {
      const prevTracking = repoConflictTracking.get(entry.repoId);
      if (
        prevTracking?.recoveredConflictTaskIds !== undefined &&
        prevTracking.recoveredConflictTaskIds.includes(taskId)
      ) {
        repoConflictTracking.set(entry.repoId, {
          ...prevTracking,
          recoveredConflictTaskIds: prevTracking.recoveredConflictTaskIds.filter(
            (id) => id !== taskId,
          ),
        });
      }
    }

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
    if (entry.operationType === 'operation_exit' && entry.repoId !== null) {
      const isStaleExitSession =
        entry.selectionGeneration !== null &&
        hasActiveSelectionGenerationScope &&
        activeSelectionGeneration !== null &&
        activeRepoId === entry.repoId &&
        entry.selectionGeneration !== activeSelectionGeneration;
      const prev = repoConflictTracking.get(entry.repoId);
      if (!isStaleExitSession && prev !== undefined && !prev.hasUnresolvedConflicts) {
        repoConflictTracking.set(entry.repoId, {
          ...prev,
          pendingRescanConflict: false,
          conflictRecordedAtStateVersion: null,
          conflictRecordedAtIndexVersion: null,
          activeConflictTaskId: null,
          activeConflictOperationKind: null,
          recoveredConflictTaskIds: collectRecoveredConflictTaskIds(
            entry.repoId,
            prev,
          ),
        });
        repoConflictStates.set(entry.repoId, false);
      }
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
    syncOptions?: { setActive?: boolean; selectionGeneration?: number | null },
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
      // W3B-R1-P1-08：若快照显式归属同仓旧选择代次，绝不覆写当前重开会话的活跃冲突状态与版本水位
      if (
        typeof syncOptions?.selectionGeneration === 'number' &&
        Number.isFinite(syncOptions.selectionGeneration) &&
        hasActiveSelectionGenerationScope &&
        activeSelectionGeneration !== null &&
        activeRepoId === snapshot.repoId &&
        syncOptions.selectionGeneration !== activeSelectionGeneration
      ) {
        return;
      }
      const prev = repoConflictTracking.get(snapshot.repoId);

      // R3-P2-06：严格按仓库与快照版本号拒收过期旧快照，防止乱序迟到快照使缓存版本和状态回退
      if (isStaleRepoSnapshot(snapshot, prev)) {
        if (
          shouldSetActive &&
          (!hasActiveRepoScope || activeRepoId !== snapshot.repoId)
        ) {
          hasActiveRepoScope = true;
          activeRepoId = snapshot.repoId;
          changed = true;
        }
        if (changed) {
          notify();
        }
        return;
      }

      const nextUnresolved = isSnapshotWithUnresolvedConflicts(snapshot);
      const nextActiveOp = isSnapshotWithActiveOperation(snapshot);

      // 若之前因重扫失败置位 pendingRescanConflict 且此次收到的仍是旧版本干净快照，绝不误清待决冲突态
      const keepPendingConflict = isSnapshotStaleForPendingConflict(
        snapshot,
        prev,
      );

      let nextRecoveredIds = prev?.recoveredConflictTaskIds
        ? [...prev.recoveredConflictTaskIds]
        : [];
      let nextActiveConflictTaskId =
        prev?.activeConflictTaskId !== undefined &&
        prev.activeConflictTaskId !== null &&
        tasksMap.has(prev.activeConflictTaskId) &&
        !nextRecoveredIds.includes(prev.activeConflictTaskId)
          ? prev.activeConflictTaskId
          : null;
      let nextActiveConflictOpKind: RepoOperationKind | null =
        nextActiveConflictTaskId !== null
          ? (prev?.activeConflictOperationKind ??
            tasksMap.get(nextActiveConflictTaskId)?.conflictOperationKind ??
            null)
          : null;

      // R3-P2-06：当新快照的进行中操作类型与历史活跃冲突任务不匹配（如外部中止 Merge 后产生新 Rebase 冲突，未观察到中间干净快照）时，
      // 将原冲突任务不可逆地归入已恢复历史边界，严禁跨操作类型沿用或复活旧冲突任务。
      if (nextActiveConflictTaskId !== null) {
        const activeEntry = tasksMap.get(nextActiveConflictTaskId);
        const resolvedActiveTaskOpKind =
          normalizeActiveOperationKind(nextActiveConflictOpKind) ??
          inferConflictOperationKind({
            explicitOperationKind: activeEntry?.conflictOperationKind ?? null,
            operationType: activeEntry?.operationType ?? null,
            title: activeEntry?.title ?? null,
          });
        if (
          !isConflictOperationKindCompatible(
            resolvedActiveTaskOpKind,
            snapshot.operationKind,
          )
        ) {
          if (!nextRecoveredIds.includes(nextActiveConflictTaskId)) {
            nextRecoveredIds.push(nextActiveConflictTaskId);
          }
          nextActiveConflictTaskId = null;
          nextActiveConflictOpKind = null;
        }
      }

      if (nextUnresolved) {
        if (nextActiveConflictTaskId === null) {
          for (const id of taskOrder) {
            const candidate = tasksMap.get(id);
            if (!candidate || candidate.repoId !== snapshot.repoId) {
              continue;
            }
            if (
              candidate.status === 'completed' &&
              candidate.operationType === 'operation_exit'
            ) {
              break;
            }
            if (candidate.status === 'conflict') {
              // R3-P2-06：禁止跨越已确认恢复的边界重新激活历史冲突任务
              if (nextRecoveredIds.includes(candidate.taskId)) {
                break;
              }
              const candidateOpKind = inferConflictOperationKind({
                explicitOperationKind: candidate.conflictOperationKind,
                operationType: candidate.operationType,
                title: candidate.title,
              });
              // R3-P2-06：操作类型与新快照不匹配的旧冲突任务同样归入历史边界，绝不跨操作沿用
              if (
                !isConflictOperationKindCompatible(
                  candidateOpKind,
                  snapshot.operationKind,
                )
              ) {
                nextRecoveredIds.push(candidate.taskId);
                continue;
              }
              nextActiveConflictTaskId = candidate.taskId;
              nextActiveConflictOpKind = candidateOpKind;
              break;
            }
          }
        }
      } else if (!keepPendingConflict && !nextActiveOp) {
        // 仓库已彻底退出冲突与进行中操作：收敛当前冲突任务为历史态，并记录已确认恢复边界
        nextActiveConflictTaskId = null;
        nextActiveConflictOpKind = null;
        nextRecoveredIds = collectRecoveredConflictTaskIds(snapshot.repoId, prev);
      }

      const nextTracking: ActivityRepoConflictState = {
        hasUnresolvedConflicts: nextUnresolved,
        hasActiveOperation: nextActiveOp,
        activeOperationKind: snapshot.operationKind,
        snapshotStateVersion: snapshot.stateVersion,
        snapshotIndexVersion: snapshot.indexVersion,
        pendingRescanConflict: keepPendingConflict,
        conflictRecordedAtStateVersion: keepPendingConflict
          ? (prev?.conflictRecordedAtStateVersion ?? null)
          : null,
        conflictRecordedAtIndexVersion: keepPendingConflict
          ? (prev?.conflictRecordedAtIndexVersion ?? null)
          : null,
        activeConflictTaskId: nextActiveConflictTaskId,
        activeConflictOperationKind: nextActiveConflictOpKind,
        recoveredConflictTaskIds: nextRecoveredIds,
      };

      const trackingChanged =
        prev === undefined ||
        prev.hasUnresolvedConflicts !== nextTracking.hasUnresolvedConflicts ||
        prev.hasActiveOperation !== nextTracking.hasActiveOperation ||
        prev.activeOperationKind !== nextTracking.activeOperationKind ||
        prev.snapshotStateVersion !== nextTracking.snapshotStateVersion ||
        prev.snapshotIndexVersion !== nextTracking.snapshotIndexVersion ||
        prev.pendingRescanConflict !== nextTracking.pendingRescanConflict ||
        prev.conflictRecordedAtStateVersion !==
          nextTracking.conflictRecordedAtStateVersion ||
        prev.conflictRecordedAtIndexVersion !==
          nextTracking.conflictRecordedAtIndexVersion ||
        prev.activeConflictTaskId !== nextTracking.activeConflictTaskId ||
        prev.activeConflictOperationKind !==
          nextTracking.activeConflictOperationKind ||
        !areTaskIdListsEqual(
          prev.recoveredConflictTaskIds,
          nextTracking.recoveredConflictTaskIds,
        );

      if (trackingChanged) {
        repoConflictTracking.set(snapshot.repoId, nextTracking);
        repoConflictStates.set(
          snapshot.repoId,
          nextTracking.hasUnresolvedConflicts || nextTracking.pendingRescanConflict,
        );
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
    opts?: {
      message?: string | null;
      exitCode?: number | null;
      finishedAtMs?: number;
      snapshotStateVersion?: number | null;
      snapshotIndexVersion?: number | null;
      operationKind?: RepoOperationKind | null;
      stale?: boolean;
    },
  ): boolean {
    const entry = tasksMap.get(taskId);
    if (!entry) {
      return false;
    }
    const normalized = redactCommandError(normalizeCommandError(error));
    const effectiveCode: CommandErrorCode =
      typeof error === 'string' ? 'RepoConflict' : normalized.code;
    const { stderrText, systemMessage } = resolveErrorLogOutputs(
      normalized,
      opts?.message,
    );
    const prevTracking =
      entry.repoId !== null ? repoConflictTracking.get(entry.repoId) : undefined;
    const inferredOpKind = inferConflictOperationKind({
      explicitOperationKind: opts?.operationKind ?? null,
      error: normalized,
      operationType: entry.operationType,
      title: entry.title,
      fallbackOperationKind: prevTracking?.activeOperationKind ?? null,
    });
    entry.conflictOperationKind = inferredOpKind;

    // R3-P2-06 / W3B-R1-P1-08：已确认过期的旧快照冲突终态，或归属同仓已离开旧选择代次的迟到冲突任务
    // 仅将对应历史任务落定为终态并归入恢复边界，严禁更新当前重开会话的活跃冲突计数、冲突跟踪或 pendingRescanConflict。
    const isStaleSessionOutcome =
      entry.repoId !== null &&
      entry.selectionGeneration !== null &&
      hasActiveSelectionGenerationScope &&
      activeSelectionGeneration !== null &&
      activeRepoId === entry.repoId &&
      entry.selectionGeneration !== activeSelectionGeneration;
    const isStaleConflictOutcome =
      opts?.stale === true ||
      isStaleSessionOutcome ||
      isConflictVersionStaleAgainstTracking(
        entry.repoId,
        opts?.snapshotStateVersion,
        opts?.snapshotIndexVersion,
      );
    if (isStaleConflictOutcome) {
      recordStaleConflictTaskAsRecovered(entry.repoId, entry.taskId);
    } else {
      recordRepoConflictMarked(entry.repoId, entry.taskId, inferredOpKind);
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
    // R2-P2-03：与冲突路径共享脱敏、去重后的诊断提取逻辑，防止 details 缺失时终端日志为空
    const { stderrText, systemMessage } = resolveErrorLogOutputs(normalized);
    return finalizeTask(entry, 'failed', {
      errorCode: normalized.code,
      errorSummary: normalized.message,
      exitCode: opts?.exitCode ?? extractExitCodeFromError(normalized),
      stderrText,
      systemMessage,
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
    markRepoConflictActive: (
      repoId: string | null,
      taskId?: string,
      conflictOperationKind?: RepoOperationKind | null,
    ) => {
      if (repoId !== null && taskId !== undefined) {
        recordRepoConflictMarked(repoId, taskId, conflictOperationKind);
      } else if (repoId !== null) {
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
    const removedIds = new Set<string>();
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
        removedIds.add(id);
        removedCount += 1;
      }
    }

    // R3-P2-05：清理已完成任务时仅解除已删除任务 ID 的展示关联，
    // 完整保留各仓库未恢复冲突状态与 pendingRescanConflict 待补扫证据
    if (removedIds.size > 0) {
      for (const [repoId, tracking] of repoConflictTracking.entries()) {
        if (
          tracking.activeConflictTaskId !== null &&
          removedIds.has(tracking.activeConflictTaskId)
        ) {
          repoConflictTracking.set(repoId, {
            ...tracking,
            activeConflictTaskId: null,
            activeConflictOperationKind: null,
          });
        }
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
    isRepoSnapshotStale(snapshot: RepoSnapshot): boolean {
      return isStaleRepoSnapshot(snapshot, repoConflictTracking.get(snapshot.repoId));
    },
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
