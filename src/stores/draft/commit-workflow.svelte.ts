// 每仓提交诊断状态、Hook 日志槽位、快照刷新审阅与取消提交控制器

import {
  getIpcTransportAdapter,
  isTauriRuntime,
  type HeadKind,
  type RepoOperationKind,
  type RepoSnapshot,
} from '$lib/ipc';
import { sanitizeAiErrorMessage } from './ai-redaction';
import {
  executeCommitTransaction,
  type CommitExecutionPort,
} from './commit-executor';
import {
  invokeCancelOperation,
  invokeRepoCommit,
  invokeRepoGetSnapshot,
  isCommitHookOutputEvent,
} from './ipc-adapter';
import { allocateCommitOpSeq, generateUniqueEntropy } from './primitives';
import type {
  AmendBaselineState,
  AppError,
  CommitExecutor,
  CommitOperationCanceller,
  DraftCommitOptions,
  DraftCommitParams,
  DraftCommitResult,
  PendingLatestVersions,
  SnapshotApplier,
  SnapshotRefreshOutcome,
  SnapshotRefresher,
} from './types';

/** 解析快照刷新器返回值（兼容裸 RepoSnapshot、null 与结构化 SnapshotRefreshOutcome，R5-P1-02） */
function unwrapSnapshotRefreshOutcome(
  raw: RepoSnapshot | SnapshotRefreshOutcome | null | undefined,
): {
  readonly accepted: boolean;
  readonly snapshot: RepoSnapshot | null;
  readonly alreadyHandledByController: boolean;
} {
  if (raw === null || raw === undefined) {
    return {
      accepted: false,
      snapshot: null,
      alreadyHandledByController: false,
    };
  }
  if ('snapshot' in raw && 'applied' in raw) {
    if (raw.staleSession === true || raw.applied !== true) {
      return {
        accepted: false,
        snapshot: null,
        alreadyHandledByController: true,
      };
    }
    return {
      accepted: true,
      snapshot: raw.snapshot,
      alreadyHandledByController: raw.alreadyHandledByController === true,
    };
  }
  return {
    accepted: true,
    snapshot: raw,
    alreadyHandledByController: false,
  };
}

/** 单个仓库在提交流程层维护的隔离诊断与刷新审阅槽 */
interface CommitRepoSlot {
  hookLogs: string[];
  lastError: AppError | null;
  lastErrorStderr: string | null;
  /** 最近一次失败提交发起时的 expectedIndexVersion 基准 */
  lastFailedSubmittedIndexVersion: number | null;
  /** 最近一次失败提交经错误载荷或写后重扫快照观测到的最新 indexVersion */
  lastFailedLatestIndexVersion: number | null;
  requiresRefreshReview: boolean;
  pendingLatestVersions: PendingLatestVersions | null;
  refreshedSnapshot: RepoSnapshot | null;
  snapshotAppliedForReview: boolean;
  minRequiredStateVersion: number | null;
  minRequiredIndexVersion: number | null;
}

function createEmptyCommitRepoSlot(): CommitRepoSlot {
  return {
    hookLogs: [],
    lastError: null,
    lastErrorStderr: null,
    lastFailedSubmittedIndexVersion: null,
    lastFailedLatestIndexVersion: null,
    requiresRefreshReview: false,
    pendingLatestVersions: null,
    refreshedSnapshot: null,
    snapshotAppliedForReview: false,
    minRequiredStateVersion: null,
    minRequiredIndexVersion: null,
  };
}

/** 提交流程控制器所需的最小只读状态与命令回调接口 */
export interface CommitWorkflowHostPort {
  readonly storeInstanceId: string;
  readonly defaultRefreshSnapshot: SnapshotRefresher | null;
  readonly defaultOnSnapshotRefreshed: SnapshotApplier | null;
  readonly getRepoId: () => string | null;
  readonly getRepoSwitchGeneration: () => number;
  readonly getDraftInput: () => {
    subject: string;
    body: string;
    amend: boolean;
    noVerify: boolean;
  };
  readonly getKnownIndexVersion: () => number | null;
  readonly getAmendCommitCheckContext: () => {
    hasKnownHeadOid: boolean;
    knownHeadOid: string | null;
    knownHeadKind: HeadKind | null;
    knownOperationKind: RepoOperationKind;
    knownConflictCount: number;
    amendBaseline: AmendBaselineState | null;
    amendBaselineLoading: boolean;
    amendTargetConfirmationRequired: boolean;
    amendDriftedFromHeadOid: string | null;
    evaluateReadiness: () => { ready: boolean; reason: string | null };
  };
  readonly persistAllSlots: () => void;
  readonly syncRepoMetadata: (snapshot: RepoSnapshot) => void;
  readonly onHeadOidChanged: (nextHeadOid: string | null) => void;
  readonly onIndexVersionChanged: (nextIndexVersion: number) => void;
  readonly onCommitSucceeded: (nextSnapshot: RepoSnapshot) => void;
}

/**
 * 创建每仓隔离的 Git 提交诊断槽位、Hooks 日志管理、快照刷新审阅与取消控制器。
 * 提交事务核心编排委托给 `commit-executor.ts`，确保状态封装与事务执行职责分离。
 */
export function createCommitWorkflow(host: CommitWorkflowHostPort) {
  const commitSlots = new Map<string, CommitRepoSlot>();

  let submitting = $state<boolean>(false);
  let refreshInFlight = $state<boolean>(false);
  let activeCommitOperationId = $state<string | null>(null);
  let hookLogs = $state<string[]>([]);
  let lastError = $state<AppError | null>(null);
  let lastErrorStderr = $state<string | null>(null);
  let lastFailedSubmittedIndexVersion = $state<number | null>(null);
  let lastFailedLatestIndexVersion = $state<number | null>(null);
  let requiresRefreshReview = $state<boolean>(false);
  let pendingLatestVersions = $state<PendingLatestVersions | null>(null);
  let refreshedSnapshot = $state<RepoSnapshot | null>(null);
  let snapshotAppliedForReview = $state<boolean>(false);
  let minRequiredStateVersion = $state<number | null>(null);
  let minRequiredIndexVersion = $state<number | null>(null);
  let lastHookEventSeq = 0;

  function createCommitOperationId(targetRepoId: string): string {
    const commitOpSeq = allocateCommitOpSeq();
    const entropy = generateUniqueEntropy().slice(0, 8);
    return `op-commit-${targetRepoId}-${host.storeInstanceId}-${host.getRepoSwitchGeneration()}-${commitOpSeq}-${entropy}`;
  }

  /** 将当前仓库的提交诊断与刷新审阅状态写回对应隔离槽位 */
  function persistCurrentSlot(targetRepoId: string | null = host.getRepoId()): void {
    if (targetRepoId === null) {
      return;
    }
    commitSlots.set(targetRepoId, {
      hookLogs: [...hookLogs],
      lastError,
      lastErrorStderr,
      lastFailedSubmittedIndexVersion,
      lastFailedLatestIndexVersion,
      requiresRefreshReview,
      pendingLatestVersions:
        pendingLatestVersions === null ? null : { ...pendingLatestVersions },
      refreshedSnapshot,
      snapshotAppliedForReview,
      minRequiredStateVersion,
      minRequiredIndexVersion,
    });
  }

  /** 从指定仓库槽加载提交诊断与刷新审阅状态 */
  function loadSlot(targetRepoId: string | null): void {
    const slot =
      targetRepoId === null
        ? createEmptyCommitRepoSlot()
        : (commitSlots.get(targetRepoId) ?? createEmptyCommitRepoSlot());
    hookLogs = [...slot.hookLogs];
    lastError = slot.lastError;
    lastErrorStderr = slot.lastErrorStderr;
    lastFailedSubmittedIndexVersion = slot.lastFailedSubmittedIndexVersion;
    lastFailedLatestIndexVersion = slot.lastFailedLatestIndexVersion;
    requiresRefreshReview = slot.requiresRefreshReview;
    pendingLatestVersions =
      slot.pendingLatestVersions === null ? null : { ...slot.pendingLatestVersions };
    refreshedSnapshot = slot.refreshedSnapshot;
    snapshotAppliedForReview = slot.snapshotAppliedForReview;
    minRequiredStateVersion = slot.minRequiredStateVersion;
    minRequiredIndexVersion = slot.minRequiredIndexVersion;
  }

  /** 切仓时清理当前视图的在途提交与刷新运行标志 */
  function clearInFlightForRepoSwitch(): void {
    submitting = false;
    refreshInFlight = false;
    activeCommitOperationId = null;
    lastHookEventSeq = 0;
  }

  /** 单调推进已知最低要求的 stateVersion 与 indexVersion */
  function bumpMinRequiredVersions(
    stateVersion: number | null,
    indexVersion: number | null,
  ): void {
    if (
      stateVersion !== null &&
      (minRequiredStateVersion === null || stateVersion > minRequiredStateVersion)
    ) {
      minRequiredStateVersion = stateVersion;
    }
    if (
      indexVersion !== null &&
      (minRequiredIndexVersion === null || indexVersion > minRequiredIndexVersion)
    ) {
      minRequiredIndexVersion = indexVersion;
    }
  }

  /** 处理来自后端 `repo_commit` 事件通道的实时脱敏 Hook 输出行 */
  function applyCommitHookOutputEvent(
    event: unknown,
    expectedRepoId: string,
    expectedOperationId: string,
    expectedGeneration: number,
  ): boolean {
    if (!isCommitHookOutputEvent(event)) {
      return false;
    }
    if (
      expectedGeneration !== host.getRepoSwitchGeneration() ||
      host.getRepoId() !== expectedRepoId ||
      activeCommitOperationId !== expectedOperationId ||
      event.repoId !== expectedRepoId ||
      event.operationId !== expectedOperationId
    ) {
      return false;
    }
    if (event.seq <= lastHookEventSeq) {
      return false;
    }
    lastHookEventSeq = event.seq;
    hookLogs = [...hookLogs, sanitizeAiErrorMessage(event.line)];
    host.persistAllSlots();
    return true;
  }

  /** 向当前仓库槽的 Hook 活动日志追加实时脱敏输出行 */
  function appendHookLog(line: string): void {
    hookLogs = [...hookLogs, sanitizeAiErrorMessage(line)];
    host.persistAllSlots();
  }

  /** 清空当前仓库槽的 Hook 输出日志 */
  function clearHookLogs(): void {
    hookLogs = [];
    host.persistAllSlots();
  }

  /** 清除最近一次提交错误与 stderr 面板 */
  function clearError(): void {
    lastError = null;
    lastErrorStderr = null;
    lastFailedSubmittedIndexVersion = null;
    lastFailedLatestIndexVersion = null;
    host.persistAllSlots();
  }

  /** 将已拉取的最新快照同步应用到当前仓库槽，并判定是否满足待确认版本门槛 */
  function applyRefreshedSnapshot(nextSnapshot: RepoSnapshot): boolean {
    const currentRepoId = host.getRepoId();
    if (currentRepoId === null || nextSnapshot.repoId !== currentRepoId) {
      return false;
    }

    // 仅在失败后首次待复核快照尚未应用前补齐观测到的最新 indexVersion，避免后续用户手工暂存反写旧错误语义
    if (
      lastError !== null &&
      lastFailedSubmittedIndexVersion !== null &&
      requiresRefreshReview &&
      !snapshotAppliedForReview
    ) {
      lastFailedLatestIndexVersion =
        lastFailedLatestIndexVersion !== null
          ? Math.max(lastFailedLatestIndexVersion, nextSnapshot.indexVersion)
          : nextSnapshot.indexVersion;
    }

    refreshedSnapshot = nextSnapshot;
    bumpMinRequiredVersions(nextSnapshot.stateVersion, nextSnapshot.indexVersion);

    if (host.getKnownIndexVersion() !== nextSnapshot.indexVersion) {
      host.onIndexVersionChanged(nextSnapshot.indexVersion);
    }
    host.syncRepoMetadata(nextSnapshot);
    host.onHeadOidChanged(nextSnapshot.headOid);

    if (requiresRefreshReview) {
      const targetState = pendingLatestVersions?.stateVersion ?? null;
      const targetIndex = pendingLatestVersions?.indexVersion ?? null;
      const meetsState =
        targetState === null || nextSnapshot.stateVersion >= targetState;
      const meetsIndex =
        targetIndex === null || nextSnapshot.indexVersion >= targetIndex;
      if (meetsState && meetsIndex) {
        snapshotAppliedForReview = true;
        pendingLatestVersions = {
          stateVersion: nextSnapshot.stateVersion,
          indexVersion: nextSnapshot.indexVersion,
        };
      }
    }

    host.persistAllSlots();
    return true;
  }

  /** 用户已审阅最新刷新后的仓库/暂存快照，允许使用最新版本重试提交 */
  function acknowledgeSnapshotRefresh(): boolean {
    if (!requiresRefreshReview) {
      return true;
    }
    if (!snapshotAppliedForReview) {
      return false;
    }
    requiresRefreshReview = false;
    pendingLatestVersions = null;
    snapshotAppliedForReview = false;
    host.persistAllSlots();
    return true;
  }

  /** 主动拉取并应用当前仓库的最新快照（用于 Hook 拒绝或 StaleState 后的用户手动重试刷新） */
  async function refreshLatestSnapshot(
    refresher?: SnapshotRefresher,
    onApplied?: SnapshotApplier,
  ): Promise<RepoSnapshot | null> {
    const capturedRepoId = host.getRepoId();
    if (capturedRepoId === null) {
      return null;
    }
    const effectiveRefresher =
      refresher ??
      host.defaultRefreshSnapshot ??
      (isTauriRuntime() || getIpcTransportAdapter() !== null
        ? invokeRepoGetSnapshot
        : null);
    if (effectiveRefresher === null) {
      return null;
    }

    const capturedGeneration = host.getRepoSwitchGeneration();
    refreshInFlight = true;
    try {
      const rawResult = await effectiveRefresher(capturedRepoId);
      const unwrapped = unwrapSnapshotRefreshOutcome(rawResult);
      if (
        !unwrapped.accepted ||
        unwrapped.snapshot === null ||
        capturedGeneration !== host.getRepoSwitchGeneration() ||
        host.getRepoId() !== capturedRepoId ||
        unwrapped.snapshot.repoId !== capturedRepoId
      ) {
        return null;
      }
      const latestSnap = unwrapped.snapshot;
      applyRefreshedSnapshot(latestSnap);
      // R5-P1-02：已由主壳重扫控制器完成裁决与应用的快照绝不重复交给上层 onSnapshotRefreshed 二次应用
      if (!unwrapped.alreadyHandledByController) {
        const applier = onApplied ?? host.defaultOnSnapshotRefreshed;
        applier?.(latestSnap);
      }
      return latestSnap;
    } catch {
      return null;
    } finally {
      if (
        capturedGeneration === host.getRepoSwitchGeneration() &&
        host.getRepoId() === capturedRepoId
      ) {
        refreshInFlight = false;
      }
    }
  }

  const executionPort: CommitExecutionPort = {
    defaultRefreshSnapshot: host.defaultRefreshSnapshot,
    defaultOnSnapshotRefreshed: host.defaultOnSnapshotRefreshed,
    createCommitOperationId,
    getRepoId: host.getRepoId,
    getRepoSwitchGeneration: host.getRepoSwitchGeneration,
    getDraftInput: host.getDraftInput,
    getCommitState: () => ({
      submitting,
      requiresRefreshReview,
      snapshotAppliedForReview,
      pendingLatestVersions,
      minRequiredStateVersion,
      minRequiredIndexVersion,
      hookLogs,
    }),
    getAmendCommitCheckContext: host.getAmendCommitCheckContext,
    setPreconditionError: (error, clearStderr) => {
      lastError = error;
      if (clearStderr) {
        lastErrorStderr = null;
      }
      lastFailedSubmittedIndexVersion = null;
      lastFailedLatestIndexVersion = null;
      host.persistAllSlots();
    },
    beginSubmitting: (operationId) => {
      submitting = true;
      lastError = null;
      lastErrorStderr = null;
      lastFailedSubmittedIndexVersion = null;
      lastFailedLatestIndexVersion = null;
      hookLogs = [];
      activeCommitOperationId = operationId;
      lastHookEventSeq = 0;
      host.persistAllSlots();
    },
    applyCommitHookOutputEvent,
    applyCommitSucceededState: (nextSnapshot) => {
      submitting = false;
      lastError = null;
      lastErrorStderr = null;
      lastFailedSubmittedIndexVersion = null;
      lastFailedLatestIndexVersion = null;
      requiresRefreshReview = false;
      pendingLatestVersions = null;
      snapshotAppliedForReview = false;
      refreshedSnapshot = nextSnapshot;
      bumpMinRequiredVersions(nextSnapshot.stateVersion, nextSnapshot.indexVersion);
    },
    setErrorAndHookLogs: (error, stderrText, nextLogs) => {
      lastError = error;
      lastErrorStderr = stderrText;
      hookLogs = nextLogs;
    },
    recordCommitFailureIndexVersions: (submittedIndexVersion, latestIndexVersion) => {
      lastFailedSubmittedIndexVersion = submittedIndexVersion;
      if (latestIndexVersion !== null) {
        lastFailedLatestIndexVersion =
          lastFailedLatestIndexVersion !== null
            ? Math.max(lastFailedLatestIndexVersion, latestIndexVersion)
            : latestIndexVersion;
      }
    },
    bumpMinRequiredVersions,
    setRefreshReviewState: (requiresReview, appliedForReview, pendingVersions) => {
      requiresRefreshReview = requiresReview;
      snapshotAppliedForReview = appliedForReview;
      pendingLatestVersions = pendingVersions;
    },
    setRefreshedSnapshot: (snapshot) => {
      refreshedSnapshot = snapshot;
    },
    setRefreshInFlight: (inFlight) => {
      refreshInFlight = inFlight;
    },
    finishSubmitting: () => {
      submitting = false;
    },
    cleanupAfterFinally: (capturedRepoId, capturedGeneration) => {
      if (
        capturedGeneration === host.getRepoSwitchGeneration() &&
        host.getRepoId() === capturedRepoId
      ) {
        activeCommitOperationId = null;
        submitting = false;
        refreshInFlight = false;
      }
    },
    persistAllSlots: host.persistAllSlots,
    syncRepoMetadata: host.syncRepoMetadata,
    onHeadOidChanged: host.onHeadOidChanged,
    onIndexVersionChanged: host.onIndexVersionChanged,
    onCommitSucceeded: host.onCommitSucceeded,
  };

  /** 执行 Git 提交 */
  function commit(
    params: DraftCommitParams,
    executor: CommitExecutor = invokeRepoCommit,
    options?: DraftCommitOptions,
  ): Promise<DraftCommitResult> {
    return executeCommitTransaction(executionPort, params, executor, options);
  }

  /** 请求取消当前在途 Git 提交（P0-06：走真实后端取消令牌链路，绝不本地伪造已取消） */
  async function cancelActiveCommit(
    canceller: CommitOperationCanceller = invokeCancelOperation,
  ): Promise<boolean> {
    const currentRepoId = host.getRepoId();
    if (!submitting || activeCommitOperationId === null || currentRepoId === null) {
      return false;
    }
    const targetOpId = activeCommitOperationId;
    await canceller(targetOpId, currentRepoId);
    return true;
  }

  /** 完整清空全部提交槽位与瞬时运行态 */
  function resetAll(): void {
    commitSlots.clear();
    clearInFlightForRepoSwitch();
    loadSlot(null);
  }

  return {
    get submitting() {
      return submitting;
    },
    get activeCommitOperationId() {
      return activeCommitOperationId;
    },
    get refreshInFlight() {
      return refreshInFlight;
    },
    get hookLogs(): readonly string[] {
      return hookLogs;
    },
    get lastError() {
      return lastError;
    },
    get lastErrorStderr() {
      return lastErrorStderr;
    },
    get lastFailedSubmittedIndexVersion() {
      return lastFailedSubmittedIndexVersion;
    },
    get lastFailedLatestIndexVersion() {
      return lastFailedLatestIndexVersion;
    },
    get requiresRefreshReview() {
      return requiresRefreshReview;
    },
    get pendingLatestVersions() {
      return pendingLatestVersions;
    },
    get refreshedSnapshot() {
      return refreshedSnapshot;
    },
    get snapshotAppliedForReview() {
      return snapshotAppliedForReview;
    },
    get minRequiredStateVersion() {
      return minRequiredStateVersion;
    },
    get minRequiredIndexVersion() {
      return minRequiredIndexVersion;
    },
    persistCurrentSlot,
    loadSlot,
    clearInFlightForRepoSwitch,
    appendHookLog,
    clearHookLogs,
    clearError,
    applyRefreshedSnapshot,
    acknowledgeSnapshotRefresh,
    refreshLatestSnapshot,
    commit,
    cancelActiveCommit,
    resetAll,
  };
}

export type CommitWorkflow = ReturnType<typeof createCommitWorkflow>;
