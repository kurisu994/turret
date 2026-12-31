// Git 提交执行事务：前置复核、实时 Hook 输出监听、在途切仓防护与失败保稿/快照刷新恢复

import {
  getIpcTransportAdapter,
  isTauriRuntime,
  listenIpcEvent,
  type CommitRequest,
  type HeadKind,
  type RepoOperationKind,
  type RepoSnapshot,
  type UnlistenFn,
} from '$lib/ipc';
import { normalizeAndSanitizeError, sanitizeAiErrorMessage } from './ai-redaction';
import { extractErrorStderr } from './commit-message';
import {
  mergeStderrIntoHookLogs,
  validateCommitPreconditions,
} from './commit-validation';
import { invokeRepoGetSnapshot } from './ipc-adapter';
import { isFiniteNumber, normalizeOid } from './primitives';
import {
  REPO_COMMIT_HOOK_OUTPUT_EVENT,
  type AmendBaselineState,
  type AppError,
  type CommitExecutor,
  type CommitHookOutputEvent,
  type DraftCommitOptions,
  type DraftCommitParams,
  type DraftCommitResult,
  type PendingLatestVersions,
  type SnapshotApplier,
  type SnapshotRefreshOutcome,
  type SnapshotRefresher,
} from './types';

/** 解析快照刷新器返回值（兼容裸 RepoSnapshot、null 与结构化 SnapshotRefreshOutcome，R5-P1-02） */
function unwrapCommitRefreshOutcome(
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

/** 提交执行事务所需的最小状态读写与外部协调端口 */
export interface CommitExecutionPort {
  readonly defaultRefreshSnapshot: SnapshotRefresher | null;
  readonly defaultOnSnapshotRefreshed: SnapshotApplier | null;
  readonly createCommitOperationId: (targetRepoId: string) => string;
  readonly getRepoId: () => string | null;
  readonly getRepoSwitchGeneration: () => number;
  readonly getDraftInput: () => {
    subject: string;
    body: string;
    amend: boolean;
    noVerify: boolean;
  };
  readonly getCommitState: () => {
    submitting: boolean;
    requiresRefreshReview: boolean;
    snapshotAppliedForReview: boolean;
    pendingLatestVersions: PendingLatestVersions | null;
    minRequiredStateVersion: number | null;
    minRequiredIndexVersion: number | null;
    hookLogs: readonly string[];
  };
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
  readonly setPreconditionError: (error: AppError, clearStderr: boolean) => void;
  readonly beginSubmitting: (operationId: string) => void;
  readonly applyCommitHookOutputEvent: (
    event: unknown,
    expectedRepoId: string,
    expectedOperationId: string,
    expectedGeneration: number,
  ) => boolean;
  readonly applyCommitSucceededState: (nextSnapshot: RepoSnapshot) => void;
  readonly setErrorAndHookLogs: (
    error: AppError,
    stderrText: string | null,
    nextLogs: string[],
  ) => void;
  readonly recordCommitFailureIndexVersions: (
    submittedIndexVersion: number,
    latestIndexVersion: number | null,
  ) => void;
  readonly bumpMinRequiredVersions: (
    stateVersion: number | null,
    indexVersion: number | null,
  ) => void;
  readonly setRefreshReviewState: (
    requiresReview: boolean,
    appliedForReview: boolean,
    pendingVersions: PendingLatestVersions | null,
  ) => void;
  readonly setRefreshedSnapshot: (snapshot: RepoSnapshot) => void;
  readonly setRefreshInFlight: (inFlight: boolean) => void;
  readonly finishSubmitting: () => void;
  readonly cleanupAfterFinally: (
    capturedRepoId: string,
    capturedGeneration: number,
  ) => void;
  readonly persistAllSlots: () => void;
  readonly syncRepoMetadata: (snapshot: RepoSnapshot) => void;
  readonly onHeadOidChanged: (nextHeadOid: string | null) => void;
  readonly onIndexVersionChanged: (nextIndexVersion: number) => void;
  readonly onCommitSucceeded: (nextSnapshot: RepoSnapshot) => void;
}

/**
 * 执行完整 Git 提交事务：
 * 1) 强校验仓库归属、刷新审阅与版本门槛及 Amend 基准就绪；
 * 2) 订阅实时脱敏 Hook 输出并调用 `executor`；
 * 3) 在途切仓或代际过期返回 `stale: true`；
 * 4) 失败与 Hook 拒绝 100% 保稿、记录 stderr 并按需刷新最新仓库快照。
 */
export async function executeCommitTransaction(
  port: CommitExecutionPort,
  params: DraftCommitParams,
  executor: CommitExecutor,
  options?: DraftCommitOptions,
): Promise<DraftCommitResult> {
  const currentRepoId = port.getRepoId();
  const draftInput = port.getDraftInput();
  const commitState = port.getCommitState();
  const versionsOutdated =
    (commitState.minRequiredStateVersion !== null &&
      params.stateVersion < commitState.minRequiredStateVersion) ||
    (commitState.minRequiredIndexVersion !== null &&
      params.indexVersion < commitState.minRequiredIndexVersion);

  // 仅在基础前置门控均通过且处于 Amend 模式时，先复核调用方传入的 expectedHeadOid 是否已漂移
  if (
    !commitState.submitting &&
    params.repoId.trim().length > 0 &&
    currentRepoId !== null &&
    params.repoId === currentRepoId &&
    !commitState.requiresRefreshReview &&
    !versionsOutdated &&
    draftInput.amend &&
    params.expectedHeadOid !== undefined
  ) {
    const normalizedExpectedHead = normalizeOid(params.expectedHeadOid);
    const amendBeforeCheck = port.getAmendCommitCheckContext();
    if (
      (amendBeforeCheck.hasKnownHeadOid &&
        normalizedExpectedHead !== amendBeforeCheck.knownHeadOid) ||
      (!amendBeforeCheck.hasKnownHeadOid &&
        amendBeforeCheck.amendBaseline !== null &&
        normalizedExpectedHead !== amendBeforeCheck.amendBaseline.headOid)
    ) {
      port.onHeadOidChanged(normalizedExpectedHead);
    }
  }

  const amendCheck = port.getAmendCommitCheckContext();
  const precondition = validateCommitPreconditions(params, {
    submitting: commitState.submitting,
    repoId: currentRepoId,
    subject: draftInput.subject,
    amend: draftInput.amend,
    requiresRefreshReview: commitState.requiresRefreshReview,
    snapshotAppliedForReview: commitState.snapshotAppliedForReview,
    pendingLatestVersions: commitState.pendingLatestVersions,
    minRequiredStateVersion: commitState.minRequiredStateVersion,
    minRequiredIndexVersion: commitState.minRequiredIndexVersion,
    hasKnownHeadOid: amendCheck.hasKnownHeadOid,
    knownHeadOid: amendCheck.knownHeadOid,
    knownHeadKind: amendCheck.knownHeadKind,
    knownOperationKind: amendCheck.knownOperationKind,
    knownConflictCount: amendCheck.knownConflictCount,
    amendBaseline: amendCheck.amendBaseline,
    amendBaselineLoading: amendCheck.amendBaselineLoading,
    amendTargetConfirmationRequired: amendCheck.amendTargetConfirmationRequired,
    amendDriftedFromHeadOid: amendCheck.amendDriftedFromHeadOid,
    amendReadiness: draftInput.amend
      ? amendCheck.evaluateReadiness()
      : { ready: true, reason: null },
  });

  if (!precondition.ok) {
    if (precondition.persistError) {
      port.setPreconditionError(precondition.error, precondition.clearStderr);
    }
    return {
      ok: false,
      stale: false,
      snapshot: null,
      error: precondition.error,
      request: null,
    };
  }

  const operationId =
    params.operationId && params.operationId.trim().length > 0
      ? params.operationId.trim()
      : port.createCommitOperationId(params.repoId);

  // 原文透传 subject / body，绝不按 50/72 截断
  const request: CommitRequest = {
    repoId: params.repoId,
    subject: draftInput.subject,
    body: draftInput.body,
    amend: draftInput.amend,
    noVerify: draftInput.noVerify,
    operationId,
    expectedStateVersion: params.stateVersion,
    expectedIndexVersion: params.indexVersion,
  };

  const capturedRepoId = currentRepoId as string;
  const capturedGeneration = port.getRepoSwitchGeneration();
  port.beginSubmitting(operationId);

  try {
    options?.onCommitStart?.({
      repoId: capturedRepoId,
      operationId,
      request,
    });
  } catch {
    // 隔离外部观测回调异常，避免阻断提交执行
  }

  // 订阅后端实时脱敏 Hook 输出事件（非阻塞启动，确保 executor 同步触发且 finally 必然释放监听）
  let unlistenHook: UnlistenFn | null = null;
  let hookSubscriptionDisposed = false;
  void listenIpcEvent<CommitHookOutputEvent>(
    REPO_COMMIT_HOOK_OUTPUT_EVENT,
    (envelope) => {
      if (hookSubscriptionDisposed) {
        return;
      }
      port.applyCommitHookOutputEvent(
        envelope.payload,
        capturedRepoId,
        operationId,
        capturedGeneration,
      );
    },
  )
    .then((unlisten) => {
      if (hookSubscriptionDisposed) {
        unlisten();
      } else {
        unlistenHook = unlisten;
      }
    })
    .catch(() => {
      // 降级环境无法订阅事件时不影响提交主流程
    });

  let settledResult: DraftCommitResult | null = null;

  try {
    const nextSnapshot = await executor(request);

    // P1-12：在途提交期间若发生切仓、重置或返回错仓快照，明确返回 stale=true 且绝不携带旧仓成功结果
    if (
      capturedGeneration !== port.getRepoSwitchGeneration() ||
      port.getRepoId() !== capturedRepoId ||
      nextSnapshot.repoId !== capturedRepoId
    ) {
      settledResult = {
        ok: false,
        stale: true,
        snapshot: null,
        error: null,
        request,
      };
      return settledResult;
    }

    port.applyCommitSucceededState(nextSnapshot);
    port.onCommitSucceeded(nextSnapshot);

    settledResult = {
      ok: true,
      stale: false,
      snapshot: nextSnapshot,
      error: null,
      request,
    };
    return settledResult;
  } catch (err) {
    const normalized = normalizeAndSanitizeError(err);

    // P1-12：在途失败若已切换仓库或代际变化，明确标记 stale=true，绝不污染当前激活仓库
    if (
      capturedGeneration !== port.getRepoSwitchGeneration() ||
      port.getRepoId() !== capturedRepoId
    ) {
      settledResult = {
        ok: false,
        stale: true,
        snapshot: null,
        error: null,
        request,
      };
      return settledResult;
    }

    const stderrRaw = extractErrorStderr(normalized);
    const stderrText = stderrRaw !== null ? sanitizeAiErrorMessage(stderrRaw) : null;
    const nextLogs = mergeStderrIntoHookLogs(port.getCommitState().hookLogs, stderrText);
    port.setErrorAndHookLogs(normalized, stderrText, nextLogs);

    const latestState = isFiniteNumber(normalized.latestStateVersion)
      ? normalized.latestStateVersion
      : null;
    const latestIndex = isFiniteNumber(normalized.latestIndexVersion)
      ? normalized.latestIndexVersion
      : null;

    port.recordCommitFailureIndexVersions(params.indexVersion, latestIndex);

    if (latestIndex !== null) {
      port.onIndexVersionChanged(latestIndex);
    }
    port.bumpMinRequiredVersions(latestState, latestIndex);

    const isStaleError = normalized.code === 'StaleState';
    const isHookError = normalized.code === 'HookFailed';
    const isCancelledError = normalized.code === 'Cancelled';
    const hasHigherErrorVersion =
      (latestState !== null && latestState > params.stateVersion) ||
      (latestIndex !== null && latestIndex > params.indexVersion);

    if (isStaleError || hasHigherErrorVersion) {
      port.setRefreshReviewState(true, false, {
        stateVersion: latestState,
        indexVersion: latestIndex,
      });
    }

    let refreshedSnap: RepoSnapshot | null = null;
    if (isStaleError || isHookError || isCancelledError) {
      const refresher =
        options?.refreshSnapshot ??
        port.defaultRefreshSnapshot ??
        (isTauriRuntime() || getIpcTransportAdapter() !== null
          ? invokeRepoGetSnapshot
          : null);

      if (refresher !== null) {
        port.setRefreshInFlight(true);
        try {
          const rawFetched = await refresher(capturedRepoId);
          if (
            capturedGeneration !== port.getRepoSwitchGeneration() ||
            port.getRepoId() !== capturedRepoId
          ) {
            settledResult = {
              ok: false,
              stale: true,
              snapshot: null,
              error: null,
              request,
              refreshedSnapshot: null,
            };
            return settledResult;
          }

          const unwrapped = unwrapCommitRefreshOutcome(rawFetched);
          const fetched = unwrapped.accepted ? unwrapped.snapshot : null;

          if (fetched !== null && fetched.repoId === capturedRepoId) {
            refreshedSnap = fetched;
            const snapAdvanced =
              fetched.stateVersion > params.stateVersion ||
              fetched.indexVersion > params.indexVersion;

            const observedIndex =
              latestIndex !== null
                ? Math.max(fetched.indexVersion, latestIndex)
                : fetched.indexVersion;
            port.recordCommitFailureIndexVersions(params.indexVersion, observedIndex);

            port.bumpMinRequiredVersions(fetched.stateVersion, fetched.indexVersion);
            port.syncRepoMetadata(fetched);
            port.onHeadOidChanged(fetched.headOid);
            port.onIndexVersionChanged(fetched.indexVersion);
            port.setRefreshedSnapshot(fetched);

            if (isStaleError || hasHigherErrorVersion || snapAdvanced) {
              const resolvedState =
                latestState !== null
                  ? Math.max(fetched.stateVersion, latestState)
                  : fetched.stateVersion;
              const resolvedIndex =
                latestIndex !== null
                  ? Math.max(fetched.indexVersion, latestIndex)
                  : fetched.indexVersion;
              port.setRefreshReviewState(
                true,
                fetched.stateVersion >= resolvedState &&
                  fetched.indexVersion >= resolvedIndex,
                {
                  stateVersion: resolvedState,
                  indexVersion: resolvedIndex,
                },
              );
            }

            // R5-P1-02：已由主壳重扫控制器直接裁决并应用的快照不再重复触发 onSnapshotRefreshed
            if (!unwrapped.alreadyHandledByController) {
              const applier =
                options?.onSnapshotRefreshed ?? port.defaultOnSnapshotRefreshed;
              applier?.(fetched);
            }
          }
        } catch {
          if (
            capturedGeneration !== port.getRepoSwitchGeneration() ||
            port.getRepoId() !== capturedRepoId
          ) {
            settledResult = {
              ok: false,
              stale: true,
              snapshot: null,
              error: null,
              request,
              refreshedSnapshot: null,
            };
            return settledResult;
          }
          if (isStaleError || hasHigherErrorVersion) {
            port.setRefreshReviewState(
              true,
              false,
              port.getCommitState().pendingLatestVersions,
            );
          }
        } finally {
          if (
            capturedGeneration === port.getRepoSwitchGeneration() &&
            port.getRepoId() === capturedRepoId
          ) {
            port.setRefreshInFlight(false);
          }
        }
      }
    }

    port.finishSubmitting();
    port.persistAllSlots();

    // 失败与 Hook 拒绝时绝不清空 subject / body，供用户确认最新暂存内容与修复后重试
    settledResult = {
      ok: false,
      stale: false,
      snapshot: null,
      error: normalized,
      request,
      refreshedSnapshot: refreshedSnap,
    };
    return settledResult;
  } finally {
    hookSubscriptionDisposed = true;
    const hookUnlistenRef: { current: UnlistenFn | null } = { current: unlistenHook };
    if (hookUnlistenRef.current !== null) {
      hookUnlistenRef.current();
      unlistenHook = null;
    }
    port.cleanupAfterFinally(capturedRepoId, capturedGeneration);
    if (settledResult !== null) {
      try {
        options?.onCommitSettled?.({
          repoId: capturedRepoId,
          operationId,
          result: settledResult,
        });
      } catch {
        // 隔离外部观测回调异常
      }
    }
  }
}
