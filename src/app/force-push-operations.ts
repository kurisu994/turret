// 主壳 Wave 3B 独立安全 Force-Push with Lease 编排控制器（12C.3）：
// - 严格独立于普通 Push，固定通过 `repoForcePushWithLease` + `OperationIpcChannel` 执行；
// - 显式要求用户高危确认，明确呈现 stale-lease 拒绝、在途取消不确定状态（触发恢复锁）与脱敏错误；
// - 严禁自动重试或自动降级为裸 `--force`。
import {
  ensureTauriInvokeReady,
  isTauriInvokeReady,
  normalizeCommandError,
  repoForcePushWithLease,
  validateForcePushWithLeaseRequest,
  type CommandError,
  type ForcePushWithLeaseRequest,
  type OperationIpcChannel,
  type RepoSnapshot,
  type SyncAuthMode,
  type SyncOperationResponse,
  type SyncStreamFrame,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import { redactActivityText, redactCommandError } from '../components/toolbar/Activity.redact';
import type { ActivityController } from './activity-types';
import type { ShellNoticeInput } from './branch-operation-feedback';
import type {
  LoadRefsOptions,
  TransactionalApplyParams,
} from './branch-operation-support';
import {
  createBusyOrModalBlockedError,
  createRecoveryBlockedError,
  inspectWave3ErrorRecovery,
} from './m12-wave3-recovery';
import { generateUniqueOperationId } from './operation-id';
import type { RepoOperationState } from './repo-operation-state.svelte';
import {
  createIdleSyncActivityState,
  tagSyncErrorIdentity,
} from './sync-outcome';
import { createSyncOperationChannel } from './sync-stream-channel';

/** 安全 Force-Push with Lease 业务结果分类 */
export type ForcePushLeaseOutcomeKind =
  | 'succeeded'
  | 'stale_lease'
  | 'cancelled_before_start'
  | 'cancelled_uncertain'
  | 'uncertain_outcome'
  | 'failed';

/** 安全 Force-Push with Lease 发起入参 */
export interface ForcePushLeaseExecutionInput {
  readonly repoId?: string;
  readonly remoteName: string;
  readonly expectedPushUrl: string;
  readonly localBranch: string;
  readonly expectedLocalOid: string;
  readonly remoteRef: string;
  readonly expectedRemoteOid: string;
  readonly authMode?: SyncAuthMode;
  /** 必须由用户在高危确认弹窗中显式勾选确认 */
  readonly confirmed: boolean;
  /** 前端内部冻结校验：确认时的仓库选择代次（绝不透传至后端 IPC 请求） */
  readonly expectedSelectionGeneration?: number;
  /** 前端内部冻结校验：确认时的仓库状态版本号（绝不透传至后端 IPC 请求） */
  readonly expectedStateVersion?: number;
}

/** 安全 Force-Push with Lease 结构化执行结论（供弹窗与反馈区展示） */
export interface ForcePushLeaseExecutionResult {
  readonly outcome: ForcePushLeaseOutcomeKind;
  readonly operationId: string;
  readonly message: string;
  readonly nextStep: string | null;
  readonly response?: SyncOperationResponse;
  readonly error?: CommandError;
  readonly needsRecovery: boolean;
  readonly observedRemoteState?: string | null;
  readonly observedRemoteOid?: string | null;
}

/** 安全 Force-Push with Lease 控制器显式依赖 */
export interface ForcePushOperationsDeps {
  readonly activityController: ActivityController;
  readonly repoOperationState: RepoOperationState;
  readonly sanitizeToolbarError?: (error: CommandError) => CommandError;
  readonly redactActivityText?: (text: string) => string;
  readonly isSameActiveRepoSession: (
    repoId: string,
    capturedGen: number,
  ) => boolean;
  readonly isAnyOperationBusy: () => boolean;
  readonly isSyncWriteBlocked?: () => boolean;
  readonly isWorkingCopyDiscardModalOpen?: () => boolean;
  readonly createSyncChannel?: typeof createSyncOperationChannel;
  readonly setNotice: (notice: ShellNoticeInput) => void;
  readonly loadRefsForActiveRepo: (
    repoId: string,
    expectedGen: number,
    options?: LoadRefsOptions,
  ) => Promise<unknown>;
  readonly rescanRepoSnapshot: (
    repoId: string,
    options?: { skipRefsReload?: boolean; autoCompensating?: boolean },
  ) => Promise<RepoSnapshot>;
  readonly applyTransactionalRepoAndRefs: (
    params: TransactionalApplyParams,
  ) => { snapshotApplied: boolean; refsApplied: boolean };
  readonly cancelActiveSyncOperation: (
    requestedOperationId?: string | null,
    explicitRepoId?: string | null,
    options?: { expectedGeneration?: number | null },
  ) => Promise<boolean>;
  readonly nextOperationId?: (prefix: string) => string;
}

/** 将安全强推失败错误映射为友好、脱敏的中文提示（严禁回显明文凭据） */
export function formatForcePushFailureNotice(
  error: CommandError,
): { readonly title: string; readonly message: string; readonly nextStep: string | null } {
  const safeErr = redactCommandError(error);
  const details =
    safeErr.details !== null &&
    typeof safeErr.details === 'object' &&
    !Array.isArray(safeErr.details)
      ? (safeErr.details as Record<string, unknown>)
      : null;
  const reason =
    details !== null && typeof Reflect.get(details, 'reason') === 'string'
      ? String(Reflect.get(details, 'reason'))
      : null;

  if (reason === 'push_url_embedded_credentials_not_allowed') {
    return {
      title: '已拦截含明文凭据的推送地址',
      message: '推送地址中不得嵌入明文密码、令牌或 HTTP(S) 用户信息，已阻止发起安全强推。',
      nextStep: '请改用系统凭据管理器或 SSH 密钥认证，并核对不含凭据的远端地址后重试。',
    };
  }
  if (reason === 'push_url_drifted' || reason === 'force_push_config_drifted') {
    return {
      title: '远端推送地址与确认值不一致',
      message: safeErr.message,
      nextStep: '请核对仓库配置的远端 pushUrl，重新确认目标地址后再试。',
    };
  }
  if (safeErr.code === 'AuthFailed') {
    return {
      title: '远端身份认证失败',
      message: safeErr.message,
      nextStep: '请检查系统凭据助手、SSH 密钥或远端写入权限后重试。',
    };
  }
  if (safeErr.code === 'HookFailed') {
    return {
      title: '本地 pre-push Hook 拒绝了安全强推',
      message: safeErr.message,
      nextStep: '请根据 Hook 诊断信息修复后再次确认并推送。',
    };
  }
  if (safeErr.code === 'ExternalLock') {
    return {
      title: '外部 Git 锁阻塞了安全强推',
      message: safeErr.message,
      nextStep: '请等待外部 Git 进程结束后重试（客户端不会删除外部锁文件）。',
    };
  }
  if (safeErr.code === 'StaleState') {
    return {
      title: '本地仓库状态已变化',
      message: safeErr.message,
      nextStep: '请先刷新仓库快照与引用列表，核对最新提交后再重新确认。',
    };
  }
  if (safeErr.code === 'IoError') {
    return {
      title: '网络或远端连接失败',
      message: safeErr.message,
      nextStep: '请检查网络连接与远端可达性后重试。',
    };
  }
  return {
    title: '安全强推失败',
    message: `[${safeErr.code}] ${safeErr.message}`,
    nextStep: '请核对远端分支保护策略与诊断详情后再操作。',
  };
}

/** 创建主壳安全 Force-Push with Lease 编排控制器 */
export function createForcePushOperations(deps: ForcePushOperationsDeps) {
  const {
    activityController,
    repoOperationState,
    isSameActiveRepoSession,
    rescanRepoSnapshot,
    applyTransactionalRepoAndRefs,
    cancelActiveSyncOperation,
  } = deps;
  const sanitizeError = deps.sanitizeToolbarError ?? redactCommandError;
  const redactText = deps.redactActivityText ?? redactActivityText;
  const nextOpId = deps.nextOperationId ?? generateUniqueOperationId;
  const createChannel = deps.createSyncChannel ?? createSyncOperationChannel;

  /** 执行经用户显式高危确认的 Force-Push with Lease */
  async function executeForcePushWithLease(
    input: ForcePushLeaseExecutionInput,
  ): Promise<ForcePushLeaseExecutionResult> {
    if (input.confirmed !== true) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: '安全强制推送必须先经过高危确认弹窗显式确认，已阻止未确认调用。',
        retryable: false,
        details: { confirmRequired: true },
      };
      throw err;
    }

    const snap = repoStore.snapshot;
    if (snap === null) {
      throw createBusyOrModalBlockedError('当前没有已打开的仓库，无法执行安全强制推送。');
    }
    if (input.repoId !== undefined && input.repoId !== snap.repoId) {
      throw createBusyOrModalBlockedError('目标仓库已切换，已取消本次安全强制推送。');
    }

    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    if (repoOperationState.isRepoNeedsRecovery(targetRepoId, capturedGen)) {
      throw createRecoveryBlockedError(
        repoOperationState.getRecoveryReason(targetRepoId, capturedGen),
      );
    }
    if (
      deps.isSyncWriteBlocked?.() === true ||
      repoOperationState.isRepoBusyNow(targetRepoId) ||
      deps.isAnyOperationBusy()
    ) {
      throw createBusyOrModalBlockedError('当前存在进行中的同步或写操作，请稍后再试。');
    }
    if (snap.headKind !== 'Normal' || snap.headOid === null) {
      throw createBusyOrModalBlockedError(
        '仅支持在已检出的本地分支上执行安全强制推送（分离头或空仓不可用）。',
      );
    }

    // W3B-R1-P1-02：发起 IPC 前二次复核确认意图是否与当前实时仓库分支、本地提交 OID、会话代次和版本号完全一致
    if (
      (input.expectedSelectionGeneration !== undefined &&
        input.expectedSelectionGeneration !== capturedGen) ||
      (input.expectedStateVersion !== undefined &&
        input.expectedStateVersion !== snap.stateVersion) ||
      snap.headBranch !== input.localBranch ||
      snap.headOid !== input.expectedLocalOid
    ) {
      const staleIntentErr: CommandError = {
        code: 'StaleState',
        message:
          '本地分支、提交 OID 或仓库快照在确认后已发生变化，已阻止本次安全强制推送，请核对最新提交后重新确认。',
        retryable: true,
        details: {
          reason: 'force_push_confirmation_intent_drifted',
          currentHeadBranch: snap.headBranch,
          currentHeadOid: snap.headOid,
          currentStateVersion: snap.stateVersion,
        },
      };
      throw staleIntentErr;
    }

    const operationId = nextOpId('sync-force-push-lease');
    const request: ForcePushWithLeaseRequest = {
      repoId: targetRepoId,
      remoteName: input.remoteName,
      expectedPushUrl: input.expectedPushUrl,
      localBranch: input.localBranch,
      expectedLocalOid: input.expectedLocalOid,
      remoteRef: input.remoteRef,
      expectedRemoteOid: input.expectedRemoteOid,
      authMode: input.authMode ?? 'foregroundInteractive',
      operationId,
      expectedStateVersion: snap.stateVersion,
    };

    const validation = validateForcePushWithLeaseRequest(request);
    if (!validation.ok) {
      const invalidErr = sanitizeError({
        code: 'InvalidInput',
        message: validation.errors.join(' '),
        retryable: false,
        details: { validationErrors: validation.errors },
      });
      throw invalidErr;
    }

    const initiatedLockSeq = repoOperationState.getWorkingCopyRecoveryLockSeq(
      targetRepoId,
      capturedGen,
    );

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: `Force-Push with Lease (${request.remoteName}/${request.localBranch})`,
      operationType: 'sync_push',
      cancellable: true,
      backendCancellable: true,
      phase: 'Pushing',
      onCancel: async () => {
        if (!isSameActiveRepoSession(targetRepoId, capturedGen)) {
          const staleErr: CommandError = {
            code: 'StaleState',
            message: '当前仓库会话或选择代次已变更，已阻止取消旧代次安全强推。',
            retryable: false,
            details: { reason: 'stale_selection_generation', repoId: targetRepoId, operationId },
          };
          throw staleErr;
        }
        const accepted = await cancelActiveSyncOperation(
          operationId,
          targetRepoId,
          { expectedGeneration: capturedGen },
        );
        if (!accepted) {
          const cancelErr: CommandError = {
            code: 'Internal',
            message: '取消安全强制推送请求未能生效，请重试。',
            retryable: true,
            details: null,
          };
          throw cancelErr;
        }
      },
      select: true,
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
      kind: 'push',
      phase: 'Pushing',
      percent: null,
      message: '正在校验远端租约并执行安全强制推送…',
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
    repoOperationState.setInFlightSyncOp(targetRepoId, operationId);

    try {
      channel = await createChannel(
        {
          activityController,
          repoOperationState,
          sanitizeToolbarError: sanitizeError,
          redactActivityText: redactText,
        },
        {
          operationId,
          targetRepoId,
          taskId: task.taskId,
        },
      );

      if (!isTauriInvokeReady()) {
        await ensureTauriInvokeReady();
      }

      const getFinalBlockReason = (): string | null =>
        !isSameActiveRepoSession(targetRepoId, capturedGen)
          ? '当前仓库会话或选择代次已变更，已取消发起安全强制推送。'
          : repoOperationState.isRepoNeedsRecovery(targetRepoId, capturedGen)
            ? '当前仓库已进入写后待恢复状态，已阻止发起安全强制推送。'
            : deps.isWorkingCopyDiscardModalOpen?.() === true
              ? '当前工作副本危险确认对话框已打开，已阻止发起安全强制推送。'
              : repoOperationState.hasOtherInFlightOp(targetRepoId, operationId)
                ? '当前仓库存在其他在途写操作，已阻止发起安全强制推送。'
                : null;

      const initialBlock = getFinalBlockReason();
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
          message: initialBlock,
          nextStep: null,
          needsRecovery: false,
        };
      }

      const boundChannel = channel;
      const beforeInvoke = (): boolean => {
        const reason = getFinalBlockReason();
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
        repoStore.clearErrorForSource(targetRepoId, 'sync');
        return true;
      };

      const response = await repoForcePushWithLease(request, boundChannel, {
        beforeInvoke,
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
      const safeRefreshError =
        typeof response.refreshError === 'string' &&
        response.refreshError.trim().length > 0
          ? redactText(response.refreshError.trim())
          : null;

      if (sameSession) {
        if (hasRefreshFailure) {
          // W3B-R1-P1-05：写后刷新失败立即挂起要求「本地快照 + 引用树」双阶段恢复的恢复锁，并保留目标远端 Fetch 核验入口
          repoOperationState.markRepoNeedsRecovery(
            targetRepoId,
            safeRefreshError
              ? `安全强制推送后仓库状态刷新失败：${safeRefreshError}`
              : '安全强制推送后仓库状态刷新失败，请先手动刷新或 Fetch 核对远端与本地状态。',
            {
              scope: 'working_copy',
              generation: capturedGen,
              requiresRefsConfirmation: true,
              allowRemoteFetchVerification: true,
              verificationRemoteName: request.remoteName,
            },
          );
        }
        applyTransactionalRepoAndRefs({
          targetRepoId,
          capturedGen,
          snapshot: response.snapshot,
          refs: response.refs,
          refreshFailed: hasRefreshFailure,
          invalidateHistory: true,
          initiatedLockSeq,
        });
      }

      // 1. stale-lease 拒绝：绝不自动重试、绝不降级为裸 --force
      if (response.rejectedNonFastForward) {
        const staleMsg =
          `安全强制推送被拒绝（租约过期 stale-lease）：远端目标 ${request.remoteRef} 已前进或当前提交与预期 OID（${request.expectedRemoteOid.slice(0, 7)}）不一致，远端未被改写。` +
          (hasRefreshFailure && safeRefreshError
            ? `（同时写后状态刷新失败：${safeRefreshError}）`
            : '');
        const staleNextStep =
          '请先执行 Fetch / Pull 核对远端最新提交，确认无误后再重新发起安全强制推送（绝不会自动降级为裸 --force）。';
        if (sameSession) {
          deps.setNotice({
            level: 'warning',
            category: 'rejected',
            title: '安全强推被拒绝（租约过期 stale-lease）',
            message: staleMsg,
            nextStep: staleNextStep,
          });
        }
        activityController.failTask(task.taskId, {
          code: 'RepoConflict',
          message: staleMsg,
          retryable: false,
          details: {
            reason: 'stale_lease_rejected',
            expectedRemoteOid: request.expectedRemoteOid,
            refreshFailed: hasRefreshFailure,
          },
        });
        repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
          prev.operationId === operationId
            ? {
                ...createIdleSyncActivityState(),
                lastOperationId: operationId,
                repoId: targetRepoId,
                selectionGeneration: capturedGen,
                kind: 'push',
                refreshFailed: hasRefreshFailure,
                refreshError: safeRefreshError,
                lastNotice: staleMsg,
              }
            : prev,
        );
        return {
          outcome: 'stale_lease',
          operationId,
          message: staleMsg,
          nextStep: staleNextStep,
          response,
          needsRecovery: hasRefreshFailure,
        };
      }

      // 2. 安全强推成功
      if (sameSession) {
        repoOperationState.setRepoNonFastForwardState(targetRepoId, false);
      }
      const successMsg = hasRefreshFailure
        ? `安全强制推送已完成，但写后状态刷新失败（${safeRefreshError ?? '未知错误'}），请手动刷新核对最新状态。`
        : `安全强制推送成功：已按租约（${request.expectedRemoteOid.slice(0, 7)}）将 ${request.localBranch} 推送至 ${request.remoteName} (${request.remoteRef})。`;
      if (sameSession) {
        deps.setNotice({
          level: hasRefreshFailure ? 'warning' : 'success',
          category: hasRefreshFailure ? 'partial' : 'success',
          title: hasRefreshFailure
            ? '安全强推已完成（刷新待恢复）'
            : '安全强制推送成功',
          message: successMsg,
          nextStep: hasRefreshFailure ? '请点击顶部「刷新恢复」或工具栏「刷新」核对仓库状态。' : null,
        });
      }
      if (hasRefreshFailure) {
        activityController.failTask(task.taskId, {
          code: 'IoError',
          message: successMsg,
          retryable: true,
          details: {
            needsRecovery: true,
            writeSucceeded: true,
            refreshFailed: true,
          },
        });
      } else {
        activityController.completeTask(task.taskId, {
          message: successMsg,
        });
      }
      repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
        prev.operationId === operationId
          ? {
              ...createIdleSyncActivityState(),
              lastOperationId: operationId,
              repoId: targetRepoId,
              selectionGeneration: capturedGen,
              kind: 'push',
              refreshFailed: hasRefreshFailure,
              refreshError: safeRefreshError,
              lastNotice: successMsg,
            }
          : prev,
      );

      return {
        outcome: 'succeeded',
        operationId,
        message: successMsg,
        nextStep: hasRefreshFailure ? '请手动刷新核对最新仓库状态。' : null,
        response,
        needsRecovery: hasRefreshFailure,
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
          message: abortedBeforeInvokeReason,
          nextStep: null,
          needsRecovery: false,
        };
      }

      const normalized = sanitizeError(normalizeCommandError(err));
      const recovery = inspectWave3ErrorRecovery(normalized);
      const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);

      // 在途取消后的不确定态判定（启动前取消 vs 在途取消不确定状态）
      const isCancelledBeforeStart =
        normalized.code === 'Cancelled' &&
        recovery.clientProcessState === 'not_started' &&
        !recovery.remoteWritePossible &&
        !recovery.needsRecovery;

      if (isCancelledBeforeStart) {
        const msg = '安全强制推送在启动前已取消，未向远端发送任何数据。';
        if (sameSession) {
          deps.setNotice({
            level: 'warning',
            category: 'cancelled',
            title: '安全强推已取消',
            message: msg,
            nextStep: null,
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
                kind: 'push',
                lastNotice: msg,
              }
            : prev,
        );
        return {
          outcome: 'cancelled_before_start',
          operationId,
          message: msg,
          nextStep: null,
          error: normalized,
          needsRecovery: false,
        };
      }

      const isInFlightCancelledOrUncertain =
        normalized.code === 'Cancelled' ||
        recovery.remoteWritePossible ||
        recovery.partialWrite ||
        recovery.porcelainIncomplete ||
        recovery.remoteOutcomeUncertain ||
        recovery.clientProcessState === 'exit_unconfirmed' ||
        recovery.writeOutcomeUncertain;

      if (isInFlightCancelledOrUncertain) {
        const isCancelledOutcome = normalized.code === 'Cancelled';
        const observedSuffix =
          recovery.observedRemoteOid !== null
            ? `（只读观测到远端当前指向 ${recovery.observedRemoteOid.slice(0, 7)}，无法单独证明是否由本次推送写入）`
            : '';
        const uncertainLead = isCancelledOutcome
          ? '安全强制推送在途取消或中断，远端状态不确定，请以远端实际状态为准'
          : recovery.partialWrite
            ? '安全强制推送返回部分写入结果，远端可能已发生部分修改，请立即核对远端实际状态'
            : recovery.porcelainIncomplete
              ? '安全强制推送输出不完整或发生截断，无法确认远端是否已写入，请立即核对远端实际状态'
              : '安全强制推送返回异常或不确定的远端结果，请立即核对远端实际状态';
        const uncertainMsg = `${uncertainLead}${observedSuffix}。${normalized.message}`;
        const uncertainTitle = isCancelledOutcome
          ? '安全强推在途取消（远端状态不确定）'
          : '安全强推结果不确定（需核对远端状态）';
        const uncertainNextStep =
          '已锁定本地写入口并禁止自动重试。请点击「Fetch 核对远端」或「刷新恢复」确认本地快照与目标远端引用树均已同步后再继续操作。';

        // W3B-R1-P1-05 / W3B-R1-P1-08：
        // 1) 仅当仍为同一活跃会话时同步立即建立双阶段恢复锁（要求本地快照 + 引用树核验双完成），绝不等待自动补偿重扫后再建锁；
        // 2) 允许在恢复锁期间仅开放只读 Fetch 核对目标远端，并标记后续补偿重扫为 autoCompensating（绝不具备解锁资格）。
        if (sameSession) {
          repoOperationState.markRepoNeedsRecovery(targetRepoId, uncertainMsg, {
            scope: 'working_copy',
            generation: capturedGen,
            requiresRefsConfirmation: true,
            allowRemoteFetchVerification: true,
            verificationRemoteName: request.remoteName,
          });
          deps.setNotice({
            level: 'warning',
            category: isCancelledOutcome ? 'cancelled' : 'partial',
            title: uncertainTitle,
            message: uncertainMsg,
            nextStep: uncertainNextStep,
            errorCode: normalized.code,
          });
          try {
            await rescanRepoSnapshot(targetRepoId, {
              skipRefsReload: true,
              autoCompensating: true,
            });
          } catch {
            // 自动补偿重扫失败仍须继续保持恢复锁
          }
        }

        if (isCancelledOutcome) {
          activityController.markCancelled(task.taskId, {
            message: uncertainMsg,
          });
        } else {
          activityController.failTask(task.taskId, normalized);
        }
        repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
          prev.operationId === operationId
            ? {
                ...createIdleSyncActivityState(),
                lastOperationId: operationId,
                repoId: targetRepoId,
                selectionGeneration: capturedGen,
                kind: 'push',
                lastError: sameSession ? normalized : null,
                lastNotice: uncertainMsg,
              }
            : prev,
        );
        return {
          outcome: isCancelledOutcome ? 'cancelled_uncertain' : 'uncertain_outcome',
          operationId,
          message: uncertainMsg,
          nextStep: uncertainNextStep,
          error: normalized,
          needsRecovery: true,
          observedRemoteState: recovery.observedRemoteState,
          observedRemoteOid: recovery.observedRemoteOid,
        };
      }

      // 普通失败 / 网络错误 / 凭据拦截 / Hook 拒绝
      if (recovery.needsRecovery && sameSession) {
        repoOperationState.markRepoNeedsRecovery(
          targetRepoId,
          `安全强制推送失败且仓库状态需恢复核对：${normalized.message}`,
          {
            scope: 'working_copy',
            generation: capturedGen,
            requiresRefsConfirmation: true,
            allowRemoteFetchVerification: true,
            verificationRemoteName: request.remoteName,
          },
        );
      }

      const errorToken = nextOpId('sync-err-force-push');
      tagSyncErrorIdentity(normalized, {
        repoId: targetRepoId,
        selectionGeneration: capturedGen,
        operationId,
        errorToken,
        kind: 'push',
      });
      const formatted = formatForcePushFailureNotice(normalized);

      if (sameSession) {
        repoStore.setError(normalized, {
          repoId: targetRepoId,
          source: 'sync',
          operationId,
          errorToken,
        });
        deps.setNotice({
          level: 'error',
          category: 'error',
          title: formatted.title,
          message: formatted.message,
          nextStep: formatted.nextStep,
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
              kind: 'push',
              lastError: sameSession ? normalized : null,
              lastErrorToken: sameSession ? errorToken : null,
            }
          : prev,
      );

      return {
        outcome: 'failed',
        operationId,
        message: formatted.message,
        nextStep: formatted.nextStep,
        error: normalized,
        needsRecovery: recovery.needsRecovery,
      };
    } finally {
      channel?.close();
      repoOperationState.deleteSyncChannel(targetRepoId, operationId);
      repoOperationState.deleteSyncTaskBinding(targetRepoId, operationId);
      repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
        prev.operationId === operationId
          ? {
              ...prev,
              active: false,
              operationId: null,
              cancelling: false,
              authWaiting: false,
              authPromptHint: null,
            }
          : prev,
      );
      repoOperationState.clearInFlightSyncOp(targetRepoId, operationId);
    }
  }

  return {
    executeForcePushWithLease,
  };
}

/** 安全 Force-Push with Lease 控制器类型 */
export type ForcePushOperationsController = ReturnType<
  typeof createForcePushOperations
>;
