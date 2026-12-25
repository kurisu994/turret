import {
  repoMergeBranch,
  repoRebaseBranch,
  normalizeCommandError,
  type CommandError,
  type RepoSnapshot,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import { generateUniqueOperationId } from './operation-id';
import {
  isBranchConflictError,
  isLocalChangesOverwrittenConflict,
  isSnapshotInConflictOrOperation,
} from './sync-outcome';
import type { BranchOperationDeps } from './branch-operation-support';
import { createBranchOperationSupport } from './branch-operation-support';

function nextOperationId(prefix: string): string {
  return generateUniqueOperationId(prefix);
}

/** 创建 Merge / Rebase 冲突接管控制器（C-R1-P1-02 / P1-04 / P1-09） */
export function createBranchMergeOperations(deps: BranchOperationDeps) {
  const {
    activityController,
    sanitizeToolbarError,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    applyTransactionalRepoAndRefs,
    loadRefsForActiveRepo,
    rescanRepoSnapshot,
    switchToWorkingCopyView,
    repoOperationState,
  } = deps;
  const support = createBranchOperationSupport(deps);

  /**
   * 统一处理 Merge / Rebase 冲突接管（C-R1-P1-02 / P1-04 / P1-09）：
   * - 统一传递完整引用（`refs/heads/...`、`refs/remotes/...`、`refs/tags/...`）；
   * - 在每一次 `await` 恢复后重验 `isSameActiveRepoSession(targetRepoId, capturedGen)`，切仓后迟到结果绝不切换新仓视图或写入通知；
   * - 同时覆盖后端标准 `Err(AppErrorCode::RepoConflict)` 与防御性 `Ok(response)` 冲突快照。
   */
  async function executeMergeOrRebaseBranch(params: {
    mode: 'merge' | 'rebase';
    refArg: string;
    displayRef: string;
    noFastForward?: boolean;
  }): Promise<{ ok: boolean; conflictTakeover: boolean; partialHandled?: boolean }> {
    const snap = repoStore.snapshot;
    if (!snap) {
      return { ok: false, conflictTakeover: false };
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
      return { ok: false, conflictTakeover: false };
    }
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const isMerge = params.mode === 'merge';
    const operationId = nextOperationId(isMerge ? 'branch-merge' : 'branch-rebase');
    const actionLabel = isMerge
      ? `合并分支 ${params.displayRef}`
      : `将当前分支变基至 ${params.displayRef}`;

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: isMerge
        ? `Merge ${params.displayRef}`
        : `Rebase onto ${params.displayRef}`,
      operationType: isMerge ? 'branch_merge' : 'branch_rebase',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: true,
    });

    repoOperationState.setInFlightBranchOp(targetRepoId, operationId);
    try {
      const response = isMerge
        ? await repoMergeBranch({
            repoId: targetRepoId,
            sourceRef: params.refArg,
            noFastForward: params.noFastForward === true,
            operationId,
            expectedStateVersion: snap.stateVersion,
          })
        : await repoRebaseBranch({
            repoId: targetRepoId,
            ontoRef: params.refArg,
            operationId,
            expectedStateVersion: snap.stateVersion,
          });

      const applied = applyTransactionalRepoAndRefs({
        targetRepoId,
        capturedGen,
        snapshot: response.snapshot,
        refs: response.refs,
        invalidateHistory: true,
      });

      // 形态 A：响应返回 Ok(BranchOperationResponse) 但快照已处于冲突或 Merging/Rebasing 状态 -> 绝不报为成功
      if (isSnapshotInConflictOrOperation(response.snapshot)) {
        const conflictCount = Math.max(
          response.snapshot.conflictCount,
          response.snapshot.conflictedPaths.length,
        );
        const conflictNotice =
          conflictCount > 0
            ? `${actionLabel} 检测到 ${conflictCount} 处冲突，已切回 Working Copy 并交由状态横幅接管，请解决冲突后继续或中止。`
            : `${actionLabel} 进入 ${response.snapshot.operationKind} 冲突/中断状态，已切回 Working Copy 并交由状态横幅接管。`;
        if (applied.snapshotApplied && isSameActiveRepoSession(targetRepoId, capturedGen)) {
          switchToWorkingCopyView();
          deps.setNotice(conflictNotice);
        }
        activityController.failTask(task.taskId, {
          code: 'RepoConflict',
          message: conflictNotice,
          retryable: false,
          details: {
            operationKind: response.snapshot.operationKind,
            conflictCount,
            conflictedPaths: response.snapshot.conflictedPaths,
          },
        });
        return { ok: false, conflictTakeover: true };
      }

      if (applied.snapshotApplied && isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.clearErrorForSource(
          targetRepoId,
          isMerge ? 'branch_merge' : 'branch_rebase',
        );
        repoOperationState.setRepoNonFastForwardState(targetRepoId, false);
        deps.setNotice(`${actionLabel} 完成 (state v${response.snapshot.stateVersion})。`);
      }
      activityController.completeTask(task.taskId, {
        message: `${actionLabel} 完成 (state v${response.snapshot.stateVersion})`,
      });
      return { ok: true, conflictTakeover: false };
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (
        await support.handleBranchWritePartialOutcomeError({
          targetRepoId,
          capturedGen,
          taskId: task.taskId,
          actionLabel: `${actionLabel}：`,
          error: normalized,
        })
      ) {
        return { ok: false, conflictTakeover: false, partialHandled: true };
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
          // C-R1-P1-09：await 恢复后再次校验仓库与代次
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
            deps.setNotice(`${actionLabel} 已取消。`);
          }
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: rescannedVersion,
        });
        return { ok: false, conflictTakeover: false };
      }

      // 形态 B：后端返回 Err(AppError) 且 code === 'RepoConflict'（或兼容 'Conflict'）-> 绝不报为成功，刷新最新快照并按冲突态接管
      if (isBranchConflictError(err, normalized)) {
        const conflictErr: CommandError =
          normalized.code === 'RepoConflict'
            ? normalized
            : {
                ...normalized,
                code: 'RepoConflict',
              };
        let rescannedSnap: RepoSnapshot | null = null;
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          try {
            rescannedSnap = await rescanRepoSnapshot(targetRepoId);
          } catch {
            // 重扫失败时仍继续呈现冲突提示
          }
          // C-R1-P1-09：await rescanRepoSnapshot 恢复后必须重新校验仓库与代次，切仓后迟到结果绝不切换新仓视图或写通知
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
          }
        }

        const enteredConflictState =
          !isLocalChangesOverwrittenConflict(conflictErr) &&
          (rescannedSnap === null ||
            isSnapshotInConflictOrOperation(rescannedSnap));

        activityController.failTask(task.taskId, conflictErr);

        if (enteredConflictState) {
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            switchToWorkingCopyView();
            const count = rescannedSnap
              ? Math.max(
                  rescannedSnap.conflictCount,
                  rescannedSnap.conflictedPaths.length,
                )
              : 0;
            deps.setNotice(
              count > 0
                ? `${actionLabel} 检测到 ${count} 处冲突，已切回 Working Copy 并交由状态横幅接管，请解决冲突后继续或中止。`
                : `${actionLabel} 发生冲突，已切回 Working Copy 并交由状态横幅接管。`,
            );
          }
          return { ok: false, conflictTakeover: true };
        }

        // 脏工作区会被覆盖：原字节已完整保留，未进入冲突态，留在本对话框与提示区反馈
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          repoStore.setError(conflictErr, {
            repoId: targetRepoId,
            source: isMerge ? 'branch_merge' : 'branch_rebase',
          });
          deps.setNotice(`无法${actionLabel}：工作区存在会被覆盖的未提交改动，已中止操作并完整保留原有改动。`);
        }
        throw conflictErr;
      }

      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(normalized, {
          repoId: targetRepoId,
          source: isMerge ? 'branch_merge' : 'branch_rebase',
        });
        if (normalized.code === 'StaleState') {
          void rescanRepoSnapshot(targetRepoId).catch(() => {});
          void loadRefsForActiveRepo(targetRepoId, capturedGen, {
            invalidateHistoryOnRefChange: false,
          });
        }
      }
      activityController.failTask(task.taskId, normalized);
      throw normalized;
    } finally {
      repoOperationState.clearInFlightBranchOp(targetRepoId, operationId);
    }
  }


  return { executeMergeOrRebaseBranch };
}
