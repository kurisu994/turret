// 主壳 Wave 4B Tags 远端推送子模块（12E.2 -> repoTagPush）
import {
  ensureTauriInvokeReady,
  isTauriInvokeReady,
  normalizeCommandError,
  repoTagPush,
  validateTagPushRequest,
  type CommandError,
  type OperationIpcChannel,
  type RepoSnapshot,
  type SyncStreamFrame,
  type TagPushExpectedRef,
  type TagPushRequest,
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
  extractPartialTagPushErrorDetails,
  formatTagWriteCompletedRefreshFailed,
  getReadOnlyTagReason,
  hasTagExpectedSetDrifted,
  inspectTagWriteOutcomeError,
  isTagEntryReadOnly,
  resolveEffectiveSinglePushUrl,
  summarizeTagPushRefResults,
  type PushTagsInput,
  type TagOperationsDeps,
  type TagPushExecutionOutcomeKind,
  type TagPushExecutionResult,
} from './tag-operation-types';

/** 构造标签远端同步取消回调（统一做会话与代次校验） */
export function buildTagRemoteCancelCallback(
  deps: Pick<
    TagOperationsDeps,
    | 'isSameActiveRepoSession'
    | 'cancelActiveSyncOperation'
    | 'invokeCancelBackendOperation'
  >,
  operationId: string,
  targetRepoId: string,
  capturedGen: number,
  label: string,
): () => Promise<void> {
  return async () => {
    if (!deps.isSameActiveRepoSession(targetRepoId, capturedGen)) {
      throw {
        code: 'StaleState',
        message: `当前仓库会话或选择代次已变更，已阻止取消旧代次${label}。`,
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
          message: `取消${label}请求未能生效，请重试。`,
          retryable: true,
          details: null,
        } satisfies CommandError;
      }
      return;
    }
    await deps.invokeCancelBackendOperation(operationId, targetRepoId);
  };
}

/** 创建标签推送执行器（单标签与全量推送，接入流式通道、取消与逐项反馈） */
export function createTagPushOperation(
  deps: TagOperationsDeps,
  resolveWriteContext: (explicitRepoId?: string) => {
    readonly snapshot: RepoSnapshot;
    readonly capturedGen: number;
    readonly initiatedLockSeq: number;
  },
) {
  const {
    activityController,
    repoOperationState,
    isSameActiveRepoSession,
    loadTagsForActiveRepo,
    applyTransactionalRepoAndRefs,
    setNotice,
  } = deps;
  const sanitizeError = deps.sanitizeToolbarError ?? redactCommandError;
  const redactText = deps.redactActivityText ?? redactActivityText;
  const nextOpId = deps.nextOperationId ?? generateUniqueOperationId;
  const createChannel = deps.createSyncChannel ?? createSyncOperationChannel;

  /** 推送单个标签或全部本地标签至指定远端（流式通道 + 取消 + 逐项反馈） */
  async function pushTags(
    input: PushTagsInput,
  ): Promise<TagPushExecutionResult> {
    const { snapshot, capturedGen, initiatedLockSeq } = resolveWriteContext(
      input.repoId,
    );
    const targetRepoId = snapshot.repoId;

    // W4B-R1-P1-01：若确认推送时冻结了状态版本、远端配置指纹或标签集合，发起前再次核验防后台刷新漂移
    if (
      input.expectedStateVersion !== undefined &&
      input.expectedStateVersion !== snapshot.stateVersion
    ) {
      throw sanitizeError({
        code: 'StaleState',
        message: `确认推送标签时的仓库状态版本已变化（确认 v${input.expectedStateVersion}，当前 v${snapshot.stateVersion}），请重新确认推送目标。`,
        retryable: true,
        details: {
          reason: 'stale_push_state_version',
          expectedStateVersion: input.expectedStateVersion,
          currentStateVersion: snapshot.stateVersion,
        },
      });
    }

    const liveRemotes = deps.getCurrentRemotes?.() ?? null;
    if (input.expectedConfigFingerprint !== undefined && liveRemotes !== null) {
      const liveRemote =
        liveRemotes.find((item) => item.name === input.remoteName) ?? null;
      if (liveRemote === null) {
        throw sanitizeError({
          code: 'StaleState',
          message: `远端 "${input.remoteName}" 已不存在或被重命名，已阻止推送，请重新选择目标远端。`,
          retryable: true,
          details: { reason: 'push_remote_removed', remoteName: input.remoteName },
        });
      }
      const livePushResolution = resolveEffectiveSinglePushUrl(liveRemote);
      if (
        liveRemote.configFingerprint !== input.expectedConfigFingerprint ||
        !livePushResolution.ok ||
        livePushResolution.pushUrl !== input.expectedPushUrl
      ) {
        throw sanitizeError({
          code: 'StaleState',
          message: `远端 "${input.remoteName}" 的配置指纹或有效推送地址已发生变化，已阻止推送，请重新确认。`,
          retryable: true,
          details: { reason: 'push_remote_drifted', remoteName: input.remoteName },
        });
      }
    }

    if (input.mode.kind === 'single') {
      const targetName = input.mode.tagName;
      const targetEntry = input.tags.find((item) => item.name === targetName);
      if (targetEntry === undefined) {
        throw sanitizeError({
          code: 'InvalidInput',
          message: `未在当前标签快照中找到目标标签 "${targetName}"，请刷新标签列表后重试。`,
          retryable: true,
          details: { tagName: targetName },
        });
      }
      if (isTagEntryReadOnly(targetEntry)) {
        throw sanitizeError({
          code: 'InvalidInput',
          message:
            getReadOnlyTagReason(targetEntry) ??
            '该标签包含非 UTF-8 原始字节，属于只读不可写条目，已禁止推送。',
          retryable: false,
          details: { reason: 'readonly_non_utf8_tag', tagName: targetName },
        });
      }
    } else {
      const readOnlyTags = input.tags.filter((item) => isTagEntryReadOnly(item));
      if (readOnlyTags.length > 0) {
        throw sanitizeError({
          code: 'InvalidInput',
          message: `当前仓库存在 ${readOnlyTags.length} 个包含非 UTF-8 原始字节的只读不可写标签（如 ${readOnlyTags[0].name}），无法执行全量推送全部标签，请改用单标签推送合法标签。`,
          retryable: false,
          details: {
            reason: 'non_utf8_tag_blocks_push_all',
            readOnlyCount: readOnlyTags.length,
          },
        });
      }
    }

    const singleTagName =
      input.mode.kind === 'single' ? input.mode.tagName : null;
    const expectedTags: TagPushExpectedRef[] =
      singleTagName !== null
        ? input.tags
            .filter((item) => item.name === singleTagName)
            .map((item) => ({ tagName: item.name, objectOid: item.objectOid }))
        : input.tags.map((item) => ({
            tagName: item.name,
            objectOid: item.objectOid,
          }));

    // W4B-R1-P1-01：若可获取当前权威标签列表，校验冻结标签对象 OID 集合尚未漂移
    const liveTags = deps.getCurrentTags?.() ?? null;
    if (liveTags !== null) {
      if (singleTagName !== null) {
        const expectedSingle = expectedTags[0];
        const liveSingle =
          liveTags.find((item) => item.name === singleTagName) ?? null;
        if (
          expectedSingle !== undefined &&
          (liveSingle === null ||
            liveSingle.objectOid !== expectedSingle.objectOid)
        ) {
          throw sanitizeError({
            code: 'StaleState',
            message: `标签 "${singleTagName}" 的对象指向已变化或已被删除，已阻止推送，请重新确认。`,
            retryable: true,
            details: { reason: 'push_tag_drifted', tagName: singleTagName },
          });
        }
      } else if (hasTagExpectedSetDrifted(expectedTags, liveTags)) {
        throw sanitizeError({
          code: 'StaleState',
          message: '本地标签集合或标签对象 OID 在确认期间已变化，已阻止全量推送，请重新确认。',
          retryable: true,
          details: { reason: 'push_tag_set_drifted' },
        });
      }
    }

    const operationId = nextOpId('tag-push');
    const request: TagPushRequest = {
      repoId: targetRepoId,
      remoteName: input.remoteName,
      expectedPushUrl: input.expectedPushUrl,
      mode: input.mode,
      expectedTags,
      authMode: input.authMode ?? 'foregroundInteractive',
      operationId,
      expectedStateVersion: input.expectedStateVersion ?? snapshot.stateVersion,
    };
    const validation = validateTagPushRequest(request);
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
      title:
        request.mode.kind === 'single'
          ? `Push Tag (${request.mode.tagName} -> ${request.remoteName})`
          : `Push All Tags (${expectedTags.length} -> ${request.remoteName})`,
      operationType: 'tag_push',
      cancellable: true,
      backendCancellable: true,
      phase: 'Pushing',
      onCancel: buildTagRemoteCancelCallback(
        deps,
        operationId,
        targetRepoId,
        capturedGen,
        '标签推送',
      ),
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
      kind: 'push',
      phase: 'Pushing',
      percent: null,
      message:
        request.mode.kind === 'single'
          ? `正在推送标签 ${request.mode.tagName} 到 ${request.remoteName}…`
          : `正在推送全部 ${expectedTags.length} 个标签到 ${request.remoteName}…`,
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
        { operationId, targetRepoId, taskId: task.taskId },
      );

      if (!isTauriInvokeReady()) {
        await ensureTauriInvokeReady();
      }

      const getBlockReason = (): string | null =>
        !isSameActiveRepoSession(targetRepoId, capturedGen)
          ? '当前仓库会话或选择代次已变更，已取消发起推送标签。'
          : repoOperationState.isRepoNeedsRecovery(targetRepoId, capturedGen)
            ? '当前仓库处于待恢复状态，已阻止发起推送标签。'
            : repoOperationState.hasOtherInFlightOp(targetRepoId, operationId)
              ? '当前仓库存在其他在途操作，已阻止发起推送标签。'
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
          remoteName: request.remoteName,
          message: initialBlock,
          nextStep: null,
          refResults: [],
          summary: summarizeTagPushRefResults([]),
          reconciledTargets: [],
          refreshFailed: false,
          refreshError: null,
          needsRecovery: false,
        };
      }

      const boundChannel = channel;
      const response = await repoTagPush(request, boundChannel, {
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
      const safeRefreshError =
        typeof response.refreshError === 'string' &&
        response.refreshError.trim().length > 0
          ? redactText(response.refreshError.trim())
          : null;
      const summary = summarizeTagPushRefResults(response.refResults);
      const hasUnknown =
        response.hasUnknown === true || summary.unknownCount > 0;
      const needsRecovery = hasRefreshFailure || hasUnknown;

      if (sameSession) {
        if (needsRecovery) {
          repoOperationState.markRepoNeedsRecovery(
            targetRepoId,
            safeRefreshError ??
              `推送标签到 ${request.remoteName} 后存在未知项或刷新失败，请先刷新恢复并核对远端标签。`,
            {
              scope: 'working_copy',
              generation: capturedGen,
              requiresRefsConfirmation: true,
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
          skipTagsReload: true,
        });
        void loadTagsForActiveRepo(targetRepoId, capturedGen);
      }

      let outcome: TagPushExecutionOutcomeKind;
      let message: string;
      let nextStep: string | null = null;
      let noticeLevel: 'success' | 'warning' | 'error' = 'success';
      let noticeTitle = '标签推送完成';

      if (response.allSucceeded && !hasUnknown && !response.hasRejected) {
        outcome = 'all_succeeded';
        message = `标签推送完成（${request.remoteName}）：新增/更新 ${summary.createdCount + summary.updatedCount} 项，已是最新 ${summary.upToDateCount} 项。`;
        if (hasRefreshFailure) {
          noticeLevel = 'warning';
          noticeTitle = '标签推送完成（写后刷新未完成）';
          nextStep = '请点击顶部「刷新恢复」同步最新本地快照。';
        }
      } else if (summary.isPartialSuccess) {
        outcome = 'partial_success';
        noticeLevel = 'warning';
        noticeTitle = '标签推送部分成功';
        message = `推送到 ${request.remoteName} 部分成功：成功/已最新 ${summary.succeededCount} 项，被拒绝 ${summary.rejectedCount} 项，失败 ${summary.failedCount} 项${summary.unknownCount > 0 ? `，状态未知 ${summary.unknownCount} 项` : ''}。`;
        nextStep = hasUnknown
          ? '存在状态未知的标签，请先刷新并核对远端实际状态，禁止盲目重试。'
          : '请查看下方逐项拒绝原因（远端可能已存在同名不同指向标签）。';
      } else {
        outcome = 'rejected_or_failed';
        noticeLevel = hasUnknown ? 'warning' : 'error';
        noticeTitle = hasUnknown
          ? '标签推送存在未知状态'
          : '标签推送被拒绝或失败';
        message = `推送到 ${request.remoteName} 未全部成功：被拒绝 ${summary.rejectedCount} 项，失败 ${summary.failedCount} 项，状态未知 ${summary.unknownCount} 项。`;
        nextStep = '请核对逐项反馈原因与远端权限或既有同名标签状态。';
      }

      if (sameSession) {
        setNotice({
          level: noticeLevel,
          category:
            outcome === 'all_succeeded' && !hasRefreshFailure
              ? 'success'
              : outcome === 'partial_success' || hasRefreshFailure
                ? 'partial'
                : 'rejected',
          title: noticeTitle,
          message,
          nextStep,
        });
      }

      // W4B-R2-P1-02：已确认全部推送成功但写后刷新失败时，Activity 记为 completed 并明确附带刷新失败警告，
      // 同时保留恢复锁；仅拒绝、部分失败或存在未知项继续独立记为失败。
      if (outcome === 'all_succeeded') {
        if (hasRefreshFailure) {
          const refreshWarn =
            safeRefreshError ??
            '写后状态刷新未完成，已锁定写入口，请点击顶部「刷新恢复」。';
          activityController.appendOutput(task.taskId, {
            stream: 'stderr',
            text: `写后刷新失败警告：${refreshWarn}`,
          });
          activityController.completeTask(task.taskId, {
            message: `${message}（写后刷新失败警告：${refreshWarn}）`,
          });
        } else {
          activityController.completeTask(task.taskId, { message });
        }
      } else {
        activityController.failTask(task.taskId, {
          code: 'RepoConflict',
          message,
          retryable: false,
          details: {
            hasRejected: response.hasRejected,
            hasUnknown,
            refreshFailed: hasRefreshFailure,
          },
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
              lastNotice: message,
            }
          : prev,
      );

      return {
        outcome,
        operationId,
        remoteName: request.remoteName,
        message,
        nextStep,
        refResults: response.refResults,
        summary,
        reconciledTargets: [],
        refreshFailed: hasRefreshFailure,
        refreshError: safeRefreshError,
        needsRecovery,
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
          remoteName: request.remoteName,
          message: abortedBeforeInvokeReason,
          nextStep: null,
          refResults: [],
          summary: summarizeTagPushRefResults([]),
          reconciledTargets: [],
          refreshFailed: false,
          refreshError: null,
          needsRecovery: false,
        };
      }

      const normalized = sanitizeError(normalizeCommandError(err));
      const recovery = inspectWave3ErrorRecovery(normalized);
      const writeOutcome = inspectTagWriteOutcomeError(normalized);
      const partial = extractPartialTagPushErrorDetails(normalized);
      const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);
      const summary = summarizeTagPushRefResults(partial.partialRefResults);
      if (writeOutcome.writeSucceededButRefreshFailed) {
        const formatted = formatTagWriteCompletedRefreshFailed(
          `推送标签到 ${request.remoteName}`,
          normalized,
        );
        if (sameSession) {
          repoOperationState.markRepoNeedsRecovery(
            targetRepoId,
            formatted.message,
            {
              scope: 'working_copy',
              generation: capturedGen,
              requiresRefsConfirmation: true,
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
                kind: 'push',
                refreshFailed: true,
                refreshError: normalized.message,
                lastNotice: formatted.message,
              }
            : prev,
        );
        return {
          outcome: 'all_succeeded',
          operationId,
          remoteName: request.remoteName,
          message: formatted.message,
          nextStep: formatted.nextStep,
          refResults: partial.partialRefResults,
          summary,
          reconciledTargets: partial.reconciledTargets,
          refreshFailed: true,
          refreshError: normalized.message,
          needsRecovery: true,
          error: normalized,
        };
      }
      const isCancelledBeforeStart =
        normalized.code === 'Cancelled' &&
        recovery.clientProcessState === 'not_started' &&
        !partial.remoteWritePossible &&
        partial.partialRefResults.length === 0 &&
        !recovery.needsRecovery;

      if (isCancelledBeforeStart) {
        const msg = '推送标签在启动前已取消，未向远端发送任何数据。';
        if (sameSession) {
          setNotice({
            level: 'warning',
            category: 'cancelled',
            title: '推送标签已取消',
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
          remoteName: request.remoteName,
          message: msg,
          nextStep: null,
          refResults: [],
          summary,
          reconciledTargets: [],
          refreshFailed: false,
          refreshError: null,
          needsRecovery: false,
          error: normalized,
        };
      }

      const isUncertainOrPartial =
        normalized.code === 'Cancelled' ||
        recovery.needsRecovery ||
        partial.remoteWritePossible ||
        partial.partialRefResults.length > 0;
      const msg =
        normalized.code === 'Cancelled'
          ? `推送标签到 ${request.remoteName} 在途取消或中断，远端可能已接收部分标签。${normalized.message}`
          : `[${normalized.code}] ${normalized.message}`;
      const nextStep = isUncertainOrPartial
        ? '请核对下方远端对账结果并点击「刷新恢复」，确认远端实际标签状态后再决定后续操作（禁止自动重试）。'
        : '请检查网络连接、远端权限或 Hook 诊断信息后重试。';

      if (sameSession) {
        if (isUncertainOrPartial) {
          repoOperationState.markRepoNeedsRecovery(targetRepoId, msg, {
            scope: 'working_copy',
            generation: capturedGen,
            requiresRefsConfirmation: true,
          });
        }
        const errToken = nextOpId('sync-err-tag-push');
        tagSyncErrorIdentity(normalized, {
          repoId: targetRepoId,
          selectionGeneration: capturedGen,
          operationId,
          errorToken: errToken,
          kind: 'push',
        });
        setNotice({
          level: normalized.code === 'Cancelled' ? 'warning' : 'error',
          category:
            normalized.code === 'Cancelled'
              ? 'cancelled'
              : partial.partialRefResults.length > 0
                ? 'partial'
                : 'error',
          title:
            normalized.code === 'Cancelled'
              ? '推送标签已取消（远端状态待核实）'
              : partial.partialRefResults.length > 0
                ? '分批推送标签中途失败（部分已推送）'
                : '推送标签失败',
          message: msg,
          nextStep,
          errorCode: normalized.code,
        });
      }

      if (normalized.code === 'Cancelled') {
        activityController.markCancelled(task.taskId, { message: msg });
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
              lastNotice: msg,
            }
          : prev,
      );

      return {
        outcome:
          normalized.code === 'Cancelled' ? 'cancelled_uncertain' : 'failed',
        operationId,
        remoteName: request.remoteName,
        message: msg,
        nextStep,
        refResults: partial.partialRefResults,
        summary,
        reconciledTargets: partial.reconciledTargets,
        refreshFailed: false,
        refreshError: null,
        needsRecovery: isUncertainOrPartial,
        error: normalized,
      };
    } finally {
      channel?.close();
      repoOperationState.deleteSyncChannel(targetRepoId, operationId);
      repoOperationState.deleteSyncTaskBinding(targetRepoId, operationId);
      repoOperationState.clearInFlightSyncOp(targetRepoId, operationId);
    }
  }

  return { pushTags };
}
