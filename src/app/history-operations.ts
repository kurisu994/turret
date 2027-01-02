// 主壳 Wave 3B History 写操作编排控制器（12C.2）：
// - 严格覆盖 Revert（发起 / Continue / Abort）与 Reset（Soft / Mixed / Hard，Hard 强制 confirmHardReset）；
// - 严禁任何 Cherry-pick 发起方法、类型或命令调用（推迟至 M2 20B.1）；
// - 严格接入 Wave 2B 恢复锁原子配对、会话代次防串仓与并发在途防重入。
import {
  normalizeCommandError,
  repoResetCommit,
  repoRevertAbort,
  repoRevertCommit,
  repoRevertContinue,
  type CommandError,
  type HeadKind,
  type RepoSnapshot,
  type ResetCommitResponse,
  type ResetMode,
  type RevertCommitResponse,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import { redactCommandError } from '../components/toolbar/Activity.redact';
import type { ActivityController } from './activity-types';
import type { ShellNoticeInput } from './branch-operation-feedback';
import {
  createBusyOrModalBlockedError,
  createRecoveryBlockedError,
  inspectWave3ErrorRecovery,
} from './m12-wave3-recovery';
import { generateUniqueOperationId } from './operation-id';
import type { RepoOperationState } from './repo-operation-state.svelte';

/** 发起 Revert 写操作入参 */
export interface RevertCommitInput {
  readonly repoId?: string;
  readonly targetCommitOid: string;
  readonly parentCount?: number;
  readonly mainline?: number | null;
  readonly noCommit?: boolean;
}

/** 中止进行中 Revert 的前端高危确认冻结基线（严禁透传进后端 RevertAbortRequest 白名单，W3B-R2-P1-03） */
export interface RevertAbortConfirmationBaseline {
  readonly repoId: string;
  readonly selectionGeneration: number;
  readonly operationKind: 'Reverting';
  readonly headKind: HeadKind;
  readonly headBranch: string | null;
  readonly headOid: string | null;
  readonly stateVersion: number;
  readonly indexVersion: number;
  readonly operationStep: number | null;
  readonly operationTotal: number | null;
  readonly conflictCount: number;
  readonly conflictedPaths: readonly string[];
  readonly stagedPaths: readonly string[];
}

/** 捕获当前正在进行的 Revert 流程冻结基线（不在 Reverting 状态时返回 null，W3B-R2-P1-03） */
export function captureRevertAbortBaseline(
  snapshot: RepoSnapshot | null,
  selectionGeneration: number,
): RevertAbortConfirmationBaseline | null {
  if (snapshot === null || snapshot.operationKind !== 'Reverting') {
    return null;
  }
  const stagedPaths = snapshot.files
    .filter(
      (file) =>
        !file.isConflicted &&
        file.indexStatus !== 'Unmodified' &&
        file.indexStatus !== 'Untracked',
    )
    .map((file) => file.repoPath)
    .sort();
  const conflictedPaths = [...snapshot.conflictedPaths].sort();
  return Object.freeze({
    repoId: snapshot.repoId,
    selectionGeneration,
    operationKind: 'Reverting',
    headKind: snapshot.headKind,
    headBranch: snapshot.headBranch,
    headOid: snapshot.headOid,
    stateVersion: snapshot.stateVersion,
    indexVersion: snapshot.indexVersion,
    operationStep: snapshot.operationStep,
    operationTotal: snapshot.operationTotal,
    conflictCount: snapshot.conflictCount,
    conflictedPaths: Object.freeze(conflictedPaths),
    stagedPaths: Object.freeze(stagedPaths),
  });
}

/** 校验当前实时快照与会话是否仍严格匹配 Abort 确认框打开时冻结的 Revert 流程基线（W3B-R2-P1-03） */
export function isRevertAbortBaselineMatching(
  baseline: RevertAbortConfirmationBaseline | null,
  snapshot: RepoSnapshot | null,
  selectionGeneration: number,
): { readonly matched: boolean; readonly reason: string | null } {
  if (baseline === null || snapshot === null) {
    return {
      matched: false,
      reason: '当前仓库或 Revert 确认基线已失效，请重新核对仓库状态。',
    };
  }
  if (
    baseline.repoId !== snapshot.repoId ||
    baseline.selectionGeneration !== selectionGeneration
  ) {
    return {
      matched: false,
      reason: '活动仓库或会话代次已发生变化，原中止 Revert 确认已作废。',
    };
  }
  if (snapshot.operationKind !== 'Reverting') {
    return {
      matched: false,
      reason: '仓库已离开进行中的 Revert 状态，原中止确认已自动作废。',
    };
  }
  if (
    baseline.headKind !== snapshot.headKind ||
    baseline.headBranch !== snapshot.headBranch ||
    baseline.headOid !== snapshot.headOid
  ) {
    return {
      matched: false,
      reason: '当前分支或 HEAD 提交在打开确认框后已发生变化，原中止确认已作废。',
    };
  }
  if (
    baseline.stateVersion !== snapshot.stateVersion ||
    baseline.indexVersion !== snapshot.indexVersion ||
    baseline.operationStep !== snapshot.operationStep ||
    baseline.operationTotal !== snapshot.operationTotal
  ) {
    return {
      matched: false,
      reason:
        '仓库快照、暂存区版本或 Revert 进度在打开确认框后已发生变化（可能已被新流程替换），请重新核对后再确认中止。',
    };
  }
  return { matched: true, reason: null };
}

/** 继续 / 中止 Revert 写操作入参 */
export interface RevertExitInput {
  readonly repoId?: string;
  /** 中止 Revert 必须经过用户显式确认 */
  readonly confirmAbort?: boolean;
  /** 中止 Revert 前端冻结流程基线；传入时在发起 IPC 前严格逐项核对，失配时零 IPC 拦截（绝不透传后端） */
  readonly confirmedAbortBaseline?: RevertAbortConfirmationBaseline | null;
}

/** Hard Reset 前端高危确认冻结基线（严禁透传进后端 ResetCommitRequest 白名单） */
export interface ResetHardConfirmationBaseline {
  readonly repoId: string;
  readonly selectionGeneration: number;
  readonly headKind: HeadKind;
  readonly headBranch: string | null;
  readonly headOid: string;
  readonly stateVersion: number;
  readonly indexVersion: number;
  readonly targetCommitOid: string;
  readonly mode: ResetMode;
}

/** 发起 Reset 写操作入参（Hard 模式强制要求 confirmHardReset === true） */
export interface ResetCommitInput {
  readonly repoId?: string;
  readonly targetCommitOid: string;
  readonly mode: ResetMode;
  /** Hard 模式强制高危二次确认标记；仅用于前端门禁核验，绝不透传进后端 ResetCommitRequest 白名单 */
  readonly confirmHardReset?: boolean;
  /** Hard 模式前端冻结确认基线；若传入（或为 null）则在发起 IPC 前严格逐项复核，失配时拒绝发送 IPC */
  readonly confirmedHardResetBaseline?: ResetHardConfirmationBaseline | null;
}

/** Revert（发起 / 继续 / 中止）统一执行结果 */
export interface RevertExecutionResult {
  readonly action: 'revert' | 'continue' | 'abort';
  readonly response: RevertCommitResponse;
  readonly snapshotApplied: boolean;
  readonly hasConflicts: boolean;
}

/** Reset 执行结果 */
export interface ResetExecutionResult {
  readonly response: ResetCommitResponse;
  readonly snapshotApplied: boolean;
}

/** History 写操作编排器显式依赖 */
export interface HistoryOperationsDeps {
  readonly activityController: ActivityController;
  readonly repoOperationState: RepoOperationState;
  readonly invokeCancelBackendOperation: (
    operationId: string,
    repoId: string | null,
  ) => Promise<void>;
  readonly isSameActiveRepoSession: (
    repoId: string,
    capturedGen: number,
  ) => boolean;
  readonly rescanRepoSnapshot: (repoId: string) => Promise<RepoSnapshot>;
  readonly loadRefsForActiveRepo: (
    repoId: string,
    expectedGen: number,
    options?: { invalidateHistoryOnRefChange?: boolean },
  ) => Promise<unknown>;
  readonly syncStoresAfterSnapshotApplied: (
    nextSnap: RepoSnapshot,
    switchedRepo: boolean,
    options?: { skipRefsReload?: boolean },
  ) => void;
  /** 写操作完成后按原仓库与会话代次补发撤销摘要查询（防止先广播快照后入栈竞态，W1B-R1-P1-02） */
  readonly refreshUndoStateForSession?: (
    repoId: string,
    capturedGen: number,
  ) => void;
  readonly bumpHistoryRefreshSeq: () => void;
  readonly switchToWorkingCopyView: () => void;
  readonly setNotice: (notice: ShellNoticeInput) => void;
  readonly sanitizeToolbarError?: (error: CommandError) => CommandError;
  readonly nextOperationId?: (prefix: string) => string;
  /** 可选查询：当前中止 Revert 确认模态是否正处于打开态（打开期间严禁后台触发 Continue） */
  readonly isRevertAbortModalOpen?: () => boolean;
  /** 可选查询：当前是否存在任一阻断性模态对话框处于打开态 */
  readonly isBlockingModalOpen?: () => boolean;
}

/** 创建主壳 History（Revert / Reset，严禁 Cherry-pick）写操作编排控制器 */
export function createHistoryOperations(deps: HistoryOperationsDeps) {
  const {
    activityController,
    repoOperationState,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    rescanRepoSnapshot,
    loadRefsForActiveRepo,
    syncStoresAfterSnapshotApplied,
    bumpHistoryRefreshSeq,
    switchToWorkingCopyView,
    setNotice,
  } = deps;
  const sanitizeError = deps.sanitizeToolbarError ?? redactCommandError;
  const nextOpId = deps.nextOperationId ?? generateUniqueOperationId;

  function resolveWriteContext(explicitRepoId?: string): {
    readonly snapshot: RepoSnapshot;
    readonly capturedGen: number;
    readonly initiatedLockSeq: number;
  } {
    const snap = repoStore.snapshot;
    if (snap === null) {
      throw createBusyOrModalBlockedError('当前没有已打开的仓库，无法执行提交历史操作。');
    }
    if (explicitRepoId !== undefined && explicitRepoId !== snap.repoId) {
      throw createBusyOrModalBlockedError('目标仓库已切换，已取消本次历史写操作。');
    }
    const capturedGen = repoStore.selectionGeneration;
    if (repoOperationState.isRepoNeedsRecovery(snap.repoId, capturedGen)) {
      throw createRecoveryBlockedError(
        repoOperationState.getRecoveryReason(snap.repoId, capturedGen),
      );
    }
    if (repoOperationState.isRepoBusyNow(snap.repoId) || repoStore.isBusy) {
      throw createBusyOrModalBlockedError('当前仓库正在执行其他写操作或同步任务，请稍后再试。');
    }
    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      snap.repoId,
      capturedGen,
    );
    return {
      snapshot: snap,
      capturedGen,
      initiatedLockSeq,
    };
  }

  function applySnapshotAndRefreshHistory(
    targetRepoId: string,
    capturedGen: number,
    nextSnap: RepoSnapshot,
  ): boolean {
    const sameSession =
      isSameActiveRepoSession(targetRepoId, capturedGen) &&
      repoStore.applySnapshot(nextSnap, { generation: capturedGen });
    if (sameSession) {
      syncStoresAfterSnapshotApplied(nextSnap, false);
      bumpHistoryRefreshSeq();
      void loadRefsForActiveRepo(targetRepoId, capturedGen, {
        invalidateHistoryOnRefChange: true,
      });
      activityController.syncRepoSnapshot?.(nextSnap, {
        setActive: true,
        selectionGeneration: capturedGen,
      });
    } else {
      deps.refreshUndoStateForSession?.(targetRepoId, capturedGen);
    }
    return sameSession;
  }

  async function handleHistoryWriteError(params: {
    readonly err: unknown;
    readonly targetRepoId: string;
    readonly capturedGen: number;
    readonly taskId: string;
    readonly actionLabel: string;
  }): Promise<CommandError> {
    const normalized = sanitizeError(normalizeCommandError(params.err));
    const recovery = inspectWave3ErrorRecovery(normalized);

    if (recovery.needsRecovery) {
      const recoveryReason =
        recovery.rescanError !== null
          ? `${params.actionLabel}写后状态不确定或重扫失败：${recovery.rescanError}`
          : `${params.actionLabel}结果不确定或未完成清理：${normalized.message}`;
      // 仅在仍归属原仓库与原会话代次时施加恢复锁和通知，彻底防止已关闭/切换的旧会话覆盖新会话有效锁
      if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
        repoOperationState.markRepoNeedsRecovery(
          params.targetRepoId,
          recoveryReason,
          {
            scope: 'working_copy',
            generation: params.capturedGen,
          },
        );
        setNotice({
          level: 'error',
          category: 'error',
          title: `${params.actionLabel}需要刷新恢复`,
          message: recoveryReason,
          nextStep: '已锁定仓库写入口，请点击顶部「刷新恢复」或工具栏「刷新」核对仓库最新状态。',
          errorCode: normalized.code,
        });
      }
      activityController.failTask(params.taskId, normalized);
      return normalized;
    }

    if (normalized.code === 'Cancelled') {
      let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
      if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
        try {
          const rescanned = await rescanRepoSnapshot(params.targetRepoId);
          rescannedVersion = rescanned.stateVersion;
          if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
            bumpHistoryRefreshSeq();
          }
        } catch {
          if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
            repoOperationState.markRepoNeedsRecovery(
              params.targetRepoId,
              `${params.actionLabel}已取消，但后续状态重扫失败，请手动刷新核对仓库状态。`,
              {
                scope: 'working_copy',
                generation: params.capturedGen,
              },
            );
          }
        }
        if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
          setNotice({
            level: 'warning',
            category: 'cancelled',
            title: `${params.actionLabel}已取消`,
            message: `${params.actionLabel}已取消，已同步最新仓库状态。`,
            nextStep: null,
            errorCode: 'Cancelled',
          });
        }
      }
      activityController.markCancelled(params.taskId, {
        stateVersion: rescannedVersion,
      });
      return normalized;
    }

    if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
      setNotice({
        level: 'error',
        category: 'error',
        title: `${params.actionLabel}失败`,
        message: `[${normalized.code}] ${normalized.message}`,
        nextStep:
          normalized.code === 'StaleState'
            ? '当前 HEAD 或工作区已发生变化，请刷新后重新确认。'
            : null,
        errorCode: normalized.code,
      });
    }
    activityController.failTask(params.taskId, normalized);
    return normalized;
  }

  /** 对目标历史提交执行 Revert（合并提交强制校验 mainline 1..parentCount，非合并提交绝不传 mainline） */
  async function revertCommit(
    input: RevertCommitInput,
  ): Promise<RevertExecutionResult> {
    const { snapshot, capturedGen, initiatedLockSeq } = resolveWriteContext(
      input.repoId,
    );
    if (snapshot.headKind === 'Unborn' || snapshot.headOid === null) {
      throw createBusyOrModalBlockedError('当前仓库尚无有效 HEAD 提交，无法执行 Revert。');
    }

    const parentCount =
      typeof input.parentCount === 'number' && Number.isSafeInteger(input.parentCount)
        ? input.parentCount
        : 1;
    let effectiveMainline: number | undefined = undefined;
    if (parentCount > 1) {
      if (
        typeof input.mainline !== 'number' ||
        !Number.isSafeInteger(input.mainline) ||
        input.mainline < 1 ||
        input.mainline > parentCount
      ) {
        const err: CommandError = {
          code: 'InvalidInput',
          message: `目标提交为合并提交（共 ${parentCount} 个父提交），必须选择合法的主线父提交编号（1..${parentCount}）。`,
          retryable: false,
          details: { parentCount, mainline: input.mainline ?? null },
        };
        throw err;
      }
      effectiveMainline = input.mainline;
    }

    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId('history-revert');
    const shortOid = input.targetCommitOid.slice(0, 7);

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: `Revert Commit (${shortOid})`,
      operationType: 'revert_commit',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const response = await repoRevertCommit({
        repoId: targetRepoId,
        targetCommitOid: input.targetCommitOid,
        expectedHeadOid: snapshot.headOid,
        ...(effectiveMainline !== undefined ? { mainline: effectiveMainline } : {}),
        noCommit: input.noCommit === true,
        operationId,
        expectedStateVersion: snapshot.stateVersion,
      });

      const snapshotApplied = applySnapshotAndRefreshHistory(
        targetRepoId,
        capturedGen,
        response.snapshot,
      );

      const isConflictOrReverting =
        response.hasConflicts || response.snapshot.operationKind === 'Reverting';
      const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);
      if (isConflictOrReverting) {
        const conflictCount = Math.max(
          response.snapshot.conflictCount,
          response.snapshot.conflictedPaths.length,
        );
        const conflictMsg =
          conflictCount > 0
            ? `Revert 提交 ${shortOid} 遇到 ${conflictCount} 个冲突文件，已进入进行中 Revert 状态。`
            : `Revert 提交 ${shortOid} 进入进行中 Revert 状态，请检查工作区后继续或中止。`;
        const isStaleConflict =
          !sameSession ||
          activityController.isRepoSnapshotStale?.(response.snapshot) === true;
        activityController.markConflict(
          task.taskId,
          {
            code: 'RepoConflict',
            message: conflictMsg,
            retryable: false,
            details: {
              reason: 'revert_conflict',
              operationKind: response.snapshot.operationKind,
              conflictCount,
              conflictedPaths: response.snapshot.conflictedPaths,
            },
          },
          {
            snapshotStateVersion: response.snapshot.stateVersion,
            snapshotIndexVersion: response.snapshot.indexVersion,
            operationKind: 'Reverting',
            stale: isStaleConflict,
          },
        );
        if (sameSession) {
          switchToWorkingCopyView();
          setNotice({
            level: 'warning',
            category: 'conflict',
            title: 'Revert 遇到合并冲突',
            message: conflictMsg,
            nextStep: '请在 Working Copy 中解决冲突并暂存，随后点击「继续 Revert (Continue)」或随时点击「中止 Revert (Abort)」。',
            errorCode: 'RepoConflict',
          });
        }
      } else {
        if (snapshotApplied) {
          repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
            scope: 'working_copy',
            generation: capturedGen,
            minLockSeq: initiatedLockSeq,
          });
        }
        const doneMsg =
          input.noCommit === true
            ? `已将提交 ${shortOid} 的反向改动应用到工作区与暂存区（未自动创建提交）。`
            : response.createdCommitOid
              ? `已完成提交 ${shortOid} 的 Revert，新提交为 ${response.createdCommitOid.slice(0, 7)}。`
              : `已完成提交 ${shortOid} 的 Revert。`;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          setNotice({
            level: 'success',
            category: 'success',
            title: 'Revert 已完成',
            message: doneMsg,
            nextStep: null,
          });
        }
        activityController.completeTask(task.taskId, {
          message: doneMsg,
        });
      }

      return {
        action: 'revert',
        response,
        snapshotApplied,
        hasConflicts: response.hasConflicts,
      };
    } catch (err) {
      throw await handleHistoryWriteError({
        err,
        targetRepoId,
        capturedGen,
        taskId: task.taskId,
        actionLabel: 'Revert 提交',
      });
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 继续进行中的 Revert 操作（直接调用 Wave 3A `repoRevertContinue`；模态确认打开期间严禁在背景触发） */
  async function revertContinue(
    input: RevertExitInput = {},
  ): Promise<RevertExecutionResult> {
    if (
      deps.isRevertAbortModalOpen?.() === true ||
      deps.isBlockingModalOpen?.() === true
    ) {
      throw createBusyOrModalBlockedError(
        '当前存在打开的确认对话框（例如中止 Revert 确认框），已阻止在背景执行继续 Revert。',
      );
    }
    const { snapshot, capturedGen, initiatedLockSeq } = resolveWriteContext(
      input.repoId,
    );
    if (snapshot.operationKind !== 'Reverting') {
      throw createBusyOrModalBlockedError('当前仓库没有进行中的 Revert 操作，无法继续。');
    }
    const hasConflicts =
      snapshot.conflictCount > 0 || snapshot.conflictedPaths.length > 0;
    if (hasConflicts) {
      const err: CommandError = {
        code: 'RepoConflict',
        message: '仍存在未解决的冲突文件，请先解决全部冲突并暂存后再继续 Revert。',
        retryable: false,
        details: {
          conflictCount: snapshot.conflictCount,
          conflictedPaths: snapshot.conflictedPaths,
        },
      };
      throw err;
    }

    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId('history-revert-continue');

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: 'Continue Revert',
      operationType: 'revert_continue',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const response = await repoRevertContinue({
        repoId: targetRepoId,
        operationId,
        expectedStateVersion: snapshot.stateVersion,
        expectedIndexVersion: snapshot.indexVersion,
      });

      const snapshotApplied = applySnapshotAndRefreshHistory(
        targetRepoId,
        capturedGen,
        response.snapshot,
      );

      const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);
      if (response.hasConflicts || response.snapshot.operationKind === 'Reverting') {
        const conflictCount = Math.max(
          response.snapshot.conflictCount,
          response.snapshot.conflictedPaths.length,
        );
        const msg =
          conflictCount > 0
            ? `继续 Revert 后仍有 ${conflictCount} 个未解决冲突文件。`
            : '继续 Revert 后仍处于进行中 Revert 状态，请检查仓库状态。';
        const isStaleConflict =
          !sameSession ||
          activityController.isRepoSnapshotStale?.(response.snapshot) === true;
        activityController.markConflict(
          task.taskId,
          {
            code: 'RepoConflict',
            message: msg,
            retryable: false,
            details: {
              reason: 'revert_conflict',
              conflictCount,
              conflictedPaths: response.snapshot.conflictedPaths,
            },
          },
          {
            snapshotStateVersion: response.snapshot.stateVersion,
            snapshotIndexVersion: response.snapshot.indexVersion,
            operationKind: 'Reverting',
            stale: isStaleConflict,
          },
        );
        if (sameSession) {
          setNotice({
            level: 'warning',
            category: 'conflict',
            title: '继续 Revert 遇到新冲突',
            message: msg,
            nextStep: '请继续解决冲突并暂存，或点击「中止 Revert (Abort)」放弃回退。',
            errorCode: 'RepoConflict',
          });
        }
      } else {
        if (snapshotApplied) {
          repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
            scope: 'working_copy',
            generation: capturedGen,
            minLockSeq: initiatedLockSeq,
          });
        }
        const doneMsg = response.createdCommitOid
          ? `已继续完成 Revert，新提交为 ${response.createdCommitOid.slice(0, 7)}。`
          : '已继续完成 Revert 操作。';
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          repoStore.clearErrorForSource(targetRepoId, 'operation_exit');
          setNotice({
            level: 'success',
            category: 'success',
            title: 'Revert 已完成',
            message: doneMsg,
            nextStep: null,
          });
        }
        activityController.completeTask(task.taskId, {
          message: doneMsg,
        });
      }

      return {
        action: 'continue',
        response,
        snapshotApplied,
        hasConflicts: response.hasConflicts,
      };
    } catch (err) {
      throw await handleHistoryWriteError({
        err,
        targetRepoId,
        capturedGen,
        taskId: task.taskId,
        actionLabel: '继续 Revert',
      });
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 中止进行中的 Revert 操作（要求显式确认 `confirmAbort === true`，直接调用 Wave 3A `repoRevertAbort`） */
  async function revertAbort(
    input: RevertExitInput = {},
  ): Promise<RevertExecutionResult> {
    if (input.confirmAbort !== true) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: '中止进行中的 Revert 需要用户显式确认，已阻止未确认的中止操作。',
        retryable: false,
        details: { confirmAbortRequired: true },
      };
      throw err;
    }

    const { snapshot, capturedGen, initiatedLockSeq } = resolveWriteContext(
      input.repoId,
    );
    if (snapshot.operationKind !== 'Reverting') {
      throw createBusyOrModalBlockedError('当前仓库没有进行中的 Revert 操作，无法中止。');
    }

    // W3B-R2-P1-03：若传入打开确认框时冻结的 Revert 流程基线，在发送 IPC 前逐项核对，失配时零 IPC 拦截
    if (input.confirmedAbortBaseline !== undefined) {
      const baselineCheck = isRevertAbortBaselineMatching(
        input.confirmedAbortBaseline,
        snapshot,
        capturedGen,
      );
      if (!baselineCheck.matched) {
        const staleAbortErr: CommandError = {
          code: 'StaleState',
          message:
            baselineCheck.reason ??
            '进行中的 Revert 流程或仓库快照在确认后已变化，已阻止中止操作，请核对最新仓库状态后重新确认。',
          retryable: true,
          details: {
            reason: 'revert_abort_confirmation_baseline_mismatch',
            currentOperationKind: snapshot.operationKind,
            currentHeadBranch: snapshot.headBranch,
            currentHeadOid: snapshot.headOid,
            currentStateVersion: snapshot.stateVersion,
            currentIndexVersion: snapshot.indexVersion,
          },
        };
        throw staleAbortErr;
      }
    }

    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId('history-revert-abort');

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: 'Abort Revert',
      operationType: 'revert_abort',
      cancellable: false,
      backendCancellable: false,
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const response = await repoRevertAbort({
        repoId: targetRepoId,
        operationId,
        expectedStateVersion: snapshot.stateVersion,
        expectedIndexVersion: snapshot.indexVersion,
      });

      const snapshotApplied = applySnapshotAndRefreshHistory(
        targetRepoId,
        capturedGen,
        response.snapshot,
      );
      if (snapshotApplied) {
        repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
          scope: 'working_copy',
          generation: capturedGen,
          minLockSeq: initiatedLockSeq,
        });
      }

      const doneMsg = '已安全中止进行中的 Revert 操作，并恢复仓库至回退前状态。';
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.clearErrorForSource(targetRepoId, 'operation_exit');
        setNotice({
          level: 'success',
          category: 'success',
          title: '已中止 Revert',
          message: doneMsg,
          nextStep: null,
        });
      }
      activityController.completeTask(task.taskId, {
        message: doneMsg,
      });

      return {
        action: 'abort',
        response,
        snapshotApplied,
        hasConflicts: response.hasConflicts,
      };
    } catch (err) {
      throw await handleHistoryWriteError({
        err,
        targetRepoId,
        capturedGen,
        taskId: task.taskId,
        actionLabel: '中止 Revert',
      });
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 按 Soft / Mixed / Hard 模式重置当前分支至目标提交（Hard 强制要求 confirmHardReset === true） */
  async function resetCommit(
    input: ResetCommitInput,
  ): Promise<ResetExecutionResult> {
    if (input.mode === 'Hard' && input.confirmHardReset !== true) {
      const err: CommandError = {
        code: 'InvalidInput',
        message:
          'Hard Reset 会永久丢弃已跟踪文件的未提交工作区与暂存区改动，必须完成显式高危确认（confirmHardReset=true）后才可执行。',
        retryable: false,
        details: { confirmHardResetRequired: true, mode: 'Hard' },
      };
      throw err;
    }

    const { snapshot, capturedGen, initiatedLockSeq } = resolveWriteContext(
      input.repoId,
    );
    if (snapshot.headKind === 'Unborn' || snapshot.headOid === null) {
      throw createBusyOrModalBlockedError('当前仓库尚无有效 HEAD 提交，无法执行 Reset。');
    }

    // W3B-R1-P0-01：Hard Reset 若携带冻结基线（弹窗路径必传），发起 IPC 前严格逐项复核，任一字段漂移即拒绝 IPC
    if (
      input.mode === 'Hard' &&
      input.confirmedHardResetBaseline !== undefined
    ) {
      const baseline = input.confirmedHardResetBaseline;
      const baselineMatched =
        baseline !== null &&
        baseline.repoId === snapshot.repoId &&
        baseline.selectionGeneration === capturedGen &&
        baseline.headKind === snapshot.headKind &&
        baseline.headBranch === snapshot.headBranch &&
        baseline.headOid === snapshot.headOid &&
        baseline.stateVersion === snapshot.stateVersion &&
        baseline.indexVersion === snapshot.indexVersion &&
        baseline.targetCommitOid === input.targetCommitOid &&
        baseline.mode === 'Hard';
      if (!baselineMatched) {
        const staleErr: CommandError = {
          code: 'StaleState',
          message:
            'Hard Reset 确认后仓库分支、HEAD 或工作区/暂存区快照已发生变化，已阻止本次高危重置，请核对最新仓库状态后重新确认。',
          retryable: true,
          details: {
            reason: 'hard_reset_confirmation_baseline_mismatch',
            currentHeadOid: snapshot.headOid,
            currentStateVersion: snapshot.stateVersion,
            currentIndexVersion: snapshot.indexVersion,
          },
        };
        throw staleErr;
      }
    }

    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId(`history-reset-${input.mode.toLowerCase()}`);
    const shortTarget = input.targetCommitOid.slice(0, 7);

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: `Reset (${input.mode}) → ${shortTarget}`,
      operationType: 'reset_commit',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      // 严格仅传递后端 ResetCommitRequest 白名单 7 字段（绝不附加 confirmHardReset）
      const response = await repoResetCommit({
        repoId: targetRepoId,
        targetCommitOid: input.targetCommitOid,
        mode: input.mode,
        expectedHeadOid: snapshot.headOid,
        operationId,
        expectedStateVersion: snapshot.stateVersion,
        expectedIndexVersion: snapshot.indexVersion,
      });

      const snapshotApplied = applySnapshotAndRefreshHistory(
        targetRepoId,
        capturedGen,
        response.snapshot,
      );
      if (snapshotApplied) {
        repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
          scope: 'working_copy',
          generation: capturedGen,
          minLockSeq: initiatedLockSeq,
        });
      }

      const modeZh =
        input.mode === 'Soft'
          ? '软重置 (Soft)'
          : input.mode === 'Mixed'
            ? '混合重置 (Mixed)'
            : '硬重置 (Hard)';
      const doneMsg = `已完成 ${modeZh}：HEAD 已从 ${response.previousHeadOid.slice(0, 7)} 移动至 ${response.newHeadOid.slice(0, 7)}。`;
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        setNotice({
          level: 'success',
          category: 'success',
          title: 'Reset 已完成',
          message: doneMsg,
          nextStep: null,
        });
      }
      activityController.completeTask(task.taskId, {
        message: doneMsg,
      });

      return {
        response,
        snapshotApplied,
      };
    } catch (err) {
      throw await handleHistoryWriteError({
        err,
        targetRepoId,
        capturedGen,
        taskId: task.taskId,
        actionLabel: `Reset (${input.mode})`,
      });
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  return {
    revertCommit,
    revertContinue,
    revertAbort,
    resetCommit,
  };
}

/** History 写操作编排控制器类型 */
export type HistoryOperationsController = ReturnType<typeof createHistoryOperations>;
