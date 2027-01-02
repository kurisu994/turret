import {
  repoBranchCreate,
  repoBranchRename,
  repoCheckoutRef,
  normalizeCommandError,
  type BranchOperationResponse,
  type CommandError,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import { generateUniqueOperationId } from './operation-id';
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

interface BranchCreateTriggerPayload {
  repoId: string;
  name: string;
  startPoint: string | null;
  checkoutAfterCreate: boolean;
  trackUpstream?: boolean;
}

function nextOperationId(prefix: string): string {
  return generateUniqueOperationId(prefix);
}

/** 创建分支写操作控制器（Create / Checkout / Rename，显式依赖协作） */
export function createBranchWriteOperations(deps: BranchOperationDeps) {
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

  /** 执行新建分支（接入 repoBranchCreate，事务回写快照与引用树，支持 P1-04 部分成功与 P1-09 按仓隔离） */
  async function executeCreateBranch(
    payload: BranchCreateTriggerPayload,
  ): Promise<BranchOperationResponse | null> {
    const snap = repoStore.snapshot;
    if (!snap || snap.repoId !== payload.repoId) {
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
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      targetRepoId,
      capturedGen,
    );
    const operationId = nextOperationId('branch-create');
    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `Create Branch ${payload.name}`,
      operationType: 'branch_create',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightBranchOp(targetRepoId, operationId);
    try {
      const trackUpstream = payload.trackUpstream === true;
      const response = await repoBranchCreate({
        repoId: targetRepoId,
        name: payload.name,
        startPoint: payload.startPoint,
        checkoutAfterCreate: payload.checkoutAfterCreate,
        ...(trackUpstream ? { trackUpstream: true } : {}),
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
        // P2-06：仅清理当前仓库同源的旧 branch_create 错误横幅，不误清其他并发操作或跨仓错误
        repoStore.clearErrorForSource(targetRepoId, 'branch_create');
        if (payload.checkoutAfterCreate) {
          repoOperationState.setRepoNonFastForwardState(targetRepoId, false);
        }
        const kindLabel = trackUpstream ? '本地跟踪分支' : '分支';
        emitBranchNotice(deps, {
          level: 'success',
          category: 'success',
          title: payload.checkoutAfterCreate ? '创建并检出分支完成' : '创建分支完成',
          message: payload.checkoutAfterCreate
            ? `已创建并检出${kindLabel} ${payload.name} (state v${response.snapshot.stateVersion})。`
            : `已创建${kindLabel} ${payload.name} (state v${response.snapshot.stateVersion})。`,
          nextStep: null,
        });
      }
      activityController.completeTask(task.taskId, {
        message: `分支 ${payload.name} 创建完成 (state v${response.snapshot.stateVersion})`,
      });
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        deps.clearBranchDefaultStartPoint();
      }
      return response;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (
        await support.handleBranchWritePartialOutcomeError({
          targetRepoId,
          capturedGen,
          taskId: task.taskId,
          actionLabel: `创建分支 ${payload.name}：`,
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
                actionLabel: `创建分支 ${payload.name}`,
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
      const rescannedOnCreateFail = await support.ensureFailedWriteRecoveryState({
        targetRepoId,
        capturedGen,
        actionLabel: `创建分支 ${payload.name}：`,
        error: normalized,
      });
      tagBranchCommandErrorFeedback(
        normalized,
        classifyBranchCommandError(
          'create',
          normalized,
          undefined,
          rescannedOnCreateFail,
        ),
      );
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(normalized, {
          repoId: targetRepoId,
          source: 'branch_create',
        });
        emitBranchNotice(
          deps,
          classifyBranchCommandError(
            'create',
            normalized,
            `创建分支 ${payload.name}`,
            rescannedOnCreateFail,
          ),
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


  /** 执行显式检出引用（严格携带完整引用与 intent: 'Checkout'，标签检出绑定确认时最终解引用的 expectedTargetOid，绝不自动强制丢弃脏工作区改动） */
  async function executeCheckoutRef(
    targetRef: string,
    options?: { rethrowError?: boolean; expectedTargetOid?: string | null },
  ): Promise<BranchOperationResponse | null> {
    const snap = repoStore.snapshot;
    const normalizedRef = targetRef.trim();
    if (!snap || normalizedRef.length === 0) {
      return null;
    }
    if (support.guardBranchRecoveryBlocked(snap.repoId)) {
      if (options?.rethrowError === true) {
        throw {
          code: 'StaleState',
          message:
            repoOperationState.getRecoveryReason(snap.repoId) ??
            '分支写入已成功，但后续状态刷新失败，请先刷新恢复后再继续操作。',
          retryable: true,
          details: { needsRecovery: true },
        } satisfies CommandError;
      }
      return null;
    }
    if (repoOperationState.isRepoBusyNow(snap.repoId) || deps.isAnyOperationBusy()) {
      return null;
    }
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      targetRepoId,
      capturedGen,
    );
    const operationId = nextOperationId('branch-checkout');
    const displayRef = normalizedRef.startsWith('refs/heads/')
      ? normalizedRef.slice('refs/heads/'.length)
      : normalizedRef.startsWith('refs/remotes/')
        ? normalizedRef.slice('refs/remotes/'.length)
        : normalizedRef.startsWith('refs/tags/')
          ? normalizedRef.slice('refs/tags/'.length)
          : normalizedRef;

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `Checkout ${displayRef}`,
      operationType: 'branch_checkout',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightBranchOp(targetRepoId, operationId);
    try {
      const normalizedExpectedTargetOid =
        typeof options?.expectedTargetOid === 'string' &&
        options.expectedTargetOid.trim().length > 0
          ? options.expectedTargetOid.trim()
          : undefined;
      const response = await repoCheckoutRef({
        repoId: targetRepoId,
        targetRef: normalizedRef,
        intent: 'Checkout',
        operationId,
        expectedStateVersion: snap.stateVersion,
        ...(normalizedExpectedTargetOid !== undefined
          ? { expectedTargetOid: normalizedExpectedTargetOid }
          : {}),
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
      const sameSessionAfterApply =
        applied.snapshotApplied &&
        isSameActiveRepoSession(targetRepoId, capturedGen);
      activityController.syncRepoSnapshot?.(response.snapshot, {
        setActive: sameSessionAfterApply,
      });
      if (sameSessionAfterApply) {
        repoStore.clearErrorForSource(targetRepoId, 'branch_checkout');
        repoOperationState.setRepoNonFastForwardState(targetRepoId, false);
        const enteredDetached = response.snapshot.headKind === 'Detached';
        emitBranchNotice(deps, {
          level: 'success',
          category: 'success',
          title: enteredDetached ? '已检出（进入分离头）' : '检出完成',
          message: enteredDetached
            ? `已检出 ${displayRef} 并进入分离头状态 (state v${response.snapshot.stateVersion})。`
            : `已检出 ${displayRef} (state v${response.snapshot.stateVersion})。`,
          nextStep: enteredDetached
            ? '如需在该提交上继续开发并保留新提交，可点击状态横幅「在此创建分支」。'
            : null,
        });
      }
      activityController.completeTask(task.taskId, {
        message: `检出 ${displayRef} 完成 (state v${response.snapshot.stateVersion})`,
      });
      return response;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (
        await support.handleBranchWritePartialOutcomeError({
          targetRepoId,
          capturedGen,
          taskId: task.taskId,
          actionLabel: `检出 ${displayRef}：`,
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
            // 忽略重扫异常
          }
          if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
            void loadRefsForActiveRepo(targetRepoId, capturedGen, {
              invalidateHistoryOnRefChange: true,
            });
            emitBranchNotice(
              deps,
              buildBranchCancelledNotice({
                actionLabel: `检出 ${displayRef}`,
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

      const rescannedOnCheckoutFail = await support.ensureFailedWriteRecoveryState({
        targetRepoId,
        capturedGen,
        actionLabel: `检出 ${displayRef}：`,
        error: normalized,
      });
      const checkoutActiveSnap =
        rescannedOnCheckoutFail ??
        (repoStore.snapshot?.repoId === targetRepoId ? repoStore.snapshot : null);
      tagBranchCommandErrorFeedback(
        normalized,
        classifyBranchCommandError(
          'checkout',
          normalized,
          undefined,
          checkoutActiveSnap,
        ),
      );
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(normalized, {
          repoId: targetRepoId,
          source: 'branch_checkout',
        });
        emitBranchNotice(
          deps,
          classifyBranchCommandError(
            'checkout',
            normalized,
            `检出 ${displayRef}`,
            checkoutActiveSnap,
          ),
        );
        if (rescannedOnCheckoutFail === null) {
          void rescanRepoSnapshot(targetRepoId).catch(() => {});
          void loadRefsForActiveRepo(targetRepoId, capturedGen, {
            invalidateHistoryOnRefChange: false,
          });
        }
      }
      activityController.failTask(task.taskId, normalized);
      if (options?.rethrowError === true) {
        throw normalized;
      }
      return null;
    } finally {
      repoOperationState.clearInFlightBranchOp(targetRepoId, operationId);
    }
  }


  /** 执行重命名本地分支（接入 repoBranchRename） */
  async function executeRenameBranch(
    oldName: string,
    newName: string,
  ): Promise<BranchOperationResponse | null> {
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
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      targetRepoId,
      capturedGen,
    );
    const operationId = nextOperationId('branch-rename');
    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      title: `Rename Branch ${oldName} -> ${newName}`,
      operationType: 'branch_rename',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightBranchOp(targetRepoId, operationId);
    try {
      const response = await repoBranchRename({
        repoId: targetRepoId,
        oldName,
        newName,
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
      if (applied.snapshotApplied && isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.clearErrorForSource(targetRepoId, 'branch_rename');
        if (deps.getHistoryRefName() === `refs/heads/${oldName}`) {
          deps.setHistoryRefName(`refs/heads/${newName}`);
        }
        emitBranchNotice(deps, {
          level: 'success',
          category: 'success',
          title: '分支重命名完成',
          message: `已将分支 ${oldName} 重命名为 ${newName} (state v${response.snapshot.stateVersion})。`,
          nextStep: null,
        });
      }
      activityController.completeTask(task.taskId, {
        message: `分支重命名完成 (state v${response.snapshot.stateVersion})`,
      });
      return response;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (
        await support.handleBranchWritePartialOutcomeError({
          targetRepoId,
          capturedGen,
          taskId: task.taskId,
          actionLabel: `重命名分支 ${oldName}：`,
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
                actionLabel: `重命名分支 ${oldName}`,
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
      const rescannedOnRenameFail = await support.ensureFailedWriteRecoveryState({
        targetRepoId,
        capturedGen,
        actionLabel: `重命名分支 ${oldName}：`,
        error: normalized,
      });
      tagBranchCommandErrorFeedback(
        normalized,
        classifyBranchCommandError(
          'rename',
          normalized,
          undefined,
          rescannedOnRenameFail,
        ),
      );
      if (isSameActiveRepoSession(targetRepoId, capturedGen)) {
        repoStore.setError(normalized, {
          repoId: targetRepoId,
          source: 'branch_rename',
        });
        emitBranchNotice(
          deps,
          classifyBranchCommandError(
            'rename',
            normalized,
            `重命名分支 ${oldName}`,
            rescannedOnRenameFail,
          ),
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


  return { executeCreateBranch, executeCheckoutRef, executeRenameBranch };
}
