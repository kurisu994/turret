// 提交前置门控校验与 Hook stderr 日志去重合并（纯函数）

import type { HeadKind, RepoOperationKind } from '$lib/ipc';
import { extractHookLogLines } from './commit-message';
import type {
  AmendBaselineState,
  AppError,
  DraftCommitParams,
  PendingLatestVersions,
} from './types';

/** 提交前置校验所需的最小只读状态 */
export interface CommitPreconditionInput {
  submitting: boolean;
  repoId: string | null;
  subject: string;
  amend: boolean;
  requiresRefreshReview: boolean;
  snapshotAppliedForReview: boolean;
  pendingLatestVersions: PendingLatestVersions | null;
  minRequiredStateVersion: number | null;
  minRequiredIndexVersion: number | null;
  hasKnownHeadOid: boolean;
  knownHeadOid: string | null;
  knownHeadKind: HeadKind | null;
  knownOperationKind: RepoOperationKind;
  knownConflictCount: number;
  amendBaseline: AmendBaselineState | null;
  amendBaselineLoading: boolean;
  amendTargetConfirmationRequired: boolean;
  amendDriftedFromHeadOid: string | null;
  amendReadiness: { ready: boolean; reason: string | null };
}

/** 提交前置校验结果 */
export type CommitPreconditionResult =
  | { ok: true }
  | {
      ok: false;
      error: AppError;
      /** 是否需要把错误写入当前仓 lastError 并落槽（重入或跨仓错配绝不污染当前仓） */
      persistError: boolean;
      clearStderr: boolean;
    };

/**
 * 校验发起 Git 提交前的全部业务前置条件（重入、仓归属、刷新审阅门槛、最低版本门槛、Amend 基准就绪与非空标题）。
 */
export function validateCommitPreconditions(
  params: DraftCommitParams,
  state: CommitPreconditionInput,
): CommitPreconditionResult {
  if (state.submitting) {
    return {
      ok: false,
      persistError: false,
      clearStderr: false,
      error: {
        code: 'InvalidInput',
        message: '提交操作正在进行中，请稍候完成。',
        retryable: false,
        details: null,
      },
    };
  }

  if (params.repoId.trim().length === 0) {
    return {
      ok: false,
      persistError: true,
      clearStderr: true,
      error: {
        code: 'InvalidInput',
        message: '未选择有效仓库，无法执行提交。',
        retryable: false,
        details: null,
      },
    };
  }

  // P1-11：强制校验目标仓库与当前激活草稿槽完全一致，杜绝跨仓借稿或串仓提交
  if (state.repoId === null || params.repoId !== state.repoId) {
    return {
      ok: false,
      persistError: false,
      clearStderr: false,
      error: {
        code: 'InvalidInput',
        message: `提交目标仓库 (${params.repoId}) 与当前草稿绑定仓库 (${state.repoId ?? '未绑定'}) 不一致，已拒绝提交以防止跨仓误提交。`,
        retryable: false,
        details: {
          requestedRepoId: params.repoId,
          activeRepoId: state.repoId,
        },
      },
    };
  }

  // P1-14：Hook 拒绝或 StaleState 变更后，未应用并确认最新快照前禁止盲目重试
  if (state.requiresRefreshReview) {
    return {
      ok: false,
      persistError: true,
      clearStderr: false,
      error: {
        code: 'StaleState',
        message: state.snapshotAppliedForReview
          ? '最新仓库快照已刷新，请先确认暂存变更后再重试提交。'
          : '仓库或暂存区已在外部或 Hook 执行中变化，请先刷新并确认最新快照后再重试提交。',
        retryable: true,
        details: {
          requiresRefreshReview: true,
          snapshotAppliedForReview: state.snapshotAppliedForReview,
          pendingLatestVersions: state.pendingLatestVersions,
        },
        latestStateVersion: state.pendingLatestVersions?.stateVersion ?? undefined,
        latestIndexVersion: state.pendingLatestVersions?.indexVersion ?? undefined,
      },
    };
  }

  // 即使确认后，也绝不允许继续使用落后于已知最新版本的旧版本盲目提交
  if (
    (state.minRequiredStateVersion !== null &&
      params.stateVersion < state.minRequiredStateVersion) ||
    (state.minRequiredIndexVersion !== null &&
      params.indexVersion < state.minRequiredIndexVersion)
  ) {
    return {
      ok: false,
      persistError: true,
      clearStderr: false,
      error: {
        code: 'StaleState',
        message: '提交使用的仓库快照版本已落后于最新已知版本，请使用最新快照重试提交。',
        retryable: true,
        details: {
          requestedStateVersion: params.stateVersion,
          requestedIndexVersion: params.indexVersion,
          minRequiredStateVersion: state.minRequiredStateVersion,
          minRequiredIndexVersion: state.minRequiredIndexVersion,
        },
        latestStateVersion: state.minRequiredStateVersion ?? undefined,
        latestIndexVersion: state.minRequiredIndexVersion ?? undefined,
      },
    };
  }

  if (state.amend && !state.amendReadiness.ready) {
    const isDriftOrMismatch =
      state.amendTargetConfirmationRequired ||
      (state.amendBaseline !== null &&
        (state.amendBaseline.repoId !== state.repoId ||
          (state.hasKnownHeadOid &&
            (state.knownHeadOid === null ||
              state.amendBaseline.headOid !== state.knownHeadOid))));
    return {
      ok: false,
      persistError: true,
      clearStderr: true,
      error: {
        code: isDriftOrMismatch
          ? 'StaleState'
          : state.knownConflictCount > 0
            ? 'RepoConflict'
            : 'InvalidInput',
        message:
          state.amendReadiness.reason ??
          'Amend 基准尚未就绪或 HEAD 已发生变化，请先重新加载并确认 Amend 目标后再提交。',
        retryable: state.amendBaselineLoading || isDriftOrMismatch,
        details: {
          reason: state.amendBaselineLoading
            ? 'amend_baseline_loading'
            : state.amendTargetConfirmationRequired
              ? 'amend_target_confirmation_required'
              : state.amendBaseline === null
                ? 'amend_baseline_missing'
                : 'amend_not_allowed',
          headKind: state.knownHeadKind,
          operationKind: state.knownOperationKind,
          conflictCount: state.knownConflictCount,
          driftedFromHeadOid: state.amendDriftedFromHeadOid,
          knownHeadOid: state.knownHeadOid,
          baselineHeadOid: state.amendBaseline?.headOid ?? null,
        },
      },
    };
  }

  if (state.subject.trim().length === 0) {
    return {
      ok: false,
      persistError: true,
      clearStderr: true,
      error: {
        code: 'InvalidInput',
        message: '提交标题（Subject）不能为空。',
        retryable: false,
        details: null,
      },
    };
  }

  return { ok: true };
}

/** 将脱敏后的 stderr 拆行并去重追加到当前 Hook 输出日志列表 */
export function mergeStderrIntoHookLogs(
  currentLogs: readonly string[],
  stderrText: string | null,
): string[] {
  const stderrLines = extractHookLogLines(stderrText);
  if (stderrLines.length === 0) {
    return [...currentLogs];
  }
  if (currentLogs.length === 0) {
    return stderrLines;
  }
  const existing = new Set(currentLogs);
  const extra = stderrLines.filter((line) => !existing.has(line));
  return extra.length > 0 ? [...currentLogs, ...extra] : [...currentLogs];
}
