// 主壳 M1.2 工作副本局部操作与文件菜单写流程控制器：
// 统一接管 Hunk 局部写、文件 Discard 两步流与 .gitignore 追加的按仓忙碌态、Activity 追踪、快照同步与过期重扫。
import {
  normalizeCommandError,
  repoAppendGitignore,
  repoApplyHunk,
  repoDiscardFiles,
  repoPrepareDiscardFiles,
  type AppendGitignoreRequest,
  type AppendGitignoreResponse,
  type ApplyHunkRequest,
  type CommandError,
  type DiscardFilesRequest,
  type DiscardFilesResponse,
  type PrepareDiscardFilesRequest,
  type PrepareDiscardFilesResponse,
  type RepoSnapshot,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import { redactCommandError } from '../components/toolbar/Activity.redact';
import type { ActivityController } from './activity-types';
import type { RepoOperationState } from './repo-operation-state.svelte';
import type { RepoSnapshotRescanResult } from './repo-snapshot-controller';
import { extractRecoveryDetailsFromError } from './sync-outcome';

/** M1.2 补偿刷新可核实结构化结果（绝不吞掉刷新失败） */
export interface M12RefreshOutcome {
  readonly ok: boolean;
  readonly staleSession?: boolean;
  readonly superseded?: boolean;
  readonly snapshot?: RepoSnapshot;
  readonly error?: CommandError;
}

/** 主壳当前活跃模态状态快照（用于最终写入口精准放行当前确认提交并拒绝无关背景写入，R2-P1-07） */
export interface ActiveWorkingCopyModalState {
  readonly anyModalOpen: boolean;
  readonly hunkDiscardDialogOpen: boolean;
  readonly fileDiscardDialogOpen: boolean;
  readonly otherModalOpen: boolean;
}

/** M1.2 工作副本写操作控制器依赖 */
export interface WorkingCopyM12OperationsDeps {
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
  readonly rescanRepoSnapshotWithStatus?: (
    repoId: string,
    options?: {
      skipRefsReload?: boolean;
      initiatedRefreshAttemptSeq?: number;
    },
  ) => Promise<RepoSnapshotRescanResult>;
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
  readonly sanitizeToolbarError?: (error: CommandError) => CommandError;
  /** 可选当前活跃模态状态查询（R2-P1-07） */
  readonly getActiveModalState?: () => ActiveWorkingCopyModalState;
}

/** 从 CommandError 中提取恢复需求（含 needsRecovery / rescanError / refreshFailed 与部分替换/回滚失败类不确定异常，R2-P1-05） */
function inspectM12ErrorRecovery(error: CommandError): {
  readonly needsRecovery: boolean;
  readonly writeSucceeded: boolean;
  readonly rescanError: string | null;
} {
  const base = extractRecoveryDetailsFromError(error);
  const hasRefreshFailed =
    error.details !== null &&
    typeof error.details === 'object' &&
    Reflect.get(error.details, 'refreshFailed') === true;
  const hasUncertainDetails =
    error.details !== null &&
    typeof error.details === 'object' &&
    (Reflect.get(error.details, 'uncertainOutcome') === true ||
      Reflect.get(error.details, 'rollbackFailed') === true);
  const hasUncertainIo =
    /SWAP_VERIFY_IO_ERROR|ROLLBACK_FAILED|REPLACE_PARTIAL_FAILURE|SWAP_CONCURRENT_TARGET_CHANGED/.test(
      error.message ?? '',
    ) ||
    /反向原子换回失败|原子交换已完成但读取校验发生|部分替换异常|已停止回滚并保留双方文件/.test(
      error.message ?? '',
    );
  return {
    needsRecovery:
      base.needsRecovery ||
      base.rescanError !== null ||
      hasRefreshFailed ||
      hasUncertainDetails ||
      hasUncertainIo,
    writeSucceeded: base.writeSucceeded,
    rescanError: base.rescanError,
  };
}

/** 创建主壳 M1.2 工作副本操作控制器 */
export function createWorkingCopyM12Operations(
  deps: WorkingCopyM12OperationsDeps,
) {
  const {
    activityController,
    repoOperationState,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    rescanRepoSnapshot,
    rescanRepoSnapshotWithStatus,
    syncStoresAfterSnapshotApplied,
  } = deps;
  const sanitizeError = deps.sanitizeToolbarError ?? redactCommandError;

  /** 将最新快照安全回写至 repoStore 与关联 Store（绑定会话与选择代次，防切仓污染） */
  function applySnapshotIfSameSession(
    targetRepoId: string,
    capturedGen: number,
    nextSnap: RepoSnapshot,
  ): boolean {
    const sameSession =
      isSameActiveRepoSession(targetRepoId, capturedGen) &&
      repoStore.applySnapshot(nextSnap, { generation: capturedGen });
    if (sameSession) {
      syncStoresAfterSnapshotApplied(nextSnap, false);
    }
    activityController.syncRepoSnapshot?.(nextSnap, { setActive: sameSession });
    return sameSession;
  }

  /** 最终写入口兜底校验：恢复锁生效时一律拒写；模态打开时仅放行用户正在确认的那次提交，拒绝无关背景写（R2-P1-07） */
  function assertM12WriteAllowed(
    targetRepoId: string,
    capturedGen: number,
    allowedModalKind: 'none' | 'hunk_discard' | 'file_discard',
  ): void {
    if (repoOperationState.isRepoNeedsRecovery(targetRepoId, capturedGen)) {
      const reason =
        repoOperationState.getRecoveryReason(targetRepoId, capturedGen) ??
        '当前仓库处于写后待恢复状态，请先刷新核对仓库状态后再执行写操作。';
      const recoveryBlockedErr: CommandError = {
        code: 'StaleState',
        message: reason,
        retryable: true,
        details: {
          needsRecovery: true,
          blockedByRecoveryLock: true,
        },
      };
      throw recoveryBlockedErr;
    }

    const modal = deps.getActiveModalState?.();
    if (!modal || !modal.anyModalOpen) {
      return;
    }
    const blockedByUnrelatedModal =
      allowedModalKind === 'hunk_discard'
        ? modal.fileDiscardDialogOpen || modal.otherModalOpen
        : allowedModalKind === 'file_discard'
          ? modal.hunkDiscardDialogOpen || modal.otherModalOpen
          : modal.anyModalOpen;
    if (blockedByUnrelatedModal) {
      const modalBlockedErr: CommandError = {
        code: 'InvalidInput',
        message: '当前有确认对话框或模态面板处于打开状态，已阻止无关背景写操作。',
        retryable: false,
        details: {
          blockedByModal: true,
        },
      };
      throw modalBlockedErr;
    }
  }

  /** 执行单个 Hunk 的 Stage / Unstage / Discard 局部写入 */
  async function applyHunk(request: ApplyHunkRequest): Promise<RepoSnapshot> {
    if (request.ignoreWhitespace) {
      const blockedError: CommandError = {
        code: 'InvalidInput',
        message:
          '忽略空白模式下禁止局部写入，请关闭「忽略空白」恢复原始 Diff 后操作。',
        retryable: false,
        details: { ignoreWhitespace: true },
      };
      throw blockedError;
    }

    const targetRepoId = request.repoId;
    const capturedGen = repoStore.selectionGeneration;
    assertM12WriteAllowed(
      targetRepoId,
      capturedGen,
      request.action === 'Discard' ? 'hunk_discard' : 'none',
    );
    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      targetRepoId,
      capturedGen,
    );
    const actionLabel =
      request.action === 'Stage'
        ? 'Stage Hunk'
        : request.action === 'Unstage'
          ? 'Unstage Hunk'
          : 'Discard Hunk';

    const task = activityController.startTask({
      operationId: request.operationId,
      repoId: targetRepoId,
      title: `${actionLabel} (${request.repoPath} #${request.hunkIndex + 1})`,
      operationType: `hunk_${request.action.toLowerCase()}`,
      cancellable: true,
      backendCancellable: true,
      onCancel: () =>
        invokeCancelBackendOperation(request.operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, request.operationId);
    try {
      const nextSnap = await repoApplyHunk(request);
      const applied = applySnapshotIfSameSession(
        targetRepoId,
        capturedGen,
        nextSnap,
      );
      if (applied) {
        repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
          scope: 'working_copy',
          generation: capturedGen,
          minLockSeq: initiatedLockSeq,
        });
      } else {
        deps.refreshUndoStateForSession?.(targetRepoId, capturedGen);
      }
      activityController.completeTask(task.taskId, {
        message: `${actionLabel} 完成 (state v${nextSnap.stateVersion})`,
      });
      return nextSnap;
    } catch (err) {
      const normalized = sanitizeError(normalizeCommandError(err));
      const recovery = inspectM12ErrorRecovery(normalized);
      if (recovery.needsRecovery) {
        // R6-P1-01：Hunk 写后恢复错误直接由主壳登记 requiresDiffConfirmation: true，
        // 独立持有 Diff 确认责任，不依赖 DiffViewer 当前是否仍挂载。
        repoOperationState.markRepoNeedsRecovery(
          targetRepoId,
          recovery.rescanError ?? normalized.message,
          {
            scope: 'working_copy',
            generation: capturedGen,
            requiresDiffConfirmation: true,
          },
        );
        activityController.failTask(task.taskId, normalized);
      } else if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null =
          normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 重扫失败不阻断取消终态收口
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
      repoOperationState.clearInFlightWriteOp(
        targetRepoId,
        request.operationId,
      );
    }
  }

  /** 只读准备文件 Discard 确认数据（第一步，不占用写锁） */
  async function prepareDiscardFiles(
    request: PrepareDiscardFilesRequest,
  ): Promise<PrepareDiscardFilesResponse> {
    try {
      return await repoPrepareDiscardFiles(request);
    } catch (err) {
      throw sanitizeError(normalizeCommandError(err));
    }
  }

  /** 确认执行文件 Discard 写入（第二步，回传 preparationToken 与绑定版本号） */
  async function discardFiles(
    request: DiscardFilesRequest,
  ): Promise<DiscardFilesResponse> {
    const targetRepoId = request.repoId;
    const capturedGen = repoStore.selectionGeneration;
    assertM12WriteAllowed(targetRepoId, capturedGen, 'file_discard');
    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      targetRepoId,
      capturedGen,
    );
    const task = activityController.startTask({
      operationId: request.operationId,
      repoId: targetRepoId,
      title: `Discard Local Changes (${request.paths.length} item${request.paths.length > 1 ? 's' : ''})`,
      operationType: 'discard_files',
      cancellable: true,
      backendCancellable: true,
      onCancel: () =>
        invokeCancelBackendOperation(request.operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, request.operationId);
    try {
      const response = await repoDiscardFiles(request);
      const hasRefreshFailure = response.refreshFailed === true;
      const hasPartial =
        response.partialFailure === true ||
        (response.pendingPaths && response.pendingPaths.length > 0);

      if (hasRefreshFailure) {
        // P1-W2B-07：写后重扫失败时登记按仓恢复阻断，恢复完成前禁止重复盲目提交
        repoOperationState.markRepoNeedsRecovery(
          targetRepoId,
          response.refreshError ?? '文件丢弃完成后写后重扫刷新失败，请刷新核对仓库状态。',
          { scope: 'working_copy', generation: capturedGen },
        );
      } else {
        const applied = applySnapshotIfSameSession(
          targetRepoId,
          capturedGen,
          response.snapshot,
        );
        if (applied && !hasPartial && response.cancelled !== true) {
          repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
            scope: 'working_copy',
            generation: capturedGen,
            minLockSeq: initiatedLockSeq,
          });
        }
        if (!applied) {
          deps.refreshUndoStateForSession?.(targetRepoId, capturedGen);
        }
      }

      if (response.cancelled === true) {
        activityController.markCancelled(task.taskId, {
          stateVersion: response.snapshot.stateVersion,
        });
      } else if (hasPartial) {
        const hasUncertain = (response.pendingPaths ?? []).some(
          (item) => item.reason === 'UncertainOutcome',
        );
        activityController.failTask(task.taskId, {
          code: 'IoError',
          message:
            response.errorMessage ??
            (hasUncertain
              ? '部分未追踪文件移入废纸篓结果不确定，请核对回收站位置与工作区状态。'
              : '部分文件丢弃未完成，请查看详情与废纸篓状态。'),
          retryable: false,
          details: {
            partialFailure: response.partialFailure === true,
            pendingCount: response.pendingPaths?.length ?? 0,
            uncertainOutcome: hasUncertain,
            needsRecovery: hasRefreshFailure,
            refreshFailed: hasRefreshFailure,
            refreshError: response.refreshError ?? null,
          },
        });
      } else if (hasRefreshFailure) {
        // P1-W2B-07：Activity 与菜单终态严格一致，绝不菜单告警而 Activity 记成功
        activityController.failTask(task.taskId, {
          code: 'IoError',
          message: `已丢弃本地更改，但写后刷新仓库状态失败：${response.refreshError ?? '未知刷新错误'}`,
          retryable: true,
          details: {
            needsRecovery: true,
            writeSucceeded: true,
            refreshFailed: true,
            refreshError: response.refreshError ?? null,
          },
        });
      } else {
        activityController.completeTask(task.taskId, {
          message: `已丢弃本地更改 (state v${response.snapshot.stateVersion})`,
        });
      }

      return response;
    } catch (err) {
      const normalized = sanitizeError(normalizeCommandError(err));
      const recovery = inspectM12ErrorRecovery(normalized);
      if (recovery.needsRecovery) {
        // R6-P1-01：Hunk 写后恢复错误直接由主壳登记 requiresDiffConfirmation: true，
        // 独立持有 Diff 确认责任，不依赖 DiffViewer 当前是否仍挂载。
        repoOperationState.markRepoNeedsRecovery(
          targetRepoId,
          recovery.rescanError ?? normalized.message,
          {
            scope: 'working_copy',
            generation: capturedGen,
            requiresDiffConfirmation: true,
          },
        );
        activityController.failTask(task.taskId, normalized);
      } else if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null =
          normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 重扫失败不阻断取消终态收口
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
      repoOperationState.clearInFlightWriteOp(
        targetRepoId,
        request.operationId,
      );
    }
  }

  /** 安全追加 `.gitignore` 规则 */
  async function appendGitignore(
    request: AppendGitignoreRequest,
  ): Promise<AppendGitignoreResponse> {
    const targetRepoId = request.repoId;
    const capturedGen = repoStore.selectionGeneration;
    assertM12WriteAllowed(targetRepoId, capturedGen, 'none');
    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      targetRepoId,
      capturedGen,
    );
    const task = activityController.startTask({
      operationId: request.operationId,
      repoId: targetRepoId,
      title: `Add to .gitignore (${request.expectedRule})`,
      operationType: 'append_gitignore',
      cancellable: true,
      backendCancellable: true,
      onCancel: () =>
        invokeCancelBackendOperation(request.operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, request.operationId);
    try {
      const response = await repoAppendGitignore(request);
      const applied = applySnapshotIfSameSession(
        targetRepoId,
        capturedGen,
        response.snapshot,
      );
      if (applied) {
        repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
          scope: 'working_copy',
          generation: capturedGen,
          minLockSeq: initiatedLockSeq,
        });
      }
      activityController.completeTask(task.taskId, {
        message: response.alreadyPresent
          ? `.gitignore 已包含规则 ${response.rule}`
          : `已追加 .gitignore 规则 ${response.rule} (state v${response.snapshot.stateVersion})`,
      });
      return response;
    } catch (err) {
      const normalized = sanitizeError(normalizeCommandError(err));
      const recovery = inspectM12ErrorRecovery(normalized);
      if (recovery.needsRecovery) {
        // R6-P1-01：Hunk 写后恢复错误直接由主壳登记 requiresDiffConfirmation: true，
        // 独立持有 Diff 确认责任，不依赖 DiffViewer 当前是否仍挂载。
        repoOperationState.markRepoNeedsRecovery(
          targetRepoId,
          recovery.rescanError ?? normalized.message,
          {
            scope: 'working_copy',
            generation: capturedGen,
            requiresDiffConfirmation: true,
          },
        );
        activityController.failTask(task.taskId, normalized);
      } else if (normalized.code === 'Cancelled') {
        activityController.markCancelled(task.taskId, {
          stateVersion: normalized.latestStateVersion ?? null,
        });
      } else {
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoOperationState.clearInFlightWriteOp(
        targetRepoId,
        request.operationId,
      );
    }
  }

  /**
   * 针对原始目标仓库与会话代次执行 M1.2 补偿刷新（P1-W2B-04 / P1-W2B-05 / P1-W2B-07）：
   * - 必须先校验仓库代次，绝不重新读取当前活动 B 仓作为 A 仓的刷新目标；
   * - 返回可核实结构化结果，绝不吞掉补偿刷新失败；
   * - 仅在同会话确认刷新并成功接纳快照后才清除按仓 `needsRecovery` 阻断。
   */
  async function refreshRepoForM12(context?: {
    readonly repoId?: string | null;
    readonly selectionGeneration?: number;
    readonly requiresDiffConfirmation?: boolean;
  }): Promise<M12RefreshOutcome> {
    const hasExplicitTarget =
      context !== undefined &&
      context.repoId !== undefined &&
      context.repoId !== null &&
      context.repoId.trim().length > 0;
    const targetRepoId = hasExplicitTarget
      ? context.repoId!
      : repoStore.activeRepoId;
    if (targetRepoId === null) {
      return { ok: false, staleSession: true };
    }
    const capturedGen =
      context?.selectionGeneration ?? repoStore.selectionGeneration;
    if (!isSameActiveRepoSession(targetRepoId, capturedGen)) {
      return { ok: false, staleSession: true };
    }

    const initiatedLockSeq =
      repoOperationState.getWorkingCopyRecoveryLockSeq(
        targetRepoId,
        capturedGen,
      );
    const initiatedRefreshAttemptSeq =
      repoOperationState.getRepoRefreshAttemptSeq(targetRepoId, capturedGen);
    const beforeRefreshSuccessSeq =
      repoOperationState.getRepoRefreshSuccessSeq(targetRepoId, capturedGen);
    const needsDiffConfirm = context?.requiresDiffConfirmation === true;

    /**
     * 异步补偿刷新返回后统一复核最新刷新尝试代次与有效恢复代次（R9-P1-01）：
     * - 若已有更新的手动刷新尝试在途或已取代它（`initiatedRefreshAttemptSeq < latestRefreshAttemptSeq`），
     *   或等待期间建立了更新的工作副本恢复锁（`initiatedLockSeq < currentLockSeq`），
     *   保留已接纳的仓库快照，但绝不推进有效恢复代次、绝不清除恢复锁、绝不返回 `ok: true`；
     * - 收敛 `recordRepoRefreshAccepted()` 与 `clearRepoNeedsRecovery()` 的重复清锁职责，
     *   仅在 `recordRepoRefreshAccepted()` 确已推进有效恢复代次且透传 `confirmedRefreshAttemptSeq` 时确认恢复。
     */
    const finalizeAcceptedRefresh = (
      nextSnap: RepoSnapshot,
    ): M12RefreshOutcome => {
      const latestRefreshAttemptSeq =
        repoOperationState.getRepoRefreshAttemptSeq(targetRepoId, capturedGen);
      const currentLockSeq =
        repoOperationState.getWorkingCopyRecoveryLockSeq(
          targetRepoId,
          capturedGen,
        );
      if (
        initiatedRefreshAttemptSeq < latestRefreshAttemptSeq ||
        initiatedLockSeq < currentLockSeq
      ) {
        return {
          ok: false,
          superseded: true,
          snapshot: nextSnap,
          error: {
            code: 'StaleState',
            message:
              '已有更新的手动刷新尝试在途或已取代本次自动补偿，保持恢复锁生效，请等待最新刷新完成。',
            retryable: true,
            details: { supersededByNewerRefresh: true },
          },
        };
      }

      let confirmedRefreshSuccessSeq =
        repoOperationState.getRepoRefreshSuccessSeq(targetRepoId, capturedGen);
      if (confirmedRefreshSuccessSeq <= beforeRefreshSuccessSeq) {
        confirmedRefreshSuccessSeq =
          repoOperationState.recordRepoRefreshAccepted(
            targetRepoId,
            capturedGen,
            {
              minLockSeq: initiatedLockSeq,
              minRefreshAttemptSeq: initiatedRefreshAttemptSeq,
            },
          );
      }
      if (confirmedRefreshSuccessSeq <= beforeRefreshSuccessSeq) {
        return {
          ok: false,
          superseded: true,
          snapshot: nextSnap,
          error: {
            code: 'StaleState',
            message:
              '补偿刷新未获准推进当前会话的有效恢复代次，保持恢复锁生效，请等待最新刷新完成或手动刷新。',
            retryable: true,
            details: { supersededByNewerRefresh: true },
          },
        };
      }

      if (
        repoOperationState.isRepoNeedsRecovery(targetRepoId, capturedGen) &&
        !repoOperationState.isWorkingCopyDiffConfirmationRequired(
          targetRepoId,
          capturedGen,
        )
      ) {
        repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
          scope: 'working_copy',
          generation: capturedGen,
          minLockSeq: initiatedLockSeq,
          confirmedRefreshSeq: confirmedRefreshSuccessSeq,
          confirmedRefreshAttemptSeq: initiatedRefreshAttemptSeq,
        });
      }
      return { ok: true, snapshot: nextSnap };
    };

    try {
      if (rescanRepoSnapshotWithStatus) {
        const res = await rescanRepoSnapshotWithStatus(targetRepoId, {
          initiatedRefreshAttemptSeq,
        });
        if (
          res.staleSession ||
          !isSameActiveRepoSession(targetRepoId, capturedGen)
        ) {
          return { ok: false, staleSession: true };
        }
        if (!res.applied) {
          const latestRefreshAttemptSeq =
            repoOperationState.getRepoRefreshAttemptSeq(
              targetRepoId,
              capturedGen,
            );
          const supersededByNewerRefresh =
            initiatedRefreshAttemptSeq < latestRefreshAttemptSeq;
          if (supersededByNewerRefresh) {
            return {
              ok: false,
              superseded: true,
              snapshot: res.snapshot,
              error: {
                code: 'StaleState',
                message:
                  '已有更新的手动刷新尝试在途或已取代本次自动补偿，保持恢复锁生效，请等待最新刷新完成。',
                retryable: true,
                details: { supersededByNewerRefresh: true },
              },
            };
          }
          const notAppliedMsg =
            '补偿刷新返回的快照未被当前会话接纳，请手动刷新核对仓库状态。';
          if (needsDiffConfirm) {
            repoOperationState.markRepoNeedsRecovery(
              targetRepoId,
              notAppliedMsg,
              {
                scope: 'working_copy',
                generation: capturedGen,
                requiresDiffConfirmation: true,
              },
            );
          }
          return {
            ok: false,
            snapshot: res.snapshot,
            error: {
              code: 'StaleState',
              message: notAppliedMsg,
              retryable: true,
              details: null,
            },
          };
        }
        return finalizeAcceptedRefresh(res.snapshot);
      }

      const refreshed = await rescanRepoSnapshot(targetRepoId);
      if (!isSameActiveRepoSession(targetRepoId, capturedGen)) {
        return { ok: false, staleSession: true };
      }
      return finalizeAcceptedRefresh(refreshed);
    } catch (err) {
      const normalized = sanitizeError(normalizeCommandError(err));
      if (!isSameActiveRepoSession(targetRepoId, capturedGen)) {
        return { ok: false, staleSession: true, error: normalized };
      }
      const latestRefreshAttemptSeq =
        repoOperationState.getRepoRefreshAttemptSeq(targetRepoId, capturedGen);
      if (
        initiatedRefreshAttemptSeq < latestRefreshAttemptSeq &&
        repoOperationState.isRepoNeedsRecovery(targetRepoId, capturedGen) &&
        (!needsDiffConfirm ||
          repoOperationState.isWorkingCopyDiffConfirmationRequired(
            targetRepoId,
            capturedGen,
          ))
      ) {
        return { ok: false, superseded: true, error: normalized };
      }
      repoOperationState.markRepoNeedsRecovery(targetRepoId, normalized.message, {
        scope: 'working_copy',
        generation: capturedGen,
        requiresDiffConfirmation: needsDiffConfirm,
      });
      return { ok: false, error: normalized };
    }
  }

  /** 兼容别名：刷新当前活动仓库（委托给带代次校验与可核实结果的 refreshRepoForM12） */
  async function refreshActiveRepoForM12(context?: {
    readonly repoId?: string | null;
    readonly selectionGeneration?: number;
    readonly requiresDiffConfirmation?: boolean;
  }): Promise<M12RefreshOutcome> {
    return await refreshRepoForM12(context);
  }

  return {
    applyHunk,
    prepareDiscardFiles,
    discardFiles,
    appendGitignore,
    refreshRepoForM12,
    refreshActiveRepoForM12,
  };
}
