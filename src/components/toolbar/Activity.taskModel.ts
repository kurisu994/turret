import type {
  CommandError,
  CommandErrorCode,
  IpcChannelLike,
  IpcStreamFrame,
  RepoOperationKind,
  RepoSnapshot,
} from '$lib/ipc';
import {
  classifyRepoConflictError,
  extractPrimaryCommandErrorDetails,
  isSnapshotWithActiveOperation,
  isSnapshotWithUnresolvedConflicts,
  matchesExplicitExecutionFailureDiagnostic,
  matchesStrictGitConflictDiagnosticText,
} from '../../app/sync-outcome';
import { redactActivityText } from './Activity.redact';
import {
  isTerminalActivityStatus,
  type ActivityCancelHandler,
  type ActivityConflictTaskDisplayState,
  type ActivityOutputLine,
  type ActivityOutputStream,
  type ActivityRepoConflictState,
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
  /** 冲突任务对应的进行中操作类型（如 Merging / Rebasing），用于阻止跨操作类型复活旧冲突任务（R3-P2-06） */
  conflictOperationKind: RepoOperationKind | null;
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

/** 规范化有效的进行中仓库操作类型（仅 Merging / Rebasing / CherryPicking / Reverting 返回对应值，其余返回 null） */
export function normalizeActiveOperationKind(
  raw: unknown,
): Exclude<RepoOperationKind, 'None'> | null {
  if (
    raw === 'Merging' ||
    raw === 'Rebasing' ||
    raw === 'CherryPicking' ||
    raw === 'Reverting'
  ) {
    return raw;
  }
  return null;
}

/** 从冲突错误详情、任务类型、标题与回退上下文推导该冲突任务所属的进行中操作类型（R3-P2-06） */
export function inferConflictOperationKind(params: {
  explicitOperationKind?: RepoOperationKind | null;
  error?: CommandError | null;
  operationType?: string | null;
  title?: string | null;
  fallbackOperationKind?: RepoOperationKind | null;
}): Exclude<RepoOperationKind, 'None'> | null {
  const fromExplicit = normalizeActiveOperationKind(params.explicitOperationKind);
  if (fromExplicit !== null) {
    return fromExplicit;
  }

  if (params.error !== null && params.error !== undefined) {
    const details = params.error.details;
    if (details !== null && typeof details === 'object') {
      const directKind = normalizeActiveOperationKind(
        Reflect.get(details, 'operationKind'),
      );
      if (directKind !== null) {
        return directKind;
      }
      const primaryDetails: unknown = Reflect.get(details, 'primaryDetails');
      if (primaryDetails !== null && typeof primaryDetails === 'object') {
        const nestedKind = normalizeActiveOperationKind(
          Reflect.get(primaryDetails, 'operationKind'),
        );
        if (nestedKind !== null) {
          return nestedKind;
        }
      }
    }
    const primary = extractPrimaryCommandErrorDetails(params.error);
    switch (primary.reason) {
      case 'merge_conflict':
        return 'Merging';
      case 'rebase_conflict':
        return 'Rebasing';
      case 'cherry_pick_conflict':
        return 'CherryPicking';
      case 'revert_conflict':
        return 'Reverting';
    }
  }

  const opType = params.operationType ?? '';
  if (opType === 'branch_merge') {
    return 'Merging';
  }
  if (opType === 'branch_rebase') {
    return 'Rebasing';
  }

  const title = params.title ?? '';
  if (/\(\s*Rebasing\s*\)|\bGit Pull\s*\(\s*Rebase\s*\)|^Rebase\b/i.test(title)) {
    return 'Rebasing';
  }
  if (/\(\s*Merging\s*\)|\bGit Pull\s*\(\s*Merge\s*\)|^Merge\b/i.test(title)) {
    return 'Merging';
  }
  if (/\(\s*CherryPicking\s*\)|\bCherry-?pick\b/i.test(title)) {
    return 'CherryPicking';
  }
  if (/\(\s*Reverting\s*\)|\bRevert\b/i.test(title)) {
    return 'Reverting';
  }

  const msg = params.error?.message ?? '';
  if (/\bgit\s+rebase\b/i.test(msg)) {
    return 'Rebasing';
  }
  if (/\bgit\s+merge\b/i.test(msg)) {
    return 'Merging';
  }
  if (/\bgit\s+cherry-pick\b/i.test(msg)) {
    return 'CherryPicking';
  }
  if (/\bgit\s+revert\b/i.test(msg)) {
    return 'Reverting';
  }

  return normalizeActiveOperationKind(params.fallbackOperationKind);
}

/** 校验冲突任务的操作类型是否与目标快照的进行中操作类型兼容（跨操作类型冲突禁止沿用或复活旧任务，R3-P2-06） */
export function isConflictOperationKindCompatible(
  taskOperationKind: RepoOperationKind | null | undefined,
  snapshotOperationKind: RepoOperationKind | null | undefined,
): boolean {
  const normalizedTask = normalizeActiveOperationKind(taskOperationKind);
  if (normalizedTask === null) {
    return true;
  }
  if (snapshotOperationKind === 'None') {
    return false;
  }
  const normalizedSnap = normalizeActiveOperationKind(snapshotOperationKind);
  if (normalizedSnap === null) {
    return true;
  }
  return normalizedTask === normalizedSnap;
}

/** 推导单个公开任务记录的冲突操作类型（优先使用已记录字段，缺失时按任务元信息回退） */
function resolveTaskConflictOperationKind(
  task: ActivityTaskRecord,
): Exclude<RepoOperationKind, 'None'> | null {
  return inferConflictOperationKind({
    explicitOperationKind: task.conflictOperationKind ?? null,
    operationType: task.operationType,
    title: task.title,
  });
}

/** 获取指定仓库任务列表（按时间倒序，索引 0 最新）中尚未被 operation_exit 恢复的最新冲突任务 ID */
function findLatestUnrecoveredConflictTaskId(
  tasks: readonly ActivityTaskRecord[],
  targetRepoId: string | null,
  expectedOperationKind?: RepoOperationKind | null,
): string | null {
  for (const task of tasks) {
    if (task.repoId !== targetRepoId) {
      continue;
    }
    if (task.status === 'conflict') {
      if (
        expectedOperationKind !== undefined &&
        !isConflictOperationKindCompatible(
          resolveTaskConflictOperationKind(task),
          expectedOperationKind,
        )
      ) {
        continue;
      }
      return task.taskId;
    }
    if (task.status === 'completed' && task.operationType === 'operation_exit') {
      return null;
    }
  }
  return null;
}

/** 判断传入快照相较于冲突发生时已记录的基准版本是否仍为未更新的旧快照（如写后重扫失败残留的旧干净快照） */
export function isSnapshotStaleForPendingConflict(
  snapshot: RepoSnapshot,
  tracking: ActivityRepoConflictState | null | undefined,
): boolean {
  if (tracking === null || tracking === undefined || !tracking.pendingRescanConflict) {
    return false;
  }
  if (isSnapshotWithUnresolvedConflicts(snapshot)) {
    return false;
  }
  if (tracking.conflictRecordedAtStateVersion === null) {
    return true;
  }
  if (snapshot.stateVersion < tracking.conflictRecordedAtStateVersion) {
    return true;
  }
  if (snapshot.stateVersion === tracking.conflictRecordedAtStateVersion) {
    return (
      tracking.conflictRecordedAtIndexVersion === null ||
      snapshot.indexVersion <= tracking.conflictRecordedAtIndexVersion
    );
  }
  return false;
}

/** 单个仓库在活动摘要与任务详情中的三态裁决结果 */
interface ResolvedRepoConflictLifecycle {
  hasUnresolvedConflict: boolean;
  hasPendingContinue: boolean;
  /** 当前轮仍关联的未恢复冲突任务 ID（已彻底恢复时为 null） */
  activeConflictTaskId: string | null;
}

/** 校验候选冲突任务 ID 是否仍在当前任务列表中、未跨越恢复边界，且与当前进行中操作类型一致 */
function resolveLiveConflictTaskId(
  tasks: readonly ActivityTaskRecord[],
  repoId: string | null,
  candidateTaskId: string | null,
  recoveredIds?: readonly string[],
  expectedOperationKind?: RepoOperationKind | null,
  trackedConflictOpKind?: RepoOperationKind | null,
): string | null {
  if (candidateTaskId === null) {
    return null;
  }
  if (recoveredIds !== undefined && recoveredIds.includes(candidateTaskId)) {
    return null;
  }
  const matched = tasks.find(
    (task) =>
      task.taskId === candidateTaskId &&
      task.repoId === repoId &&
      task.status === 'conflict',
  );
  if (!matched) {
    return null;
  }
  if (expectedOperationKind !== undefined && expectedOperationKind !== null) {
    const effectiveTaskOpKind =
      normalizeActiveOperationKind(trackedConflictOpKind) ??
      resolveTaskConflictOperationKind(matched);
    if (!isConflictOperationKindCompatible(effectiveTaskOpKind, expectedOperationKind)) {
      return null;
    }
  }
  return matched.taskId;
}

/** 判断传入快照版本是否早于追踪表已确认的最新快照版本（拦截乱序迟到旧快照） */
function isSnapshotOlderThanTracked(
  snapshot: RepoSnapshot,
  tracking: ActivityRepoConflictState | null,
): boolean {
  if (tracking === null || tracking.snapshotStateVersion === null) {
    return false;
  }
  if (snapshot.stateVersion < tracking.snapshotStateVersion) {
    return true;
  }
  if (
    snapshot.stateVersion === tracking.snapshotStateVersion &&
    tracking.snapshotIndexVersion !== null &&
    snapshot.indexVersion < tracking.snapshotIndexVersion
  ) {
    return true;
  }
  return false;
}

/** 综合任务顺序、控制器冲突周期追踪与最新权威快照，裁决单个仓库当前的未解决冲突与待继续状态 */
function resolveRepoConflictLifecycle(
  tasks: readonly ActivityTaskRecord[],
  repoId: string | null,
  context?: ActivitySummaryContext,
): ResolvedRepoConflictLifecycle {
  const tracking =
    repoId !== null ? (context?.repoConflictTracking?.get(repoId) ?? null) : null;
  const rawActiveSnap =
    repoId !== null &&
    context?.activeSnapshot !== undefined &&
    context.activeSnapshot !== null &&
    context.activeSnapshot.repoId === repoId
      ? context.activeSnapshot
      : null;
  // R3-P2-06：忽略版本号早于控制器已记录水位的过期旧快照
  const activeSnap =
    rawActiveSnap !== null && !isSnapshotOlderThanTracked(rawActiveSnap, tracking)
      ? rawActiveSnap
      : null;

  const expectedOperationKind: RepoOperationKind | null =
    activeSnap !== null
      ? activeSnap.operationKind
      : (tracking?.activeOperationKind ?? null);

  const latestOrderConflictTaskId = findLatestUnrecoveredConflictTaskId(
    tasks,
    repoId,
    expectedOperationKind,
  );
  // R3-P2-06：存在控制器追踪态时严格以 tracking.activeConflictTaskId 为准，同时校验已恢复边界与操作类型一致，
  // 绝不跨越恢复边界或跨操作类型复活旧冲突任务；仅在无 tracking 的纯无状态调用时回落任务顺序。
  const effectiveActiveTaskId =
    tracking !== null
      ? resolveLiveConflictTaskId(
          tasks,
          repoId,
          tracking.activeConflictTaskId,
          tracking.recoveredConflictTaskIds,
          expectedOperationKind,
          tracking.activeConflictOperationKind ?? null,
        )
      : latestOrderConflictTaskId;

  if (activeSnap !== null) {
    // 1. R3-P2-05：最新快照自身证实存在未解决冲突文件时，当前冲突状态独立于历史任务是否存在
    if (isSnapshotWithUnresolvedConflicts(activeSnap)) {
      return {
        hasUnresolvedConflict: true,
        hasPendingContinue: false,
        activeConflictTaskId: effectiveActiveTaskId,
      };
    }

    // 2. R2-P2-01 & R3-P2-05：真实冲突后写后重扫失败导致外部快照停留在旧干净版本时，
    //    即便历史任务已被「清理已完成」移除，仍保留 pendingRescanConflict 待补扫冲突计数
    if (isSnapshotStaleForPendingConflict(activeSnap, tracking)) {
      return {
        hasUnresolvedConflict: true,
        hasPendingContinue: false,
        activeConflictTaskId: effectiveActiveTaskId,
      };
    }

    // 3. 新鲜权威快照证实当前无未解决冲突文件：
    //    - 若仍处于 Merging/Rebasing 等进行中操作，统一归类为「等待 Continue 的进行中操作」，绝不误计冲突为 1；
    //    - 仅当当前轮冲突尚未通过恢复清空（effectiveActiveTaskId !== null）时，该任务才标注为待继续，
    //      历史已恢复冲突即便在后续干净 Rebasing 中也恒为历史态。
    if (isSnapshotWithActiveOperation(activeSnap)) {
      return {
        hasUnresolvedConflict: false,
        hasPendingContinue: true,
        activeConflictTaskId: effectiveActiveTaskId,
      };
    }

    return {
      hasUnresolvedConflict: false,
      hasPendingContinue: false,
      activeConflictTaskId: null,
    };
  }

  if (tracking !== null) {
    // R3-P2-05：当前未解决冲突与待补扫冲突计数独立于历史任务是否仍保留
    if (tracking.hasUnresolvedConflicts || tracking.pendingRescanConflict) {
      return {
        hasUnresolvedConflict: true,
        hasPendingContinue: false,
        activeConflictTaskId: effectiveActiveTaskId,
      };
    }
    if (tracking.hasActiveOperation) {
      return {
        hasUnresolvedConflict: false,
        hasPendingContinue: true,
        activeConflictTaskId: effectiveActiveTaskId,
      };
    }
    return {
      hasUnresolvedConflict: false,
      hasPendingContinue: false,
      activeConflictTaskId: null,
    };
  }

  // 兼容直接传入旧 repoConflictStates 布尔表的单元测试调用
  if (repoId !== null && context?.repoConflictStates?.has(repoId)) {
    const legacyActive = context.repoConflictStates.get(repoId) === true;
    return {
      hasUnresolvedConflict: legacyActive && latestOrderConflictTaskId !== null,
      hasPendingContinue: false,
      activeConflictTaskId: legacyActive ? latestOrderConflictTaskId : null,
    };
  }

  return {
    hasUnresolvedConflict: latestOrderConflictTaskId !== null,
    hasPendingContinue: false,
    activeConflictTaskId: latestOrderConflictTaskId,
  };
}

/**
 * 判定单条历史/当前冲突任务（task.status === 'conflict'）的展示生命周期（R2-P2-01）：
 * - 'active_conflict'：所属仓库当前仍存在未解决冲突且该任务正是当前轮最新冲突任务；
 * - 'pending_continue'：所属仓库当前已清零冲突文件但仍处于本轮等待 Continue 的进行中操作；
 * - 'resolved_history'：已通过 Abort/Continue 恢复、被后续步骤取代或恢复后进入其他无冲突操作的历史记录
 *   （原任务 status 与诊断日志原样保留，UI 不再误显「冲突待解决」）。
 */
export function resolveActivityTaskConflictDisplayState(
  task: ActivityTaskRecord,
  tasks: readonly ActivityTaskRecord[],
  context?: ActivitySummaryContext,
): ActivityConflictTaskDisplayState {
  if (task.status !== 'conflict') {
    return 'resolved_history';
  }
  const lifecycle = resolveRepoConflictLifecycle(tasks, task.repoId, context);
  if (
    lifecycle.activeConflictTaskId === null ||
    lifecycle.activeConflictTaskId !== task.taskId
  ) {
    return 'resolved_history';
  }
  if (lifecycle.hasUnresolvedConflict) {
    return 'active_conflict';
  }
  if (lifecycle.hasPendingContinue) {
    return 'pending_continue';
  }
  return 'resolved_history';
}

/**
 * 计算活动任务集合的聚合计数与当前活跃摘要（可恢复冲突态单独计数，不计入红色失败数）：
 * - 历史冲突任务记录及其诊断输出原样保留，不通过删改历史状态消掉记录；
 * - 严格区分三类状态（R2-P2-01）：
 *   1. 当前未解决冲突（conflictCount）：仅当仓库当前存在未解决冲突文件，或真实冲突后重扫失败快照过旧时计 1；
 *   2. 等待 Continue 的进行中操作（pendingContinueCount）：冲突已清零或无冲突但仍处于 Merging/Rebasing 等进行中操作时计 1，不计入 conflictCount；
 *   3. 历史已恢复冲突：已恢复干净或恢复后再触发干净 Rebasing 时，绝不重新点亮冲突徽标。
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

  let conflictCount = 0;
  let pendingContinueCount = 0;
  const hasActiveRepoScope =
    context?.activeRepoId !== undefined || context?.activeSnapshot !== undefined;

  if (hasActiveRepoScope) {
    const effectiveActiveRepoId =
      context?.activeRepoId !== undefined
        ? context.activeRepoId
        : (context?.activeSnapshot?.repoId ?? null);

    if (effectiveActiveRepoId !== null) {
      const lifecycle = resolveRepoConflictLifecycle(
        tasks,
        effectiveActiveRepoId,
        context,
      );
      if (lifecycle.hasUnresolvedConflict) {
        conflictCount = 1;
      } else if (lifecycle.hasPendingContinue) {
        pendingContinueCount = 1;
      }
    }
  } else {
    const evaluatedRepos = new Set<string | null>(conflictRepoKeys);
    if (context?.repoConflictTracking) {
      for (const repoKey of context.repoConflictTracking.keys()) {
        evaluatedRepos.add(repoKey);
      }
    }
    for (const repoKey of evaluatedRepos) {
      const lifecycle = resolveRepoConflictLifecycle(tasks, repoKey, context);
      if (lifecycle.hasUnresolvedConflict) {
        conflictCount += 1;
      } else if (lifecycle.hasPendingContinue) {
        pendingContinueCount += 1;
      }
    }
  }

  return {
    runningCount,
    conflictCount,
    pendingContinueCount,
    failedCount,
    completedCount,
    cancelledCount,
    totalCount: tasks.length,
    activeTitle,
    hasRunning: runningCount > 0,
    hasConflict: conflictCount > 0,
    hasPendingContinue: pendingContinueCount > 0,
    hasFailure: failedCount > 0,
  };
}

/**
 * 判断结构化命令错误是否代表「本次操作进入可恢复冲突中间态」（应记为 conflict 而非 failed）：
 * - 明确保护性拒绝（脏工作区覆盖保护、ignored_protection_output_paths_unverifiable 等）恒返回 false；
 * - 统一解包 Rust 双重错误包装（details.primaryDetails），防止零冲突证据丢失（R3-P2-02）；
 * - 提供操作后权威快照时（R3-P2-04）：
 *   - 若快照无未解决冲突文件（例如合并提交被拒且 Merging 下冲突数为 0），恒返回 false；
 *   - 若快照明确证实存在未解决冲突文件，且本次错误既非保护性拒绝也无明确零冲突反证，则直接识别为可恢复冲突
 *     （覆盖 Continue/Skip 遇到短提交摘要或本地化 Git 诊断但 details 为 null 的场景）；
 * - 缺少有效快照时，则要求错误自身携带明确冲突结构或严格 Git 冲突诊断证据。
 */
export function isRecoverableConflictError(
  error: CommandError,
  postOperationSnapshot?: RepoSnapshot | null,
): boolean {
  if (error.code !== 'RepoConflict') {
    return false;
  }
  const conflictKind = classifyRepoConflictError(error, postOperationSnapshot);
  if (
    conflictKind === 'dirty_worktree_overwrite' ||
    conflictKind === 'protective_rejection'
  ) {
    return false;
  }
  const primaryDetails = extractPrimaryCommandErrorDetails(error);
  if (postOperationSnapshot !== undefined && postOperationSnapshot !== null) {
    if (!isSnapshotWithUnresolvedConflicts(postOperationSnapshot)) {
      return false;
    }
    if (primaryDetails.hasExplicitZeroConflictDetails) {
      return conflictKind === 'recoverable_conflict';
    }
    return true;
  }
  return conflictKind === 'recoverable_conflict';
}

/** 收集并规范排序快照中的全部冲突路径，用于对比操作前后冲突集合是否推进 */
function collectSortedConflictPathsForComparison(snapshot: RepoSnapshot): string[] {
  const unique = new Set<string>();
  for (const path of snapshot.conflictedPaths) {
    if (path.length > 0) {
      unique.add(path);
    }
  }
  for (const file of snapshot.files) {
    if (
      (file.isConflicted ||
        file.indexStatus === 'Conflicted' ||
        file.worktreeStatus === 'Conflicted') &&
      file.repoPath.length > 0
    ) {
      unique.add(file.repoPath);
    }
  }
  return [...unique].sort();
}

/**
 * 严格区分「Skip/Continue 推进到下一步并触发新冲突」与「Skip/Continue 自身执行失败未推进（原冲突仍存在）」（R4-P2-04）：
 * - 优先排除保护性拒绝、零冲突快照与明确的非冲突执行失败诊断（如 Permission denied / unable to unlink / Could not reset index file）；
 * - 操作前原本无冲突、操作后新出现未解决冲突时，按推进到下一步新冲突处理（兼容 R3-P2-04 的短提交摘要与本地化诊断）；
 * - 操作前已存在未解决冲突（如 Rebase 第 1/3 步冲突直接点击 Skip）时，结合前后步数、操作类型、HEAD、Index 版本与冲突路径集合核对是否实际推进：
 *   当无法证明已推进且缺少严格新冲突诊断时，按 Skip/Continue 执行失败处理，保留原冲突任务为 active_conflict 并暴露真实失败原因。
 */
export function didOperationExitAdvanceToNextConflict(params: {
  action: 'continue' | 'skip';
  beforeSnapshot: RepoSnapshot;
  afterSnapshot: RepoSnapshot | null;
  error: CommandError;
}): boolean {
  const { beforeSnapshot, afterSnapshot, error } = params;
  if (error.code !== 'RepoConflict') {
    return false;
  }

  const conflictKind = classifyRepoConflictError(error, afterSnapshot);
  if (
    conflictKind === 'dirty_worktree_overwrite' ||
    conflictKind === 'protective_rejection'
  ) {
    return false;
  }

  const primaryDetails = extractPrimaryCommandErrorDetails(error);
  const hasStrictConflictDiag = matchesStrictGitConflictDiagnosticText(
    primaryDetails.rawGitDiagnosticText,
  );
  const hasExplicitExecutionFailure = matchesExplicitExecutionFailureDiagnostic(
    primaryDetails.rawGitDiagnosticText,
  );

  if (afterSnapshot === null) {
    if (hasExplicitExecutionFailure && !hasStrictConflictDiag) {
      return false;
    }
    return isRecoverableConflictError(error, null);
  }

  if (!isSnapshotWithUnresolvedConflicts(afterSnapshot)) {
    return false;
  }
  if (
    primaryDetails.hasExplicitZeroConflictDetails &&
    conflictKind !== 'recoverable_conflict'
  ) {
    return false;
  }
  if (hasExplicitExecutionFailure && !hasStrictConflictDiag) {
    return false;
  }

  const beforeHadConflicts = isSnapshotWithUnresolvedConflicts(beforeSnapshot);
  if (!beforeHadConflicts) {
    return true;
  }

  const stepChanged =
    beforeSnapshot.operationStep !== afterSnapshot.operationStep ||
    beforeSnapshot.operationTotal !== afterSnapshot.operationTotal;
  const opKindChanged =
    beforeSnapshot.operationKind !== afterSnapshot.operationKind;
  const headChanged = beforeSnapshot.headOid !== afterSnapshot.headOid;
  const indexChanged =
    beforeSnapshot.indexVersion !== afterSnapshot.indexVersion;
  const beforePaths = collectSortedConflictPathsForComparison(beforeSnapshot);
  const afterPaths = collectSortedConflictPathsForComparison(afterSnapshot);
  const pathsChanged =
    beforeSnapshot.conflictCount !== afterSnapshot.conflictCount ||
    beforePaths.length !== afterPaths.length ||
    beforePaths.some((path, idx) => path !== afterPaths[idx]);

  if (
    stepChanged ||
    opKindChanged ||
    headChanged ||
    indexChanged ||
    pathsChanged
  ) {
    return true;
  }

  return hasStrictConflictDiag && !hasExplicitExecutionFailure;
}

/**
 * 冲突与失败路径共享的脱敏、去重错误诊断提取逻辑（R2-P2-03）：
 * - 已有 details.stderr 或 details.diagnostic 时沿用并去重；
 * - 当两者均缺失（如后端 Continue 再次冲突或命令失败直接把 Git 诊断写入 message 且 details 为 null）时，
 *   以已脱敏的 normalized.message 补充终端日志，避免面板出现「本次操作未产生终端输出」。
 */
export function resolveErrorLogOutputs(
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

  // 无独立 stderr/diagnostic 字段时回退写入已脱敏的 Git message，确保冲突与失败路径均保留完整诊断日志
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

/** 兼容既有冲突日志输出提取导出别名 */
export const resolveConflictLogOutputs = resolveErrorLogOutputs;

/** 从结构化错误 details（含双重包装 primaryDetails）中提取非空诊断输出文本（如合并/变基冲突时的 git 终端输出） */
export function extractDiagnosticFromError(error: CommandError): string | null {
  return extractPrimaryCommandErrorDetails(error).diagnostic;
}

/** 从结构化错误 details（含双重包装 primaryDetails）中提取有限数值退出码 */
export function extractExitCodeFromError(error: CommandError): number | null {
  return extractPrimaryCommandErrorDetails(error).exitCode;
}

/** 从结构化错误 details（含双重包装 primaryDetails）中提取非空 stderr 诊断文本 */
export function extractStderrFromError(error: CommandError): string | null {
  return extractPrimaryCommandErrorDetails(error).stderr;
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
    conflictOperationKind: null,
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
    conflictOperationKind: entry.conflictOperationKind,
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
