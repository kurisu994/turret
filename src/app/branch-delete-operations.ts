import { repoStore } from '$stores/repo.svelte';
import {
  normalizeCommandError,
  repoBranchDelete,
  type BranchOperationResponse,
  type CommandError,
} from '$lib/ipc';
import { generateUniqueOperationId } from './operation-id';
import { isBranchTargetOidChangedError } from './branch-input';
import {
  buildBranchCancelledNotice,
  classifyBranchCommandError,
  tagBranchCommandErrorFeedback,
} from './branch-operation-feedback';
import type { BranchOperationDeps } from './branch-operation-support';
import {
  createBranchOperationSupport,
  emitBranchNotice,
} from './branch-operation-support';

function nextOperationId(prefix: string): string {
  return generateUniqueOperationId(prefix);
}

/** 创建删除本地分支操作控制器（C-R1-P0-02 / P1-02 / P1-04） */
export function createBranchDeleteOperations(deps: BranchOperationDeps) {
  const {
    activityController,
    sanitizeToolbarError,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    applyTransactionalRepoAndRefs,
    loadRefsForActiveRepo,
    rescanRepoSnapshot,
    repoOperationState,
  } = deps;
  const support = createBranchOperationSupport(deps);

  /**
   * 执行删除本地分支（C-R1-P0-02 & C-R1-P1-02 & C-R1-P1-04）：
   * - 传递冻结的完整本地引用名 `fullRefName`（`refs/heads/...`）与确认目标提交 `expectedOid`；
   * - 若后端返回 `StaleState`（尤其是 `branch_target_oid_changed` / `requiresReconfirmation`），
   *   触发刷新并要求用户重新确认，绝不自动重试。
   */
  async function executeDeleteBranch(params: {
    fullRefName: string;
    shortName: string;
    expectedOid: string | null;
    force: boolean;
  }): Promise<BranchOperationResponse | null> {
    const snap = repoStore.snapshot;
    if (!snap) {
      return null;
    }
    if (support.guardBranchRecoveryBlocked(snap.repoId)) {
      throw {
        code: 'StaleState',
        message:
          repoOperationState.getRecoveryReason(snap.repoId) ??
          '分支写入已成功，但后续状态刷新失败，请先刷新恢复后再继续操作。',
        retryable: true,
        details: { needsRecovery: true },
      } satisfies CommandError;
    }
    if (repoOperationState.isRepoBusyNow(snap.repoId) || deps.isAnyOperationBusy()) {
      return null;
    }
    const { fullRefName, shortName, expectedOid, force } = params;
    if (
      snap.headKind === 'Normal' &&
      snap.headBranch !== null &&
      (snap.headBranch === shortName ||
        `refs/heads/${snap.headBranch}` === fullRefName)
    ) {
      throw {
        code: 'InvalidInput',
        message: '无法删除当前检出的分支（HEAD），请先切换到其他分支。',
        retryable: false,
        details: { branch: fullRefName },
      } satisfies CommandError;
    }

    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      targetRepoId,
      capturedGen,
    );
    const operationId = nextOperationId('branch-delete');
    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: force ? `Force Delete Branch ${shortName}` : `Delete Branch ${shortName}`,
      operationType: 'branch_delete',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightBranchOp(targetRepoId, operationId);
    try {
      const response = await repoBranchDelete({
        repoId: targetRepoId,
        name: fullRefName,
        expectedOid: expectedOid || null,
        force,
        operationId,
        expectedStateVersion: snap.stateVersion,
      });

      const applied = applyTransactionalRepoAndRefs({
        targetRepoId,
        capturedGen,
        snapshot: response.snapshot,
        refs: response.refs,
        invalidateHistory: true,
        initiatedLockSeq,
      });
      if (!applied.snapshotApplied) {
        deps.refreshUndoStateForSession?.(targetRepoId, capturedGen);
      }
      if (applied.snapshotApplied && isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.clearErrorForSource(targetRepoId, 'branch_delete');
        if (
          deps.getHistoryRefName() === fullRefName ||
          deps.getHistoryRefName() === `refs/heads/${shortName}`
        ) {
          deps.setHistoryRefName(null);
          deps.clearSelectedCommitOid();
        }
        emitBranchNotice(deps, {
          level: 'success',
          category: 'success',
          title: force ? '强制删除分支完成' : '安全删除分支完成',
          message: force
            ? `已强制删除本地分支 ${shortName}（-D，state v${response.snapshot.stateVersion}）。`
            : `已安全删除本地分支 ${shortName}（-d，state v${response.snapshot.stateVersion}）。`,
          nextStep: null,
        });
      }
      activityController.completeTask(task.taskId, {
        message: `分支 ${shortName} 已删除 (state v${response.snapshot.stateVersion})`,
      });
      return response;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (
        await support.handleBranchWritePartialOutcomeError({
          targetRepoId,
          capturedGen,
          taskId: task.taskId,
          actionLabel: `删除分支 ${shortName}：`,
          error: normalized,
        })
      ) {
        return null;
      }
      if (normalized.code === 'Cancelled') {
        let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            const rescanned = await rescanRepoSnapshot(targetRepoId);
            rescannedVersion = rescanned.stateVersion;
          } catch {
            // 忽略取消重扫异常
          }
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
            emitBranchNotice(
              deps,
              buildBranchCancelledNotice({
                actionLabel: `删除分支 ${shortName}`,
                stateVersion: rescannedVersion,
              }),
            );
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
        return null;
      }
      const rescannedOnDeleteFail = await support.ensureFailedWriteRecoveryState({
        targetRepoId,
        capturedGen,
        actionLabel: `删除分支 ${shortName}：`,
        error: normalized,
      });
      const oidChanged = isBranchTargetOidChangedError(normalized);
      const surfacedError: CommandError = oidChanged
        ? {
            ...normalized,
            message: `${normalized.message}（分支指向的提交已变化，已刷新仓库状态，请核对最新提交后重新确认删除，绝不自动重试。）`,
          }
        : normalized;
      tagBranchCommandErrorFeedback(
        surfacedError,
        classifyBranchCommandError(
          'delete',
          surfacedError,
          undefined,
          rescannedOnDeleteFail,
        ),
      );
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(surfacedError, {
          repoId: targetRepoId,
          source: 'branch_delete',
        });
        emitBranchNotice(
          deps,
          classifyBranchCommandError(
            'delete',
            surfacedError,
            `删除分支 ${shortName}`,
            rescannedOnDeleteFail,
          ),
        );
        if (normalized.code === 'StaleState') {
          void rescanRepoSnapshot(targetRepoId).catch(() => {});
          void loadRefsForActiveRepo(targetRepoId, capturedGen, {
            invalidateHistoryOnRefChange: true,
          });
        }
      }
      activityController.failTask(task.taskId, surfacedError);
      throw surfacedError;
    } finally {
      repoOperationState.clearInFlightBranchOp(targetRepoId, operationId);
    }
  }


  return { executeDeleteBranch };
}
