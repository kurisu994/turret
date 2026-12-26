import {
  repoMergeBranch,
  repoRebaseBranch,
  normalizeCommandError,
  type CommandError,
  type RepoSnapshot,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import { generateUniqueOperationId } from './operation-id';
import { formatHeadIdentityLabel } from './branch-dialog-summary';
import {
  buildBranchCancelledNotice,
  classifyBranchCommandError,
  classifyMergeOutcome,
  classifyRebaseOutcome,
  formatShellNoticePlainText,
  resolveLatestRefTargetOid,
} from './branch-operation-feedback';
import { isRecoverableConflictError } from '../components/toolbar/Activity.taskModel';
import { isBranchConflictError } from './sync-outcome';
import type { BranchOperationDeps } from './branch-operation-support';
import {
  createBranchOperationSupport,
  emitBranchNotice,
} from './branch-operation-support';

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
    sourceTargetOid?: string | null;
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
    const beforeHeadOid = snap.headOid;
    const targetHeadLabel = formatHeadIdentityLabel({
      headBranch: snap.headBranch,
      headKind: snap.headKind,
      headOid: snap.headOid,
    }).code;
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
      const sameSessionAfterApply =
        applied.snapshotApplied &&
        isSameActiveRepoSession(targetRepoId, capturedGen);
      activityController.syncRepoSnapshot?.(response.snapshot, {
        setActive: sameSessionAfterApply,
      });

      // P2-3：优先从写后最新 response.refs 解析源引用实际 targetOid，未命中再回退到旧 sourceTargetOid
      const latestSourceTargetOid = isMerge
        ? resolveLatestRefTargetOid(
            response.refs,
            params.refArg,
            params.sourceTargetOid ?? null,
          )
        : null;

      const outcome = isMerge
        ? classifyMergeOutcome({
            sourceDisplayRef: params.displayRef,
            targetHeadLabel,
            beforeHeadOid,
            sourceTargetOid: latestSourceTargetOid,
            noFastForward: params.noFastForward === true,
            afterSnapshot: response.snapshot,
          })
        : classifyRebaseOutcome({
            ontoDisplayRef: params.displayRef,
            targetHeadLabel,
            beforeHeadOid,
            afterSnapshot: response.snapshot,
          });

      // 形态 A：响应返回 Ok(BranchOperationResponse) 但快照已处于冲突或 Merging/Rebasing 状态 -> 绝不报为成功，记为可恢复冲突态而非红色失败
      if (outcome.resultKind === 'conflict') {
        const conflictCount = Math.max(
          response.snapshot.conflictCount,
          response.snapshot.conflictedPaths.length,
        );
        if (applied.snapshotApplied && isSameActiveRepoSession(targetRepoId, capturedGen)) {
          switchToWorkingCopyView();
          emitBranchNotice(deps, outcome.notice);
        }
        activityController.markConflict(task.taskId, {
          code: 'RepoConflict',
          message: formatShellNoticePlainText(outcome.notice),
          retryable: false,
          details: {
            reason: isMerge ? 'merge_conflict' : 'rebase_conflict',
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
        emitBranchNotice(deps, outcome.notice);
      }
      activityController.completeTask(task.taskId, {
        message: outcome.activityMessage,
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
            activityController.syncRepoSnapshot?.(rescanned, {
              setActive: isSameActiveRepoSession(targetRepoId, capturedGen),
            });
          } catch {
            // 忽略取消重扫异常
          }
          // C-R1-P1-09：await 恢复后再次校验仓库与代次
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
            emitBranchNotice(
              deps,
              buildBranchCancelledNotice({
                actionLabel,
                stateVersion: rescannedVersion,
              }),
            );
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
            activityController.syncRepoSnapshot?.(rescannedSnap, {
              setActive: isSameActiveRepoSession(targetRepoId, capturedGen),
            });
          } catch {
            // 重扫失败时保持 rescannedSnap 为 null，由错误自身证据决定是否进入冲突态
          }
          // C-R1-P1-09：await rescanRepoSnapshot 恢复后必须重新校验仓库与代次，切仓后迟到结果绝不切换新仓视图或写通知
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
          }
        }

        // 严格分开裁决「明确保护性拒绝」「真实可恢复冲突」「普通失败」：
        // - 保护性拒绝（脏工作区覆盖 / ignored_protection_output_paths_unverifiable 等）绝不进入冲突态；
        // - 缺少重扫快照时要求错误自身携带明确冲突证据；
        // - 合并提交被拒且快照冲突文件为 0（即便处于 Merging）时不得标为冲突待解决。
        const enteredConflictState = isRecoverableConflictError(
          conflictErr,
          rescannedSnap,
        );

        if (enteredConflictState) {
          activityController.markConflict(task.taskId, conflictErr);
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            switchToWorkingCopyView();
            const count = rescannedSnap
              ? Math.max(
                  rescannedSnap.conflictCount,
                  rescannedSnap.conflictedPaths.length,
                )
              : 0;
            emitBranchNotice(deps, {
              level: 'warning',
              category: 'conflict',
              title: isMerge
                ? '合并存在冲突，已进入合并恢复流程'
                : '变基存在冲突，已进入变基恢复流程',
              message:
                count > 0
                  ? `${actionLabel} 检测到 ${count} 处冲突，已切回 Working Copy 并交由状态横幅接管。`
                  : `${actionLabel} 发生冲突，已切回 Working Copy 并交由状态横幅接管。`,
              nextStep: isMerge
                ? '请在状态横幅中用外部编辑器解决冲突并在工作区暂存，全部暂存后点击 Continue，或随时点击 Abort 安全中止。'
                : '请在状态横幅中解决冲突并暂存后点击 Continue；如需跳过当前提交可点击 Skip，或随时点击 Abort 安全中止。',
              errorCode: 'RepoConflict',
            });
          }
          return { ok: false, conflictTakeover: true };
        }

        activityController.failTask(task.taskId, conflictErr);

        // 脏工作区会被覆盖：原字节已完整保留，未进入冲突态，留在本对话框与提示区反馈
        if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
          repoStore.setError(conflictErr, {
            repoId: targetRepoId,
            source: isMerge ? 'branch_merge' : 'branch_rebase',
          });
          emitBranchNotice(
            deps,
            classifyBranchCommandError(params.mode, conflictErr, actionLabel),
          );
        }
        throw conflictErr;
      }

      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(normalized, {
          repoId: targetRepoId,
          source: isMerge ? 'branch_merge' : 'branch_rebase',
        });
        emitBranchNotice(
          deps,
          classifyBranchCommandError(params.mode, normalized, actionLabel),
        );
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
