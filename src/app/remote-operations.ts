// 主壳 Wave 4B Remotes 本地配置写操作编排与统一门面（12D.3）：
// - 本地配置写：repoRemoteAdd / repoRemoteSetUrl / repoRemoteRename / repoRemoteDelete；
// - 流式网络 Prune 委托至 remote-prune-operation.ts；错误与回滚分析委托至 remote-operation-types.ts。
import {
  normalizeCommandError,
  repoRemoteAdd,
  repoRemoteDelete,
  repoRemoteRename,
  repoRemoteSetUrl,
  validateRemoteAddRequest,
  validateRemoteDeleteRequest,
  validateRemoteRenameRequest,
  validateRemoteSetUrlRequest,
  type CommandError,
  type RemoteAddRequest,
  type RemoteDeleteRequest,
  type RemoteMutationResponse,
  type RemoteRenameRequest,
  type RemoteSetUrlRequest,
  type RepoSnapshot,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import {
  redactActivityText,
  redactCommandError,
} from '../components/toolbar/Activity.redact';
import {
  createBusyOrModalBlockedError,
  createRecoveryBlockedError,
} from './m12-wave3-recovery';
import { generateUniqueOperationId } from './operation-id';
import { createRemotePruneOperation } from './remote-prune-operation';
import {
  formatRemoteOperationFailure,
  inspectRemoteOperationError,
  isRemotePruneTimeoutFailure,
  isRemotePruneTimeoutOrUncertainFailure,
  type AddRemoteInput,
  type DeleteRemoteInput,
  type PruneRemoteInput,
  type RemoteErrorInspection,
  type RemoteKnownOutcome,
  type RemoteMutationExecutionResult,
  type RemoteOperationsDeps,
  type RemotePruneExecutionResult,
  type RemotePruneOutcomeKind,
  type RenameRemoteInput,
  type SetRemoteUrlInput,
} from './remote-operation-types';

export {
  formatRemoteOperationFailure,
  inspectRemoteOperationError,
  isRemotePruneTimeoutFailure,
  isRemotePruneTimeoutOrUncertainFailure,
  type AddRemoteInput,
  type DeleteRemoteInput,
  type PruneRemoteInput,
  type RemoteErrorInspection,
  type RemoteKnownOutcome,
  type RemoteMutationExecutionResult,
  type RemoteOperationsDeps,
  type RemotePruneExecutionResult,
  type RemotePruneOutcomeKind,
  type RenameRemoteInput,
  type SetRemoteUrlInput,
};

/** 创建主壳 Remotes 串行写与 Prune 流式操作控制器 */
export function createRemoteOperations(deps: RemoteOperationsDeps) {
  const {
    activityController,
    repoOperationState,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    rescanRepoSnapshot,
    loadRefsForActiveRepo,
    loadRemotesForActiveRepo,
    syncStoresAfterSnapshotApplied,
    bumpHistoryRefreshSeq,
    setNotice,
  } = deps;
  const sanitizeError = deps.sanitizeToolbarError ?? redactCommandError;
  const redactText = deps.redactActivityText ?? redactActivityText;
  const nextOpId = deps.nextOperationId ?? generateUniqueOperationId;

  function resolveActiveSnapshotForRemoteWrite(explicitRepoId?: string): {
    readonly snapshot: RepoSnapshot;
    readonly capturedGen: number;
    readonly initiatedLockSeq: number;
  } {
    const snap = repoStore.snapshot;
    if (snap === null) {
      throw createBusyOrModalBlockedError('当前没有已打开的仓库，无法执行远端管理操作。');
    }
    if (explicitRepoId !== undefined && explicitRepoId !== snap.repoId) {
      throw createBusyOrModalBlockedError('目标仓库已切换，已取消本次远端操作。');
    }
    const capturedGen = repoStore.selectionGeneration;
    if (repoOperationState.isRepoNeedsRecovery(snap.repoId, capturedGen)) {
      throw createRecoveryBlockedError(
        repoOperationState.getRecoveryReason(snap.repoId, capturedGen),
      );
    }
    if (repoOperationState.isRepoBusyNow(snap.repoId) || deps.isAnyOperationBusy()) {
      throw createBusyOrModalBlockedError('当前仓库正在执行其他写操作或同步任务，请稍后再试。');
    }
    return {
      snapshot: snap,
      capturedGen,
      initiatedLockSeq: repoOperationState.getWorkingCopyRecoveryLockSeq(
        snap.repoId,
        capturedGen,
      ),
    };
  }

  function applyLocalRemoteMutationResponse(params: {
    readonly kind: 'add' | 'set_url' | 'rename' | 'delete';
    readonly targetRepoId: string;
    readonly capturedGen: number;
    readonly initiatedLockSeq: number;
    readonly response: RemoteMutationResponse;
    readonly taskId: string;
    readonly successTitle: string;
    readonly successMessage: string;
    readonly actionLabel: string;
  }): RemoteMutationExecutionResult {
    const {
      kind,
      targetRepoId,
      capturedGen,
      initiatedLockSeq,
      response,
      taskId,
      successTitle,
      successMessage,
      actionLabel,
    } = params;
    const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);
    const hasRefreshFailure = response.refreshFailed === true;
    const safeRefreshError =
      typeof response.refreshError === 'string' &&
      response.refreshError.trim().length > 0
        ? redactText(response.refreshError.trim())
        : null;
    const safeDiag =
      typeof response.diagnosticOutput === 'string' &&
      response.diagnosticOutput.trim().length > 0
        ? redactText(response.diagnosticOutput.trim())
        : null;
    if (safeDiag !== null) {
      activityController.appendOutput(taskId, {
        stream: 'stdout',
        text: safeDiag,
      });
    }

    const snapshotApplied =
      sameSession &&
      repoStore.applySnapshot(response.snapshot, { generation: capturedGen });

    if (sameSession) {
      if (snapshotApplied) {
        syncStoresAfterSnapshotApplied(response.snapshot, false, {
          skipRefsReload: true,
          skipRemotesReload: true,
          skipTagsReload: true,
          refreshFailed: hasRefreshFailure,
        });
      }
      if (!hasRefreshFailure) {
        deps.acceptTransactionalRemotes?.(
          targetRepoId,
          capturedGen,
          response.remotes,
          response.snapshot.stateVersion,
        );
      } else {
        // W4B-R1-P1-05：远端配置写入后元数据刷新失败，要求引用树与远端列表同批次核验后方可解锁
        repoOperationState.markRepoNeedsRecovery(
          targetRepoId,
          safeRefreshError ??
            `${actionLabel}已成功执行，但写后刷新远端元数据失败，请刷新恢复核对最新配置。`,
          {
            scope: 'working_copy',
            generation: capturedGen,
            requiresRefsConfirmation: true,
            requiresRemotesConfirmation: true,
          },
        );
      }

      const currentHistoryRef = deps.getHistoryRefName?.() ?? null;
      if (
        kind === 'rename' &&
        typeof response.previousRemoteName === 'string' &&
        response.previousRemoteName.length > 0 &&
        currentHistoryRef !== null &&
        currentHistoryRef.startsWith(`refs/remotes/${response.previousRemoteName}/`)
      ) {
        const suffix = currentHistoryRef.slice(
          `refs/remotes/${response.previousRemoteName}/`.length,
        );
        deps.setHistoryRefName?.(
          `refs/remotes/${response.affectedRemoteName}/${suffix}`,
        );
      } else if (
        kind === 'delete' &&
        currentHistoryRef !== null &&
        currentHistoryRef.startsWith(`refs/remotes/${response.affectedRemoteName}/`)
      ) {
        deps.setHistoryRefName?.(null);
      }

      bumpHistoryRefreshSeq();
      void loadRefsForActiveRepo(targetRepoId, capturedGen, {
        invalidateHistoryOnRefChange: true,
      });
      if (hasRefreshFailure) {
        void loadRemotesForActiveRepo(targetRepoId, capturedGen);
      }

      if (snapshotApplied && !hasRefreshFailure) {
        repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
          scope: 'working_copy',
          generation: capturedGen,
          minLockSeq: initiatedLockSeq,
        });
      }

      if (hasRefreshFailure) {
        setNotice({
          level: 'warning',
          category: 'partial',
          title: `${actionLabel}已执行（元信息刷新未完成）`,
          message:
            safeRefreshError ??
            `${successMessage} 但写后刷新远端列表失败，请点击「刷新恢复」核对最新远端配置。`,
          nextStep: '请点击顶部「刷新恢复」或刷新按钮确认最新远端与分支列表。',
        });
      } else {
        setNotice({
          level: 'success',
          category: 'success',
          title: successTitle,
          message: successMessage,
          nextStep: null,
        });
      }
    }

    activityController.completeTask(taskId, {
      message: hasRefreshFailure
        ? `${successMessage}（写后刷新提示：${safeRefreshError ?? '元数据刷新失败'}）`
        : successMessage,
    });

    return {
      kind,
      response,
      snapshotApplied,
      refreshFailed: hasRefreshFailure,
      refreshError: safeRefreshError,
      diagnosticOutput: safeDiag,
    };
  }

  async function handleLocalRemoteWriteError(params: {
    readonly err: unknown;
    readonly targetRepoId: string;
    readonly capturedGen: number;
    readonly taskId: string;
    readonly actionLabel: string;
  }): Promise<CommandError> {
    const normalized = sanitizeError(normalizeCommandError(params.err));
    const sameSession = isSameActiveRepoSession(
      params.targetRepoId,
      params.capturedGen,
    );
    const formatted = formatRemoteOperationFailure(
      params.actionLabel,
      normalized,
    );

    if (formatted.inspection.writeSucceededButRefreshFailed) {
      // W4B-R1-P1-06：已确认远端写入成功、仅写后重扫失败 -> 明确标记已完成但刷新失败，保留恢复锁，不调用 failTask
      if (sameSession) {
        if (formatted.inspection.actualRemoteState !== null) {
          deps.acceptTransactionalRemotes?.(
            params.targetRepoId,
            params.capturedGen,
            formatted.inspection.actualRemoteState,
            repoStore.stateVersion,
          );
        }
        const known = formatted.inspection.knownOutcome;
        const currentHistoryRef = deps.getHistoryRefName?.() ?? null;
        if (
          known !== null &&
          known.previousRemoteName !== null &&
          known.affectedRemoteName !== null &&
          currentHistoryRef !== null &&
          currentHistoryRef.startsWith(
            `refs/remotes/${known.previousRemoteName}/`,
          )
        ) {
          const suffix = currentHistoryRef.slice(
            `refs/remotes/${known.previousRemoteName}/`.length,
          );
          deps.setHistoryRefName?.(
            `refs/remotes/${known.affectedRemoteName}/${suffix}`,
          );
        } else if (
          known !== null &&
          formatted.inspection.completedAction === 'remote_delete' &&
          known.affectedRemoteName !== null &&
          currentHistoryRef !== null &&
          currentHistoryRef.startsWith(
            `refs/remotes/${known.affectedRemoteName}/`,
          )
        ) {
          deps.setHistoryRefName?.(null);
        }
        repoOperationState.markRepoNeedsRecovery(
          params.targetRepoId,
          formatted.message,
          {
            scope: 'working_copy',
            generation: params.capturedGen,
            requiresRefsConfirmation: true,
            requiresRemotesConfirmation: true,
          },
        );
        setNotice({
          level: 'warning',
          category: 'partial',
          title: formatted.title,
          message: formatted.message,
          nextStep: formatted.nextStep,
          errorCode: normalized.code,
        });
      }
      activityController.appendOutput(params.taskId, {
        stream: 'stderr',
        text: normalized.message,
      });
      activityController.completeTask(params.taskId, {
        message: formatted.message,
      });
      return normalized;
    }

    if (normalized.code === 'Cancelled' && !formatted.inspection.needsRecovery) {
      let rescannedVersion: number | null = normalized.latestStateVersion ?? null;
      if (sameSession) {
        try {
          const rescanned = await rescanRepoSnapshot(params.targetRepoId);
          rescannedVersion = rescanned.stateVersion;
        } catch {
          if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
            repoOperationState.markRepoNeedsRecovery(
              params.targetRepoId,
              `${params.actionLabel}已取消，但后续状态重扫失败，请手动刷新核对远端配置。`,
              {
                scope: 'working_copy',
                generation: params.capturedGen,
                requiresRefsConfirmation: true,
                requiresRemotesConfirmation: true,
              },
            );
          }
        }
        if (isSameActiveRepoSession(params.targetRepoId, params.capturedGen)) {
          void loadRemotesForActiveRepo(params.targetRepoId, params.capturedGen);
          void loadRefsForActiveRepo(params.targetRepoId, params.capturedGen);
          setNotice({
            level: 'warning',
            category: 'cancelled',
            title: `${params.actionLabel}已取消`,
            message: `${params.actionLabel}已取消，已重新核对最新远端配置。`,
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

    if (sameSession) {
      if (formatted.inspection.actualRemoteState !== null) {
        deps.acceptTransactionalRemotes?.(
          params.targetRepoId,
          params.capturedGen,
          formatted.inspection.actualRemoteState,
          repoStore.stateVersion,
        );
      }
      if (formatted.inspection.needsRecovery) {
        // W4B-R1-P1-05：回滚失败、exitUnconfirmed 等配置不确定态必须等待同批次引用树与远端列表均核实后再解除恢复锁
        repoOperationState.markRepoNeedsRecovery(
          params.targetRepoId,
          formatted.message,
          {
            scope: 'working_copy',
            generation: params.capturedGen,
            requiresRefsConfirmation: true,
            requiresRemotesConfirmation: true,
          },
        );
      } else if (normalized.code === 'StaleState') {
        void rescanRepoSnapshot(params.targetRepoId).catch(() => {});
        void loadRemotesForActiveRepo(params.targetRepoId, params.capturedGen);
        void loadRefsForActiveRepo(params.targetRepoId, params.capturedGen);
      }
      setNotice({
        level: formatted.inspection.partialWrite ? 'warning' : 'error',
        category: formatted.inspection.partialWrite ? 'partial' : 'error',
        title: formatted.title,
        message: formatted.message,
        nextStep: formatted.nextStep,
        errorCode: normalized.code,
      });
    }

    activityController.failTask(params.taskId, normalized);
    return normalized;
  }

  /** 新增远端（12D.3 -> repoRemoteAdd） */
  async function addRemote(
    input: AddRemoteInput,
  ): Promise<RemoteMutationExecutionResult> {
    const { snapshot, capturedGen, initiatedLockSeq } =
      resolveActiveSnapshotForRemoteWrite(input.repoId);
    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId('remote-add');
    const trimmedPushUrl =
      typeof input.pushUrl === 'string' && input.pushUrl.length > 0
        ? input.pushUrl
        : null;
    const request: RemoteAddRequest = {
      repoId: targetRepoId,
      name: input.name,
      fetchUrl: input.fetchUrl,
      ...(trimmedPushUrl !== null ? { pushUrl: trimmedPushUrl } : {}),
      operationId,
      expectedStateVersion: snapshot.stateVersion,
    };
    const validation = validateRemoteAddRequest(request);
    if (!validation.ok) {
      throw sanitizeError({
        code: 'InvalidInput',
        message: validation.errors.join(' '),
        retryable: false,
        details: { validationErrors: validation.errors },
      });
    }

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: `Add Remote (${request.name})`,
      operationType: 'remote_add',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const response = await repoRemoteAdd(request);
      return applyLocalRemoteMutationResponse({
        kind: 'add',
        targetRepoId,
        capturedGen,
        initiatedLockSeq,
        response,
        taskId: task.taskId,
        actionLabel: `添加远端 ${request.name}`,
        successTitle: '已添加远端',
        successMessage: `已添加远端 ${response.affectedRemoteName}（state v${response.snapshot.stateVersion}）。`,
      });
    } catch (err) {
      throw await handleLocalRemoteWriteError({
        err,
        targetRepoId,
        capturedGen,
        taskId: task.taskId,
        actionLabel: `添加远端 ${request.name}`,
      });
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 编辑远端 Fetch / Push URL 或恢复 Push URL 继承（12D.3 -> repoRemoteSetUrl） */
  async function setRemoteUrl(
    input: SetRemoteUrlInput,
  ): Promise<RemoteMutationExecutionResult> {
    const { snapshot, capturedGen, initiatedLockSeq } =
      resolveActiveSnapshotForRemoteWrite(input.repoId);
    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId('remote-set-url');
    const resetPush = input.resetPushUrlToInherited === true;
    const request: RemoteSetUrlRequest = {
      repoId: targetRepoId,
      name: input.name,
      ...(input.fetchUrl !== undefined && input.fetchUrl !== null
        ? { fetchUrl: input.fetchUrl }
        : {}),
      ...(!resetPush && input.pushUrl !== undefined && input.pushUrl !== null
        ? { pushUrl: input.pushUrl }
        : {}),
      resetPushUrlToInherited: resetPush,
      expectedConfigFingerprint: input.expectedConfigFingerprint,
      ...(input.targetFetchUrlEntryId !== undefined &&
      input.targetFetchUrlEntryId !== null
        ? { targetFetchUrlEntryId: input.targetFetchUrlEntryId }
        : {}),
      ...(!resetPush &&
      input.targetPushUrlEntryId !== undefined &&
      input.targetPushUrlEntryId !== null
        ? { targetPushUrlEntryId: input.targetPushUrlEntryId }
        : {}),
      ...(input.expectedFetchUrl !== undefined && input.expectedFetchUrl !== null
        ? { expectedFetchUrl: input.expectedFetchUrl }
        : {}),
      ...(input.expectedPushUrl !== undefined && input.expectedPushUrl !== null
        ? { expectedPushUrl: input.expectedPushUrl }
        : {}),
      operationId,
      expectedStateVersion: snapshot.stateVersion,
    };
    const validation = validateRemoteSetUrlRequest(request);
    if (!validation.ok) {
      throw sanitizeError({
        code: 'InvalidInput',
        message: validation.errors.join(' '),
        retryable: false,
        details: { validationErrors: validation.errors },
      });
    }

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: `Update Remote URL (${request.name})`,
      operationType: 'remote_set_url',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const response = await repoRemoteSetUrl(request);
      const detailText = resetPush
        ? `已更新远端 ${response.affectedRemoteName} 地址并恢复 Push URL 继承自 Fetch URL。`
        : `已更新远端 ${response.affectedRemoteName} 的配置地址（state v${response.snapshot.stateVersion}）。`;
      return applyLocalRemoteMutationResponse({
        kind: 'set_url',
        targetRepoId,
        capturedGen,
        initiatedLockSeq,
        response,
        taskId: task.taskId,
        actionLabel: `更新远端 ${request.name} 地址`,
        successTitle: '远端地址已更新',
        successMessage: detailText,
      });
    } catch (err) {
      throw await handleLocalRemoteWriteError({
        err,
        targetRepoId,
        capturedGen,
        taskId: task.taskId,
        actionLabel: `更新远端 ${request.name} 地址`,
      });
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 重命名远端（12D.3 -> repoRemoteRename） */
  async function renameRemote(
    input: RenameRemoteInput,
  ): Promise<RemoteMutationExecutionResult> {
    const { snapshot, capturedGen, initiatedLockSeq } =
      resolveActiveSnapshotForRemoteWrite(input.repoId);
    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId('remote-rename');
    const request: RemoteRenameRequest = {
      repoId: targetRepoId,
      oldName: input.oldName,
      newName: input.newName,
      expectedConfigFingerprint: input.expectedConfigFingerprint,
      operationId,
      expectedStateVersion: snapshot.stateVersion,
    };
    const validation = validateRemoteRenameRequest(request);
    if (!validation.ok) {
      throw sanitizeError({
        code: 'InvalidInput',
        message: validation.errors.join(' '),
        retryable: false,
        details: { validationErrors: validation.errors },
      });
    }

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: `Rename Remote (${request.oldName} -> ${request.newName})`,
      operationType: 'remote_rename',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const response = await repoRemoteRename(request);
      const upstreamCount = response.affectedUpstreamBranches.length;
      const upstreamHint =
        upstreamCount > 0 ? `，同步更新了 ${upstreamCount} 条本地分支上游配置` : '';
      return applyLocalRemoteMutationResponse({
        kind: 'rename',
        targetRepoId,
        capturedGen,
        initiatedLockSeq,
        response,
        taskId: task.taskId,
        actionLabel: `重命名远端 ${request.oldName}`,
        successTitle: '远端已重命名',
        successMessage: `已将远端 ${request.oldName} 重命名为 ${response.affectedRemoteName}${upstreamHint}。`,
      });
    } catch (err) {
      throw await handleLocalRemoteWriteError({
        err,
        targetRepoId,
        capturedGen,
        taskId: task.taskId,
        actionLabel: `重命名远端 ${request.oldName}`,
      });
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 删除本地远端配置（强制二次确认 confirmDelete === true，12D.3 -> repoRemoteDelete） */
  async function deleteRemote(
    input: DeleteRemoteInput,
  ): Promise<RemoteMutationExecutionResult> {
    if (input.confirmDelete !== true) {
      throw sanitizeError({
        code: 'InvalidInput',
        message: '删除远端必须经过用户显式二次确认，已阻止未确认调用。',
        retryable: false,
        details: { confirmDeleteRequired: true },
      });
    }
    const { snapshot, capturedGen, initiatedLockSeq } =
      resolveActiveSnapshotForRemoteWrite(input.repoId);
    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId('remote-delete');
    const request: RemoteDeleteRequest = {
      repoId: targetRepoId,
      name: input.name,
      expectedConfigFingerprint: input.expectedConfigFingerprint,
      operationId,
      expectedStateVersion: snapshot.stateVersion,
    };
    const validation = validateRemoteDeleteRequest(request);
    if (!validation.ok) {
      throw sanitizeError({
        code: 'InvalidInput',
        message: validation.errors.join(' '),
        retryable: false,
        details: { validationErrors: validation.errors },
      });
    }

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: `Delete Remote (${request.name})`,
      operationType: 'remote_delete',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const response = await repoRemoteDelete(request);
      const removedCount = response.removedTrackingBranches.length;
      const affectedCount = response.affectedUpstreamBranches.length;
      const impactParts: string[] = [];
      if (removedCount > 0) {
        impactParts.push(`移除 ${removedCount} 条本地追踪分支`);
      }
      if (affectedCount > 0) {
        impactParts.push(`解除 ${affectedCount} 条本地分支上游关联`);
      }
      const impactClause =
        impactParts.length > 0 ? `（${impactParts.join('、')}）` : '';
      return applyLocalRemoteMutationResponse({
        kind: 'delete',
        targetRepoId,
        capturedGen,
        initiatedLockSeq,
        response,
        taskId: task.taskId,
        actionLabel: `删除远端 ${request.name}`,
        successTitle: '已删除远端配置',
        successMessage: `已删除本地远端 ${response.affectedRemoteName}${impactClause}。`,
      });
    } catch (err) {
      throw await handleLocalRemoteWriteError({
        err,
        targetRepoId,
        capturedGen,
        taskId: task.taskId,
        actionLabel: `删除远端 ${request.name}`,
      });
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  const { pruneRemote } = createRemotePruneOperation(
    deps,
    resolveActiveSnapshotForRemoteWrite,
  );

  return {
    addRemote,
    setRemoteUrl,
    renameRemote,
    deleteRemote,
    pruneRemote,
  };
}

/** Remotes 写操作控制器类型 */
export type RemoteOperations = ReturnType<typeof createRemoteOperations>;
