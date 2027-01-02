// 主壳 Wave 4B Remotes 网络 Prune 流式同步编排子模块（12D.3 -> repoRemotePrune）
import {
  ensureTauriInvokeReady,
  isTauriInvokeReady,
  normalizeCommandError,
  repoRemotePrune,
  validateRemotePruneRequest,
  type CommandError,
  type OperationIpcChannel,
  type RemotePruneRequest,
  type RepoSnapshot,
  type SyncStreamFrame,
} from '$lib/ipc';
import {
  redactActivityText,
  redactCommandError,
} from '../components/toolbar/Activity.redact';
import { inspectWave3ErrorRecovery } from './m12-wave3-recovery';
import { generateUniqueOperationId } from './operation-id';
import {
  createIdleSyncActivityState,
  tagSyncErrorIdentity,
} from './sync-outcome';
import { createSyncOperationChannel } from './sync-stream-channel';
import {
  formatRemoteOperationFailure,
  isRemotePruneTimeoutFailure,
  isRemotePruneTimeoutOrUncertainFailure,
  type PruneRemoteInput,
  type RemoteOperationsDeps,
  type RemotePruneExecutionResult,
} from './remote-operation-types';

/** 创建远端 Prune 流式同步执行器 */
export function createRemotePruneOperation(
  deps: RemoteOperationsDeps,
  resolveWriteContext: (explicitRepoId?: string) => {
    readonly snapshot: RepoSnapshot;
    readonly capturedGen: number;
    readonly initiatedLockSeq: number;
  },
) {
  const {
    activityController,
    repoOperationState,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    rescanRepoSnapshot,
    loadRefsForActiveRepo,
    loadRemotesForActiveRepo,
    applyTransactionalRepoAndRefs,
    setNotice,
  } = deps;
  const sanitizeError = deps.sanitizeToolbarError ?? redactCommandError;
  const redactText = deps.redactActivityText ?? redactActivityText;
  const nextOpId = deps.nextOperationId ?? generateUniqueOperationId;
  const createChannel = deps.createSyncChannel ?? createSyncOperationChannel;

  /**
   * 登记远端 Prune 双确认恢复需求（W4B-R2-P1-01）：
   * - 同会话立即建立工作副本双确认恢复锁（同步持久化至仓库级未核实记录）；
   * - 已切仓或换代次后迟到返回时，与当前会话 UI 回写解耦，仅按原仓持久化未核实状态，
   *   不影响当前活跃的其他仓库，并保留新会话代次保护，待回切原仓后重建双确认恢复锁。
   */
  function recordPruneRecoveryLock(
    targetRepoId: string,
    capturedGen: number,
    sameSession: boolean,
    reason: string,
  ): void {
    if (sameSession) {
      repoOperationState.markRepoNeedsRecovery(targetRepoId, reason, {
        scope: 'working_copy',
        generation: capturedGen,
        requiresRefsConfirmation: true,
        requiresRemotesConfirmation: true,
      });
      return;
    }
    repoOperationState.recordPersistentUnverifiedRemoteState(
      targetRepoId,
      reason,
      {
        requiresRefsConfirmation: true,
        requiresRemotesConfirmation: true,
      },
    );
  }

  /** 清理指定远端失效远端追踪分支（完整接入流式通道与取消，12D.3 -> repoRemotePrune） */
  async function pruneRemote(
    input: PruneRemoteInput,
  ): Promise<RemotePruneExecutionResult> {
    const { snapshot, capturedGen, initiatedLockSeq } = resolveWriteContext(
      input.repoId,
    );
    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId('remote-prune');
    const request: RemotePruneRequest = {
      repoId: targetRepoId,
      name: input.name,
      expectedConfigFingerprint: input.expectedConfigFingerprint,
      authMode: input.authMode ?? 'foregroundInteractive',
      operationId,
      expectedStateVersion: snapshot.stateVersion,
    };
    const validation = validateRemotePruneRequest(request);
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
      title: `Prune Remote (${request.name})`,
      operationType: 'remote_prune',
      cancellable: true,
      backendCancellable: true,
      phase: 'Pruning',
      onCancel: async () => {
        if (!isSameActiveRepoSession(targetRepoId, capturedGen)) {
          throw {
            code: 'StaleState',
            message: '当前仓库会话或选择代次已变更，已阻止取消旧代次远端 Prune。',
            retryable: false,
            details: { reason: 'stale_selection_generation' },
          } satisfies CommandError;
        }
        if (deps.cancelActiveSyncOperation !== undefined) {
          const accepted = await deps.cancelActiveSyncOperation(
            operationId,
            targetRepoId,
            { expectedGeneration: capturedGen },
          );
          if (!accepted) {
            throw {
              code: 'Internal',
              message: '取消远端 Prune 请求未能生效，请重试。',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          return;
        }
        await invokeCancelBackendOperation(operationId, targetRepoId);
      },
      select: false,
    });

    const previousSyncActivity =
      repoOperationState.getStoredSyncActivity(targetRepoId);
    repoOperationState.setSyncTaskBinding(targetRepoId, {
      operationId,
      taskId: task.taskId,
    });
    repoOperationState.updateRepoSyncActivity(targetRepoId, () => ({
      active: true,
      operationId,
      lastOperationId: operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      kind: 'fetch',
      phase: 'Pruning',
      percent: null,
      message: `正在清理远端 ${request.name} 的失效追踪分支…`,
      authWaiting: false,
      authPromptHint: null,
      cancelling: false,
      refreshFailed: false,
      refreshError: null,
      lastError: null,
      lastErrorToken: null,
      lastNotice: null,
    }));

    let channel: OperationIpcChannel<SyncStreamFrame> | null = null;
    let abortedBeforeInvokeReason: string | null = null;
    let invokeDispatched = false;
    repoOperationState.setInFlightSyncOp(targetRepoId, operationId);

    try {
      channel = await createChannel(
        {
          activityController,
          repoOperationState,
          sanitizeToolbarError: sanitizeError,
          redactActivityText: redactText,
        },
        { operationId, targetRepoId, taskId: task.taskId },
      );

      if (!isTauriInvokeReady()) {
        await ensureTauriInvokeReady();
      }

      const getBlockReason = (): string | null =>
        !isSameActiveRepoSession(targetRepoId, capturedGen)
          ? '当前仓库会话或选择代次已变更，已取消发起远端 Prune。'
          : repoOperationState.isRepoNeedsRecovery(targetRepoId, capturedGen)
            ? '当前仓库处于待恢复状态，已阻止发起远端 Prune。'
            : repoOperationState.hasOtherInFlightOp(targetRepoId, operationId)
              ? '当前仓库存在其他在途操作，已阻止发起远端 Prune。'
              : null;

      const initialBlock = getBlockReason();
      if (initialBlock !== null) {
        channel.close();
        channel = null;
        activityController.markCancelled(task.taskId, { message: initialBlock });
        repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
          prev.operationId === operationId
            ? previousSyncActivity !== undefined && !previousSyncActivity.active
              ? { ...previousSyncActivity }
              : createIdleSyncActivityState()
            : prev,
        );
        return {
          outcome: 'cancelled_before_start',
          operationId,
          remoteName: request.name,
          message: initialBlock,
          nextStep: null,
          prunedTrackingBranches: [],
          prunedTrackingBranchesUnknown: false,
          refreshFailed: false,
          refreshError: null,
          needsRecovery: false,
        };
      }

      const boundChannel = channel;
      const response = await repoRemotePrune(request, boundChannel, {
        beforeInvoke: () => {
          const reason = getBlockReason();
          if (reason !== null) {
            abortedBeforeInvokeReason = reason;
            return false;
          }
          repoOperationState.setSyncChannel(targetRepoId, {
            operationId,
            channel: boundChannel,
          });
          activityController.bindTaskCleanup(task.taskId, () => {
            boundChannel.close();
          });
          invokeDispatched = true;
          return true;
        },
      });

      const safeDiag = redactText(response.diagnosticOutput ?? '').trim();
      if (safeDiag.length > 0) {
        activityController.appendOutput(task.taskId, {
          stream: 'stdout',
          text: safeDiag,
        });
      }

      const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);
      const hasRefreshFailure = response.refreshFailed === true;
      const prunedUnknown = response.prunedTrackingBranchesUnknown === true;
      const safeRefreshError =
        typeof response.refreshError === 'string' &&
        response.refreshError.trim().length > 0
          ? redactText(response.refreshError.trim())
          : null;

      if (hasRefreshFailure || prunedUnknown) {
        // W4B-R1-P1-05 / W4B-R2-P1-01：Prune 清理范围未知或写后刷新失败时，无论是否切仓均持久化原仓双确认恢复要求
        recordPruneRecoveryLock(
          targetRepoId,
          capturedGen,
          sameSession,
          safeRefreshError ??
            `远端 ${request.name} Prune 已执行，但写后刷新失败或清理明细未知，请刷新核对。`,
        );
      }

      if (sameSession) {
        const canAcceptInlineRemotes =
          !hasRefreshFailure && response.remotes.length > 0;
        applyTransactionalRepoAndRefs({
          targetRepoId,
          capturedGen,
          snapshot: response.snapshot,
          refs: response.refs,
          refreshFailed: hasRefreshFailure,
          invalidateHistory: true,
          initiatedLockSeq,
          skipRemotesReload: canAcceptInlineRemotes,
        });
        if (canAcceptInlineRemotes) {
          deps.acceptTransactionalRemotes?.(
            targetRepoId,
            capturedGen,
            response.remotes,
            response.snapshot.stateVersion,
          );
        } else {
          void loadRemotesForActiveRepo(targetRepoId, capturedGen);
        }
      }

      const prunedCount = response.prunedTrackingBranches.length;
      const message = prunedUnknown
        ? `远端 ${request.name} Prune 已执行，但写后元数据复读异常，实际清理的追踪分支明细未知。${safeRefreshError ? `（${safeRefreshError}）` : ''}`
        : hasRefreshFailure
          ? `远端 ${request.name} Prune 已完成（清理 ${prunedCount} 条失效追踪分支），但写后状态刷新失败：${safeRefreshError ?? '请手动刷新恢复'}。`
          : prunedCount > 0
            ? `已清理远端 ${request.name} 的 ${prunedCount} 条失效远端追踪分支。`
            : `远端 ${request.name} 没有需要清理的失效追踪分支。`;
      const nextStep =
        hasRefreshFailure || prunedUnknown
          ? '请点击顶部「刷新恢复」核对远端配置与追踪分支列表。'
          : null;

      if (sameSession) {
        setNotice({
          level: hasRefreshFailure || prunedUnknown ? 'warning' : 'success',
          category: hasRefreshFailure || prunedUnknown ? 'partial' : 'success',
          title:
            hasRefreshFailure || prunedUnknown
              ? '远端 Prune 已执行（需刷新核对）'
              : '远端 Prune 完成',
          message,
          nextStep,
        });
      }

      activityController.completeTask(task.taskId, { message });
      repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
        prev.operationId === operationId
          ? {
              ...createIdleSyncActivityState(),
              lastOperationId: operationId,
              repoId: targetRepoId,
              selectionGeneration: capturedGen,
              kind: 'fetch',
              refreshFailed: hasRefreshFailure,
              refreshError: safeRefreshError,
              lastNotice: message,
            }
          : prev,
      );

      return {
        outcome:
          hasRefreshFailure || prunedUnknown
            ? 'partial_refresh_failed'
            : 'succeeded',
        operationId,
        remoteName: request.name,
        message,
        nextStep,
        prunedTrackingBranches: response.prunedTrackingBranches,
        prunedTrackingBranchesUnknown: prunedUnknown,
        refreshFailed: hasRefreshFailure,
        refreshError: safeRefreshError,
        needsRecovery: hasRefreshFailure || prunedUnknown,
        response,
      };
    } catch (err) {
      if (abortedBeforeInvokeReason !== null) {
        channel?.close();
        channel = null;
        activityController.markCancelled(task.taskId, {
          message: abortedBeforeInvokeReason,
        });
        repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
          prev.operationId === operationId
            ? previousSyncActivity !== undefined && !previousSyncActivity.active
              ? { ...previousSyncActivity }
              : createIdleSyncActivityState()
            : prev,
        );
        return {
          outcome: 'cancelled_before_start',
          operationId,
          remoteName: request.name,
          message: abortedBeforeInvokeReason,
          nextStep: null,
          prunedTrackingBranches: [],
          prunedTrackingBranchesUnknown: false,
          refreshFailed: false,
          refreshError: null,
          needsRecovery: false,
        };
      }

      const normalized = sanitizeError(normalizeCommandError(err));
      const recovery = inspectWave3ErrorRecovery(normalized);
      const formatted = formatRemoteOperationFailure(
        `清理远端 ${request.name} 失效追踪分支`,
        normalized,
      );
      const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);

      if (formatted.inspection.writeSucceededButRefreshFailed) {
        // W4B-R1-P1-06 / W4B-R2-P1-01：Prune 已确认写入完成但写后重扫失败 -> 无论是否切仓均持久化原仓双确认恢复要求，UI 提示仅在同会话回写
        recordPruneRecoveryLock(
          targetRepoId,
          capturedGen,
          sameSession,
          formatted.message,
        );
        if (sameSession) {
          setNotice({
            level: 'warning',
            category: 'partial',
            title: formatted.title,
            message: formatted.message,
            nextStep: formatted.nextStep,
            errorCode: normalized.code,
          });
        }
        activityController.appendOutput(task.taskId, {
          stream: 'stderr',
          text: normalized.message,
        });
        activityController.completeTask(task.taskId, {
          message: formatted.message,
        });
        repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
          prev.operationId === operationId
            ? {
                ...createIdleSyncActivityState(),
                lastOperationId: operationId,
                repoId: targetRepoId,
                selectionGeneration: capturedGen,
                kind: 'fetch',
                refreshFailed: true,
                refreshError: normalized.message,
                lastNotice: formatted.message,
              }
            : prev,
        );
        return {
          outcome: 'partial_refresh_failed',
          operationId,
          remoteName: request.name,
          message: formatted.message,
          nextStep: formatted.nextStep,
          prunedTrackingBranches: [],
          prunedTrackingBranchesUnknown: true,
          refreshFailed: true,
          refreshError: normalized.message,
          needsRecovery: true,
          error: normalized,
        };
      }

      if (normalized.code === 'Cancelled') {
        const isCancelledBeforeStart =
          recovery.clientProcessState === 'not_started' &&
          !formatted.inspection.exitUnconfirmed &&
          !formatted.inspection.needsRecovery &&
          !recovery.needsRecovery &&
          !recovery.processSpawned &&
          !recovery.remoteWritePossible;
        const isUncertain = !isCancelledBeforeStart;
        const msg = isUncertain
          ? `远端 ${request.name} Prune 在途取消或中断，追踪分支状态待核实。${normalized.message}`
          : `远端 ${request.name} Prune 已取消，已重新同步最新仓库与远端状态。`;
        if (isUncertain) {
          // W4B-R1-P1-05 / W4B-R2-P1-01：Prune 在途取消导致引用与追踪分支状态不确定，无论是否切仓均持久化原仓双确认恢复要求
          recordPruneRecoveryLock(targetRepoId, capturedGen, sameSession, msg);
        }
        if (sameSession) {
          if (!isUncertain) {
            void rescanRepoSnapshot(targetRepoId).catch(() => {});
            void loadRemotesForActiveRepo(targetRepoId, capturedGen);
            void loadRefsForActiveRepo(targetRepoId, capturedGen);
          }
          setNotice({
            level: 'warning',
            category: 'cancelled',
            title: isUncertain
              ? '远端 Prune 已取消（状态待核实）'
              : '远端 Prune 已取消',
            message: msg,
            nextStep: isUncertain ? '请点击顶部「刷新恢复」核对远端追踪分支。' : null,
            errorCode: 'Cancelled',
          });
        }
        activityController.markCancelled(task.taskId, { message: msg });
        repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
          prev.operationId === operationId
            ? {
                ...createIdleSyncActivityState(),
                lastOperationId: operationId,
                repoId: targetRepoId,
                selectionGeneration: capturedGen,
                kind: 'fetch',
                lastNotice: msg,
              }
            : prev,
        );
        return {
          outcome: isUncertain
            ? 'cancelled_uncertain'
            : 'cancelled_before_start',
          operationId,
          remoteName: request.name,
          message: msg,
          nextStep: isUncertain ? '请刷新核对远端追踪分支状态。' : null,
          prunedTrackingBranches: [],
          prunedTrackingBranchesUnknown: isUncertain,
          refreshFailed: false,
          refreshError: null,
          needsRecovery: isUncertain,
          error: normalized,
        };
      }

      // W4B-R2-P1-01：Prune 已进入执行阶段且遭遇排流超时、命令超时、信号终止（含 GitCliFailed / details: null）
      // 或其他无法证明未写入的异常，必须保守建立引用树 + 远端列表双确认恢复锁并标记清理范围未知，绝不提示直接重试。
      const isExecutionUncertain =
        invokeDispatched &&
        !formatted.inspection.needsRecovery &&
        isRemotePruneTimeoutOrUncertainFailure(normalized);
      const isExecutionTimeout =
        isExecutionUncertain && isRemotePruneTimeoutFailure(normalized);
      const needsRecovery =
        formatted.inspection.needsRecovery || isExecutionUncertain;
      const prunedUnknown =
        needsRecovery ||
        formatted.inspection.exitUnconfirmed ||
        formatted.inspection.writeOutcomeUncertain;
      const effectiveTitle = isExecutionTimeout
        ? `清理远端 ${request.name} 失效追踪分支超时（清理范围未知）`
        : isExecutionUncertain
          ? `清理远端 ${request.name} 失效追踪分支异常中断（清理范围未知）`
          : formatted.title;
      const effectiveMessage = isExecutionUncertain
        ? `[${normalized.code}] ${normalized.message}。远端 Prune 已进入执行阶段，实际追踪分支可能已发生变化且清理明细未知。`
        : formatted.message;
      const effectiveNextStep = isExecutionUncertain
        ? '禁止盲目重试；已锁定写入口，请点击顶部「刷新恢复」核对最新引用树与远端配置。'
        : formatted.nextStep;

      if (needsRecovery) {
        // W4B-R2-P1-01：将原仓未核实状态的持久登记与当前会话 UI 回写分离；
        // 切仓后迟到的信号终止/超时/退出未确认等不确定错误仍按原仓记入持久未核实状态，待回切原仓重建双确认恢复锁
        recordPruneRecoveryLock(
          targetRepoId,
          capturedGen,
          sameSession,
          effectiveMessage,
        );
      }

      if (sameSession) {
        if (!needsRecovery && normalized.code === 'StaleState') {
          void rescanRepoSnapshot(targetRepoId).catch(() => {});
          void loadRemotesForActiveRepo(targetRepoId, capturedGen);
          void loadRefsForActiveRepo(targetRepoId, capturedGen);
        }
        const errToken = nextOpId('sync-err-remote-prune');
        tagSyncErrorIdentity(normalized, {
          repoId: targetRepoId,
          selectionGeneration: capturedGen,
          operationId,
          errorToken: errToken,
          kind: 'fetch',
        });
        setNotice({
          level: isExecutionUncertain ? 'warning' : 'error',
          category: isExecutionUncertain ? 'partial' : 'error',
          title: effectiveTitle,
          message: effectiveMessage,
          nextStep: effectiveNextStep,
          errorCode: normalized.code,
        });
      }

      activityController.failTask(task.taskId, normalized);
      repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
        prev.operationId === operationId
          ? {
              ...createIdleSyncActivityState(),
              lastOperationId: operationId,
              repoId: targetRepoId,
              selectionGeneration: capturedGen,
              kind: 'fetch',
              lastError: sameSession ? normalized : null,
              lastNotice: effectiveMessage,
            }
          : prev,
      );

      return {
        outcome: 'failed',
        operationId,
        remoteName: request.name,
        message: effectiveMessage,
        nextStep: effectiveNextStep,
        prunedTrackingBranches: [],
        prunedTrackingBranchesUnknown: prunedUnknown,
        refreshFailed: false,
        refreshError: null,
        needsRecovery,
        error: normalized,
      };
    } finally {
      channel?.close();
      repoOperationState.deleteSyncChannel(targetRepoId, operationId);
      repoOperationState.deleteSyncTaskBinding(targetRepoId, operationId);
      repoOperationState.clearInFlightSyncOp(targetRepoId, operationId);
    }
  }

  return { pruneRemote };
}
