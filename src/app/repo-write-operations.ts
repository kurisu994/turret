// 仓库写操作执行：进行中操作出口、暂存/取消暂存与提交，统一接入 Activity 真实取消闭环与按仓忙碌态。
import {
  IPC_COMMANDS,
  invokeCommand,
  invokeRepoOperationExit,
  normalizeCommandError,
  type CommandError,
  type CommitRequest,
  type RepoOperationExitActionKind,
  type RepoSnapshot,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import { redactCommandError } from '../components/toolbar/Activity.redact';
import { didOperationExitAdvanceToNextConflict } from '../components/toolbar/Activity.taskModel';
import type { ActivityController } from './activity-types';
import {
  buildBranchCancelledNotice,
  classifyBranchCommandError,
  classifyOperationExitOutcome,
  type ShellNoticeInput,
} from './branch-operation-feedback';
import type { RepoOperationState } from './repo-operation-state.svelte';
import { extractRecoveryDetailsFromError } from './sync-outcome';

/** 仓库写操作控制器显式依赖 */
export interface RepoWriteOperationsDeps {
  activityController: ActivityController;
  repoOperationState: RepoOperationState;
  invokeCancelBackendOperation: (operationId: string, repoId: string | null) => Promise<void>;
  isSameActiveRepoSession: (repoId: string, capturedGen: number) => boolean;
  rescanRepoSnapshot: (repoId: string) => Promise<RepoSnapshot>;
  syncStoresAfterSnapshotApplied: (
    nextSnap: RepoSnapshot,
    switchedRepo: boolean,
    options?: { skipRefsReload?: boolean },
  ) => void;
  nextOperationId: (prefix: string) => string;
  /** 可选命令错误脱敏函数（缺省回退至 redactCommandError，确保凭据与敏感信息绝不泄漏） */
  sanitizeToolbarError?: (error: CommandError) => CommandError;
  /** 可选主壳结构化通知回调（用于 Continue / Skip / Abort 及 Stage/Unstage 写后恢复反馈） */
  setNotice?: (notice: ShellNoticeInput) => void;
  /** 可选写后重扫失败后的补偿刷新回调（R2-P1-04：非菜单入口触发 Stage/Unstage 时自动补偿刷新） */
  refreshRepoAfterRecovery?: (context: {
    readonly repoId: string;
    readonly selectionGeneration?: number;
  }) => Promise<{
    readonly ok: boolean;
    readonly superseded?: boolean;
    readonly error?: CommandError;
  }>;
  /** 可选模态对话框打开态查询（R2-P1-07：模态打开期间阻断无关背景写请求） */
  isModalOpen?: () => boolean;
}

/** 创建仓库写操作控制器 */
export function createRepoWriteOperations(deps: RepoWriteOperationsDeps) {
  const {
    activityController,
    repoOperationState,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    rescanRepoSnapshot,
    syncStoresAfterSnapshotApplied,
  } = deps;
  const sanitizeError = deps.sanitizeToolbarError ?? redactCommandError;

  /** 最终写入口统一兜底校验：模态确认框打开或仓库处于恢复锁期间一律拒绝无关背景写操作（R2-P1-07） */
  function assertRepoWriteAllowed(
    targetRepoId: string,
    capturedGen: number,
  ): void {
    if (repoOperationState.isRepoNeedsRecovery(targetRepoId, capturedGen)) {
      const reason =
        repoOperationState.getRecoveryReason(targetRepoId, capturedGen) ??
        '当前仓库处于写后待恢复状态，请先刷新核对仓库状态后再执行写操作。';
      const blockedErr: CommandError = {
        code: 'StaleState',
        message: reason,
        retryable: true,
        details: {
          needsRecovery: true,
          blockedByRecoveryLock: true,
        },
      };
      throw blockedErr;
    }
    if (deps.isModalOpen?.() === true) {
      const modalBlockedErr: CommandError = {
        code: 'InvalidInput',
        message: '当前有确认对话框或模态面板处于打开状态，已阻止背景工作区写操作。',
        retryable: false,
        details: {
          blockedByModal: true,
        },
      };
      throw modalBlockedErr;
    }
  }

  /** 执行进行中仓库操作出口（Continue / Skip / Abort）：接入后端真实 execute_operation_exit、按仓隔离忙碌态与真实结果反馈 */
  async function runRepoOperationExit(
    action: RepoOperationExitActionKind,
  ): Promise<void> {
    const snap = repoStore.snapshot;
    if (!snap || snap.operationKind === 'None') {
      return;
    }
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    assertRepoWriteAllowed(targetRepoId, capturedGen);
    const hasUnresolvedConflicts =
      snap.conflictCount > 0 || snap.conflictedPaths.length > 0;
    if (
      action === 'continue' &&
      (!snap.allowedActions.canContinueOperation || hasUnresolvedConflicts)
    ) {
      return;
    }
    if (
      action === 'skip' &&
      (snap.operationKind === 'Merging' || !snap.allowedActions.canSkipOperation)
    ) {
      return;
    }
    if (action === 'abort' && !snap.allowedActions.canAbortOperation) {
      return;
    }

    const previousOperationKind = snap.operationKind;
    const operationId = deps.nextOperationId(`operation-${action}`);
    const labelMap: Record<RepoOperationExitActionKind, string> = {
      continue: 'Continue Operation',
      skip: 'Skip Operation Step',
      abort: 'Abort Operation',
    };
    const actionZhMap: Record<RepoOperationExitActionKind, string> = {
      continue: '继续当前操作',
      skip: '跳过当前提交',
      abort: '中止当前操作',
    };
    const cancellable = action !== 'abort';

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `${labelMap[action]} (${previousOperationKind})`,
      operationType: 'operation_exit',
      cancellable,
      backendCancellable: cancellable,
      onCancel: cancellable
        ? () => invokeCancelBackendOperation(operationId, targetRepoId)
        : undefined,
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      await invokeRepoOperationExit({
        repoId: targetRepoId,
        action,
        operationId,
        expectedStateVersion: snap.stateVersion,
        expectedIndexVersion: snap.indexVersion,
      });
      const rescanned = await rescanRepoSnapshot(targetRepoId);
      const sameSessionAfterRescan = isSameActiveRepoSession(
        targetRepoId,
        capturedGen,
      );
      activityController.syncRepoSnapshot?.(rescanned, {
        setActive: sameSessionAfterRescan,
      });
      const outcome = classifyOperationExitOutcome({
        previousOperationKind,
        action,
        afterSnapshot: rescanned,
      });

      if (outcome.hasRemainingConflicts) {
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          repoStore.clearErrorForSource(targetRepoId, 'operation_exit');
          deps.setNotice?.(outcome.notice);
        }
        activityController.markConflict(
          task.taskId,
          {
            code: 'RepoConflict',
            message: outcome.activityMessage,
            retryable: false,
            details: {
              reason:
                rescanned.operationKind === 'Rebasing'
                  ? 'rebase_conflict'
                  : rescanned.operationKind === 'Merging'
                    ? 'merge_conflict'
                    : 'conflict',
              operationKind: rescanned.operationKind,
              conflictCount: rescanned.conflictCount,
              conflictedPaths: rescanned.conflictedPaths,
            },
          },
          {
            snapshotStateVersion: rescanned.stateVersion,
            snapshotIndexVersion: rescanned.indexVersion,
            operationKind:
              rescanned.operationKind !== 'None'
                ? rescanned.operationKind
                : previousOperationKind,
          },
        );
        return;
      }

      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        if (outcome.completed) {
          repoStore.clearErrorForSource(targetRepoId, 'operation_exit');
          if (repoStore.lastError?.code === 'RepoConflict') {
            repoStore.setError(null);
          }
        }
        deps.setNotice?.(outcome.notice);
      }
      activityController.completeTask(task.taskId, {
        message: outcome.activityMessage,
      });
    } catch (err) {
      const normalized = sanitizeError(normalizeCommandError(err));
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
            activityController.syncRepoSnapshot?.(rescanned, {
              setActive: isSameActiveRepoSession(targetRepoId, capturedGen),
            });
          } catch {
            // 重扫失败不阻断已取消终态收口
          }
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            deps.setNotice?.(
              buildBranchCancelledNotice({
                actionLabel: actionZhMap[action],
                stateVersion: rescannedVersion,
              }),
            );
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
        // P1-2：与 branch-*-operations.ts 对齐，取消经重扫与 warning 通知收口后直接返回，绝不向 StatusBanner 抛错渲染红卡
        return;
      }

      let rescannedConflictSnap: RepoSnapshot | null = null;
      if (
        normalized.code === 'RepoConflict' &&
        isSameActiveRepoSession(targetRepoId, capturedGen)
      ) {
        try {
          rescannedConflictSnap = await rescanRepoSnapshot(targetRepoId);
          activityController.syncRepoSnapshot?.(rescannedConflictSnap, {
            setActive: isSameActiveRepoSession(targetRepoId, capturedGen),
          });
        } catch {
          // 重扫失败时回落为常规错误反馈
        }
      }
      // R2-P2-03 & R3-P2-04 & R4-P2-04：在 Continue / Skip 路径中严格区分「推进到下一步并触发新冲突」
      // 与「Skip/Continue 自身执行失败未推进（原有冲突仍存在）」：
      // - 结合操作前后的步数、操作类型、HEAD、Index 版本与冲突路径集合，以及明确的非冲突执行失败诊断裁决；
      // - 无法证明操作已推进到下一步时，按失败处理：保留原冲突任务为 active_conflict，绝不归入 resolved_history，
      //   并将实际失败诊断写入错误卡片与主壳反馈。
      const advancedToNextConflict =
        (action === 'continue' || action === 'skip') &&
        didOperationExitAdvanceToNextConflict({
          action,
          beforeSnapshot: snap,
          afterSnapshot: rescannedConflictSnap,
          error: normalized,
        });

      if (advancedToNextConflict) {
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          repoStore.clearErrorForSource(targetRepoId, 'operation_exit');
          if (rescannedConflictSnap !== null) {
            const conflictOutcome = classifyOperationExitOutcome({
              previousOperationKind,
              action,
              afterSnapshot: rescannedConflictSnap,
            });
            deps.setNotice?.(conflictOutcome.notice);
          } else {
            deps.setNotice?.({
              level: 'warning',
              category: 'conflict',
              title: `${actionZhMap[action]}遇到新冲突（状态重扫失败）`,
              message: `${actionZhMap[action]}推进后再次遇到冲突，但后续状态重扫失败，请手动刷新快照以核对最新冲突文件。`,
              nextStep:
                '请先点击 Refresh 刷新仓库状态，随后在状态横幅中解决剩余冲突并暂存，或随时点击 Abort 中止操作。',
              errorCode: 'RepoConflict',
            });
          }
        }
        activityController.markConflict(task.taskId, normalized, {
          snapshotStateVersion: rescannedConflictSnap?.stateVersion ?? null,
          snapshotIndexVersion: rescannedConflictSnap?.indexVersion ?? null,
          operationKind:
            rescannedConflictSnap !== null &&
            rescannedConflictSnap.operationKind !== 'None'
              ? rescannedConflictSnap.operationKind
              : previousOperationKind,
        });
        // P1-2：多步操作推进命中下一步冲突时，由冲突恢复横幅与 warning 通知接管，不写入 repoStore.lastError 也不抛给 StatusBanner 叠加红卡
        return;
      }

      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(normalized, {
          repoId: targetRepoId,
          source: 'operation_exit',
        });
        deps.setNotice?.(
          classifyBranchCommandError(
            'operation_exit',
            normalized,
            actionZhMap[action],
            rescannedConflictSnap,
          ),
        );
      }
      activityController.failTask(task.taskId, normalized);
      throw normalized;
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 识别暂存/取消暂存结构化恢复详情（含 needsRecovery / writeSucceeded / rescanError / refreshFailed，R2-P1-04） */
  function inspectStageRecoveryDetails(error: CommandError): {
    readonly needsRecovery: boolean;
    readonly writeSucceeded: boolean;
    readonly refreshFailed: boolean;
    readonly rescanError: string | null;
  } {
    const base = extractRecoveryDetailsFromError(error);
    const refreshFailed =
      error.details !== null &&
      typeof error.details === 'object' &&
      Reflect.get(error.details, 'refreshFailed') === true;
    return {
      needsRecovery:
        base.needsRecovery || base.rescanError !== null || refreshFailed,
      writeSucceeded: base.writeSucceeded,
      refreshFailed,
      rescanError: base.rescanError,
    };
  }

  /** 执行暂存或取消暂存操作：按 operationId 接入 Activity 真实后端取消闭环、结构化写后恢复分类与按仓恢复阻断（R2-P1-04） */
  async function runStageOrUnstagePaths(
    kind: 'stage' | 'unstage',
    paths: string[],
    options?: { readonly callerHandlesRecoveryRefresh?: boolean },
  ): Promise<void> {
    const snap = repoStore.snapshot;
    if (!snap || paths.length === 0) {
      return;
    }
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    assertRepoWriteAllowed(targetRepoId, capturedGen);
    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      targetRepoId,
      capturedGen,
    );
    const actionLabel = kind === 'stage' ? '暂存' : '取消暂存';
    const operationId = deps.nextOperationId(kind);
    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `${kind === 'stage' ? 'Stage' : 'Unstage'} (${paths.length} file${paths.length > 1 ? 's' : ''})`,
      operationType: kind,
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const command =
        kind === 'stage'
          ? IPC_COMMANDS.REPO_STAGE_PATHS
          : IPC_COMMANDS.REPO_UNSTAGE_PATHS;
      const nextSnap = await invokeCommand(command, {
        request: {
          repoId: targetRepoId,
          paths,
          operationId,
          expectedStateVersion: snap.stateVersion,
          expectedIndexVersion: snap.indexVersion,
        },
      });
      const sameSession =
        isSameActiveRepoSession(targetRepoId, capturedGen) &&
        repoStore.applySnapshot(nextSnap, { generation: capturedGen });
      if (sameSession) {
        syncStoresAfterSnapshotApplied(nextSnap, false);
        repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
          scope: 'working_copy',
          generation: capturedGen,
          minLockSeq: initiatedLockSeq,
        });
      }
      activityController.syncRepoSnapshot?.(nextSnap, {
        setActive: sameSession,
      });
      activityController.completeTask(task.taskId, {
        message: `${actionLabel}完成 (state v${nextSnap.stateVersion})`,
      });
    } catch (err) {
      const normalized = sanitizeError(normalizeCommandError(err));
      const recovery = inspectStageRecoveryDetails(normalized);
      if (recovery.needsRecovery) {
        const rescanDetail = recovery.rescanError ?? normalized.message;
        const recoveryReason =
          recovery.writeSucceeded || recovery.refreshFailed
            ? `${actionLabel}已完成，但写后重扫刷新仓库状态失败：${rescanDetail}`
            : `${actionLabel}后仓库重扫失败（结果不确定，需刷新恢复）：${rescanDetail}`;
        repoOperationState.markRepoNeedsRecovery(targetRepoId, recoveryReason, {
          scope: 'working_copy',
          generation: capturedGen,
        });

        const baseDetails =
          normalized.details !== null && typeof normalized.details === 'object'
            ? normalized.details
            : {};
        const activityError: CommandError = {
          ...normalized,
          message:
            recovery.writeSucceeded || recovery.refreshFailed
              ? `${actionLabel}已完成，但写后重扫刷新仓库状态失败（需刷新恢复）：${rescanDetail}`
              : `${actionLabel}结果不确定，写后重扫刷新失败（需刷新恢复）：${normalized.message}`,
          details: {
            ...baseDetails,
            needsRecovery: true,
            writeSucceeded: recovery.writeSucceeded,
            refreshFailed: recovery.refreshFailed || recovery.writeSucceeded,
            rescanError: recovery.rescanError,
          },
        };
        activityController.failTask(task.taskId, activityError);

        if (
          options?.callerHandlesRecoveryRefresh !== true &&
          isSameActiveRepoSession(targetRepoId, capturedGen)
        ) {
          deps.setNotice?.({
            level: recovery.writeSucceeded || recovery.refreshFailed ? 'warning' : 'error',
            title:
              recovery.writeSucceeded || recovery.refreshFailed
                ? `${actionLabel}已完成，但仓库状态刷新失败`
                : `${actionLabel}结果不确定（需刷新恢复）`,
            message: recoveryReason,
            nextStep: '正在尝试补偿刷新，恢复完成前已暂停后续写操作。',
            errorCode: normalized.code,
          });
          if (deps.refreshRepoAfterRecovery) {
            const refreshRes = await deps.refreshRepoAfterRecovery({
              repoId: targetRepoId,
              selectionGeneration: capturedGen,
            });
            if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
              if (refreshRes.ok) {
                deps.setNotice?.({
                  level: 'warning',
                  title: `${actionLabel}后仓库状态已刷新恢复`,
                  message: `${recoveryReason}。已完成补偿刷新，请核对最新文件列表。`,
                  nextStep: null,
                  errorCode: normalized.code,
                });
              } else if (refreshRes.superseded !== true) {
                const refreshErrMsg =
                  refreshRes.error?.message ?? '自动补偿刷新失败';
                deps.setNotice?.({
                  level: 'error',
                  title: `${actionLabel}后自动恢复刷新失败`,
                  message: `${recoveryReason}。自动补偿刷新失败（${refreshErrMsg}），请先手动刷新核对仓库状态。`,
                  nextStep: '请手动点击 Refresh 刷新并核对仓库状态，恢复完成前已暂停后续写操作。',
                  errorCode: refreshRes.error?.code ?? normalized.code,
                });
              }
            }
          }
        }
      } else if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 重扫失败不阻断已取消终态收口，保留后端回报版本号
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 执行生产提交流程：将 repo_commit 的 operationId 绑定至 Activity 真实取消路径，按仓隔离忙碌态 */
  async function executeRepoCommit(request: CommitRequest): Promise<RepoSnapshot> {
    const capturedGen = repoStore.selectionGeneration;
    assertRepoWriteAllowed(request.repoId, capturedGen);
    const task = activityController.startTask({
      operationId: request.operationId,
      repoId: request.repoId,
      title: request.amend ? 'Git Commit (Amend)' : 'Git Commit',
      operationType: 'commit',
      cancellable: true,
      backendCancellable: true,
      phase: 'running hooks & commit',
      onCancel: () => invokeCancelBackendOperation(request.operationId, request.repoId),
      select: true,
    });

    repoOperationState.setInFlightWriteOp(request.repoId, request.operationId);
    try {
      const committedSnap = await invokeCommand(IPC_COMMANDS.REPO_COMMIT, { request });
      activityController.syncRepoSnapshot?.(committedSnap, {
        setActive: isSameActiveRepoSession(request.repoId, capturedGen),
      });
      activityController.completeTask(task.taskId, {
        message: `提交成功 (state v${committedSnap.stateVersion})`,
      });
      return committedSnap;
    } catch (err) {
      const normalized = normalizeCommandError(err);
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(request.repoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(request.repoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 重扫异常时沿用后端回传的最新状态版本
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
      } else {
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoOperationState.clearInFlightWriteOp(request.repoId, request.operationId);
    }
  }

  return {
    runRepoOperationExit,
    runStageOrUnstagePaths,
    executeRepoCommit,
  };
}
