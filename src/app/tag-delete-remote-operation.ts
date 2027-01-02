// 主壳 Wave 4B Tags 两阶段远端删除子模块（12E.2 -> repoPrepareTagDeleteRemote / repoTagDeleteRemote）
import {
  ensureTauriInvokeReady,
  isTauriInvokeReady,
  normalizeCommandError,
  repoPrepareTagDeleteRemote,
  repoTagDeleteRemote,
  validatePrepareTagDeleteRemoteRequest,
  validateTagDeleteRemoteRequest,
  type CommandError,
  type OperationIpcChannel,
  type PrepareTagDeleteRemoteRequest,
  type PrepareTagDeleteRemoteResponse,
  type RemoteEntry,
  type RepoSnapshot,
  type SyncStreamFrame,
  type TagDeleteRemoteRequest,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import {
  redactActivityText,
  redactCommandError,
} from '../components/toolbar/Activity.redact';
import {
  createBusyOrModalBlockedError,
  inspectWave3ErrorRecovery,
} from './m12-wave3-recovery';
import { generateUniqueOperationId } from './operation-id';
import { observeReactiveGetter } from './reactive-watch.svelte';
import { createIdleSyncActivityState } from './sync-outcome';
import { createSyncOperationChannel } from './sync-stream-channel';
import {
  formatTagWriteCompletedRefreshFailed,
  getReadOnlyTagReason,
  inspectTagWriteOutcomeError,
  isTagEntryReadOnly,
  resolveEffectiveSinglePushUrl,
  type DeleteTagRemoteInput,
  type PrepareDeleteTagRemoteInput,
  type TagDeleteRemoteExecutionResult,
  type TagDeleteRemoteOutcomeKind,
  type TagOperationsDeps,
} from './tag-operation-types';
import { buildTagRemoteCancelCallback } from './tag-push-operation';

/** 创建标签两阶段远端删除执行器（阶段一纯只读探针 + 阶段二显式二次确认条件删除） */
export function createTagDeleteRemoteOperation(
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
  /** 已一次性消费的准备操作 ID 集合（防止绕过 UI 重复消费同一份远端删除预览，W4B-R1-P1-03） */
  const consumedPrepareKeys = new Set<string>();
  /** 准备完成时绑定的权威远端配置变化单调代次（防异步建通道或提交前 A->B->A 翻转绕过，W4B-R1-P1-03） */
  const preparedRemotesRevisionByKey = new Map<string, number>();

  function recordPreparedRemotesRevision(
    consumeKey: string,
    revision: number,
  ): void {
    preparedRemotesRevisionByKey.set(consumeKey, revision);
    if (preparedRemotesRevisionByKey.size > 512) {
      const oldest = preparedRemotesRevisionByKey.keys().next().value;
      if (typeof oldest === 'string') {
        preparedRemotesRevisionByKey.delete(oldest);
      }
    }
  }

  function markPrepareResultConsumed(consumeKey: string): void {
    consumedPrepareKeys.add(consumeKey);
    preparedRemotesRevisionByKey.delete(consumeKey);
    if (consumedPrepareKeys.size > 512) {
      const oldest = consumedPrepareKeys.values().next().value;
      if (typeof oldest === 'string') {
        consumedPrepareKeys.delete(oldest);
      }
    }
  }

  /** 两阶段删除远端标签第一阶段（纯只读查询远端 OID 与推送地址） */
  async function prepareDeleteTagRemote(
    input: PrepareDeleteTagRemoteInput,
  ): Promise<PrepareTagDeleteRemoteResponse> {
    if (isTagEntryReadOnly(input.tag)) {
      throw sanitizeError({
        code: 'InvalidInput',
        message:
          getReadOnlyTagReason(input.tag) ??
          '该标签包含非 UTF-8 原始字节，属于只读不可写条目，已禁止执行远端删除。',
        retryable: false,
        details: { reason: 'readonly_non_utf8_tag', tagName: input.tag.name },
      });
    }
    const snap = repoStore.snapshot;
    if (snap === null) {
      throw createBusyOrModalBlockedError('当前没有已打开的仓库，无法查询远端标签。');
    }
    if (input.repoId !== undefined && input.repoId !== snap.repoId) {
      throw createBusyOrModalBlockedError('目标仓库已切换，已取消查询远端标签。');
    }
    const targetRepoId = snap.repoId;
    const capturedGen = repoStore.selectionGeneration;
    const operationId =
      input.operationId ?? nextOpId('tag-delete-remote-prepare');
    const request: PrepareTagDeleteRemoteRequest = {
      repoId: targetRepoId,
      remoteName: input.remoteName,
      tagName: input.tag.name,
      operationId,
      authMode: input.authMode ?? 'foregroundInteractive',
    };
    const validation = validatePrepareTagDeleteRemoteRequest(request);
    if (!validation.ok) {
      throw sanitizeError({
        code: 'InvalidInput',
        message: validation.errors.join(' '),
        retryable: false,
        details: { validationErrors: validation.errors },
      });
    }

    try {
      const response = await repoPrepareTagDeleteRemote(request);
      if (!isSameActiveRepoSession(targetRepoId, capturedGen)) {
        throw sanitizeError({
          code: 'StaleState',
          message: '查询远端标签期间活动仓库已切换，结果已作废。',
          retryable: false,
          details: { reason: 'stale_session_after_prepare' },
        });
      }
      if (deps.getCurrentRemotesRevision !== undefined) {
        const liveRemotes = deps.getCurrentRemotes?.();
        const matchedRemote =
          liveRemotes?.find((item) => item.name === response.remoteName) ?? null;
        if (
          liveRemotes === undefined ||
          (matchedRemote !== null &&
            matchedRemote.configFingerprint === response.configFingerprint)
        ) {
          recordPreparedRemotesRevision(
            `${response.repoId}::${response.operationId}`,
            deps.getCurrentRemotesRevision(),
          );
        }
      }
      return response;
    } catch (err) {
      throw sanitizeError(normalizeCommandError(err));
    }
  }

  /** 两阶段删除远端标签第二阶段（强绑定第一阶段探针结果 + 二次确认） */
  async function deleteTagRemote(
    input: DeleteTagRemoteInput,
  ): Promise<TagDeleteRemoteExecutionResult> {
    if (input.confirmDelete !== true) {
      throw sanitizeError({
        code: 'InvalidInput',
        message: '删除远端标签必须经过两阶段预览与显式二次确认，已阻止未确认调用。',
        retryable: false,
        details: { confirmDeleteRequired: true },
      });
    }
    if (isTagEntryReadOnly(input.tag)) {
      throw sanitizeError({
        code: 'InvalidInput',
        message:
          getReadOnlyTagReason(input.tag) ??
          '该标签包含非 UTF-8 原始字节，属于只读不可写条目，已禁止删除远端标签。',
        retryable: false,
        details: { reason: 'readonly_non_utf8_tag', tagName: input.tag.name },
      });
    }

    const { snapshot, capturedGen, initiatedLockSeq } = resolveWriteContext(
      input.repoId,
    );
    const targetRepoId = snapshot.repoId;
    const { prepared } = input;
    const consumeKey = `${prepared.repoId}::${prepared.operationId}`;
    if (consumedPrepareKeys.has(consumeKey)) {
      throw sanitizeError({
        code: 'StaleState',
        message:
          '本次远端删除查询预览已使用并失效，每次删除远端标签都必须重新执行只读查询与二次确认。',
        retryable: true,
        details: {
          reason: 'prepare_delete_remote_already_consumed',
          prepareOperationId: prepared.operationId,
        },
      });
    }
    if (prepared.repoId !== targetRepoId || prepared.tagName !== input.tag.name) {
      throw sanitizeError({
        code: 'StaleState',
        message: '远端删除准备结果与当前仓库或目标标签不一致，请重新查询后再确认。',
        retryable: true,
        details: { reason: 'prepare_delete_remote_mismatch' },
      });
    }
    if (!prepared.existsOnRemote || !prepared.remoteObjectOid) {
      throw sanitizeError({
        code: 'InvalidInput',
        message: `远端 ${prepared.remoteName} 上当前不存在标签 ${prepared.tagName}，无需删除。`,
        retryable: false,
        details: { reason: 'remote_tag_not_found' },
      });
    }

    // W4B-R1-P1-03：统一实时核验当前权威远端列表（优先于静态 currentRemote）、名称、指纹、唯一 Push URL 与准备版本
    const validateRemoteEntryAgainstPrepared = (
      candidate: RemoteEntry | null,
    ): CommandError | null => {
      if (candidate === null) {
        return sanitizeError({
          code: 'StaleState',
          message: `远端 "${prepared.remoteName}" 已不存在或被重命名，原查询预览已失效，请重新查询远端。`,
          retryable: true,
          details: {
            reason: 'prepare_delete_remote_missing',
            remoteName: prepared.remoteName,
          },
        });
      }
      if (candidate.name !== prepared.remoteName) {
        return sanitizeError({
          code: 'StaleState',
          message: `远端名称已变更（准备时为 "${prepared.remoteName}"），原查询预览已失效，请重新查询远端。`,
          retryable: true,
          details: {
            reason: 'prepare_delete_remote_name_mismatch',
            remoteName: prepared.remoteName,
          },
        });
      }
      if (candidate.configFingerprint !== prepared.configFingerprint) {
        return sanitizeError({
          code: 'StaleState',
          message: `远端 "${prepared.remoteName}" 的配置指纹已变化，原查询预览已失效，请重新查询远端。`,
          retryable: true,
          details: {
            reason: 'prepare_delete_remote_fingerprint_drifted',
            remoteName: prepared.remoteName,
          },
        });
      }
      const livePushResolution = resolveEffectiveSinglePushUrl(candidate);
      if (
        !livePushResolution.ok ||
        livePushResolution.pushUrl !== prepared.pushUrl
      ) {
        return sanitizeError({
          code: 'StaleState',
          message: `远端 "${prepared.remoteName}" 的有效推送地址已变化或不再唯一，原查询预览已失效，请重新查询远端。`,
          retryable: true,
          details: {
            reason: 'prepare_delete_remote_push_url_drifted',
            remoteName: prepared.remoteName,
          },
        });
      }
      return null;
    };

    const recordedPrepareRevision =
      preparedRemotesRevisionByKey.get(consumeKey) ?? null;
    const entryRemotesRevision =
      deps.getCurrentRemotesRevision !== undefined
        ? deps.getCurrentRemotesRevision()
        : null;
    const expectedRemotesRevision =
      recordedPrepareRevision ?? entryRemotesRevision;
    let observedAsyncDriftError: CommandError | null = null;

    const verifyPreparedAnchorLive = (options: {
      readonly includeInputCurrentRemote: boolean;
    }): CommandError | null => {
      const liveSnap = repoStore.snapshot;
      if (liveSnap === null || liveSnap.repoId !== targetRepoId) {
        return sanitizeError({
          code: 'StaleState',
          message: '当前活跃仓库已切换或已关闭，原查询预览已失效，请重新查询远端。',
          retryable: true,
          details: { reason: 'prepare_delete_remote_repo_changed' },
        });
      }
      if (prepared.stateVersion !== liveSnap.stateVersion) {
        return sanitizeError({
          code: 'StaleState',
          message: `准备阶段仓库状态版本（v${prepared.stateVersion}）与当前版本（v${liveSnap.stateVersion}）不一致，原查询预览已失效，请重新查询远端。`,
          retryable: true,
          details: {
            reason: 'prepare_delete_remote_state_version_drifted',
            preparedStateVersion: prepared.stateVersion,
            currentStateVersion: liveSnap.stateVersion,
          },
        });
      }
      if (observedAsyncDriftError !== null) {
        return observedAsyncDriftError;
      }
      if (
        expectedRemotesRevision !== null &&
        deps.getCurrentRemotesRevision !== undefined &&
        deps.getCurrentRemotesRevision() !== expectedRemotesRevision
      ) {
        return sanitizeError({
          code: 'StaleState',
          message: `远端 "${prepared.remoteName}" 的权威配置在确认或建通道期间发生过变更，原查询预览已永久作废，请重新查询远端。`,
          retryable: true,
          details: {
            reason: 'prepare_delete_remote_remotes_revision_drifted',
            remoteName: prepared.remoteName,
          },
        });
      }
      if (deps.getCurrentRemotes !== undefined) {
        const liveRemotes = deps.getCurrentRemotes();
        // W4B-R1-P1-03：注入了权威远端列表源但当前值为 null（如旧版本列表被丢弃）时必须 fail-closed 拒绝派发，绝不跳过核验
        if (liveRemotes === null) {
          return sanitizeError({
            code: 'StaleState',
            message: `当前无法取得远端 "${prepared.remoteName}" 的权威配置列表（列表已失效或正在重新加载），原查询预览已作废，请待远端列表就绪后重新查询。`,
            retryable: true,
            details: {
              reason: 'prepare_delete_remote_authoritative_remotes_unavailable',
              remoteName: prepared.remoteName,
            },
          });
        }
        const authoritativeRemote =
          liveRemotes.find((item) => item.name === prepared.remoteName) ?? null;
        const authoritativeErr =
          validateRemoteEntryAgainstPrepared(authoritativeRemote);
        if (authoritativeErr !== null) {
          return authoritativeErr;
        }
      }
      if (
        options.includeInputCurrentRemote &&
        input.currentRemote !== undefined
      ) {
        const inputErr = validateRemoteEntryAgainstPrepared(input.currentRemote);
        if (inputErr !== null) {
          return inputErr;
        }
      }
      if (input.checkPreparedStillValid !== undefined) {
        const dialogDriftReason = input.checkPreparedStillValid();
        if (dialogDriftReason !== null) {
          return sanitizeError({
            code: 'StaleState',
            message: dialogDriftReason,
            retryable: true,
            details: {
              reason: 'prepare_delete_remote_dialog_drift_detected',
              remoteName: prepared.remoteName,
            },
          });
        }
      }
      return null;
    };

    const initialAnchorErr = verifyPreparedAnchorLive({
      includeInputCurrentRemote: true,
    });
    if (initialAnchorErr !== null) {
      // 检测到漂移后永久作废当前预览，防止同版本下指纹回退原值后继续复用
      markPrepareResultConsumed(consumeKey);
      throw initialAnchorErr;
    }

    const operationId = nextOpId('tag-delete-remote');
    const request: TagDeleteRemoteRequest = {
      repoId: targetRepoId,
      remoteName: prepared.remoteName,
      expectedPushUrl: prepared.pushUrl,
      tagName: prepared.tagName,
      expectedRemoteObjectOid: prepared.remoteObjectOid,
      authMode: input.authMode ?? 'foregroundInteractive',
      operationId,
      // W4B-R1-P1-03：严格沿用准备结果绑定版本，严禁替换为实时 snapshot.stateVersion
      expectedStateVersion: prepared.stateVersion,
    };
    const validation = validateTagDeleteRemoteRequest(request);
    if (!validation.ok) {
      throw sanitizeError({
        code: 'InvalidInput',
        message: validation.errors.join(' '),
        retryable: false,
        details: { validationErrors: validation.errors },
      });
    }

    // 校验通过进入实际执行前一次性消费该准备结果，无论后续成功、拒绝、取消或异常均不可复消费
    markPrepareResultConsumed(consumeKey);

    const task = activityController.startTask({
      operationId,
      repoId: targetRepoId,
      selectionGeneration: capturedGen,
      title: `Delete Remote Tag (${request.remoteName}:${request.tagName})`,
      operationType: 'tag_delete_remote',
      cancellable: true,
      backendCancellable: true,
      phase: 'Pushing',
      onCancel: buildTagRemoteCancelCallback(
        deps,
        operationId,
        targetRepoId,
        capturedGen,
        '远端标签删除',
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
      message: `正在从远端 ${request.remoteName} 删除标签 ${request.tagName}…`,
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
    let abortedBeforeInvokeDriftError: CommandError | null = null;
    let stopRemotesObserver: (() => void) | null = null;
    const stopObservingRemotes = (): void => {
      if (stopRemotesObserver !== null) {
        const cleanup = stopRemotesObserver;
        stopRemotesObserver = null;
        cleanup();
      }
    };
    repoOperationState.setInFlightSyncOp(targetRepoId, operationId);

    try {
      // W4B-R1-P1-03：在异步 createChannel() 等待期间持续观察权威远端列表与单调代次，
      // 捕获任何完整 A->B->A 翻转或权威列表变为 null 的瞬态漂移并永久置位拦截。
      if (
        deps.getCurrentRemotes !== undefined ||
        deps.getCurrentRemotesRevision !== undefined
      ) {
        stopRemotesObserver = observeReactiveGetter(
          () => ({
            remotes: deps.getCurrentRemotes?.(),
            revision: deps.getCurrentRemotesRevision?.(),
          }),
          (observed) => {
            if (observedAsyncDriftError !== null) {
              return;
            }
            if (
              expectedRemotesRevision !== null &&
              observed.revision !== undefined &&
              observed.revision !== expectedRemotesRevision
            ) {
              observedAsyncDriftError = sanitizeError({
                code: 'StaleState',
                message: `远端 "${prepared.remoteName}" 的权威配置在异步建通道期间发生过变更，原查询预览已永久作废，请重新查询远端。`,
                retryable: true,
                details: {
                  reason: 'prepare_delete_remote_remotes_revision_drifted',
                  remoteName: prepared.remoteName,
                },
              });
              return;
            }
            if (deps.getCurrentRemotes !== undefined) {
              if (observed.remotes === null || observed.remotes === undefined) {
                observedAsyncDriftError = sanitizeError({
                  code: 'StaleState',
                  message: `当前无法取得远端 "${prepared.remoteName}" 的权威配置列表（列表已失效或正在重新加载），原查询预览已作废，请待远端列表就绪后重新查询。`,
                  retryable: true,
                  details: {
                    reason:
                      'prepare_delete_remote_authoritative_remotes_unavailable',
                    remoteName: prepared.remoteName,
                  },
                });
                return;
              }
              const matched =
                observed.remotes.find(
                  (item) => item.name === prepared.remoteName,
                ) ?? null;
              const driftErr = validateRemoteEntryAgainstPrepared(matched);
              if (driftErr !== null) {
                observedAsyncDriftError = driftErr;
              }
            }
          },
        );
      }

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
          ? '当前仓库会话或选择代次已变更，已取消删除远端标签。'
          : repoOperationState.isRepoNeedsRecovery(targetRepoId, capturedGen)
            ? '当前仓库处于待恢复状态，已阻止删除远端标签。'
            : repoOperationState.hasOtherInFlightOp(targetRepoId, operationId)
              ? '当前仓库存在其他在途操作，已阻止删除远端标签。'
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
          tagName: request.tagName,
          message: initialBlock,
          nextStep: null,
          refResult: null,
          refreshFailed: false,
          refreshError: null,
          needsRecovery: false,
        };
      }

      const initialAnchorDrift = verifyPreparedAnchorLive({
        includeInputCurrentRemote: false,
      });
      if (initialAnchorDrift !== null) {
        markPrepareResultConsumed(consumeKey);
        abortedBeforeInvokeDriftError = initialAnchorDrift;
        throw initialAnchorDrift;
      }

      const boundChannel = channel;
      const response = await repoTagDeleteRemote(request, boundChannel, {
        beforeInvoke: () => {
          const reason = getBlockReason();
          if (reason !== null) {
            abortedBeforeInvokeReason = reason;
            return false;
          }
          // W4B-R1-P1-03：最终派发 IPC 前同步重读权威远端列表、变化代次与仓库版本，核验名称/指纹/唯一 Push URL/准备版本（空列表 fail-closed）
          const finalAnchorDrift = verifyPreparedAnchorLive({
            includeInputCurrentRemote: false,
          });
          if (finalAnchorDrift !== null) {
            markPrepareResultConsumed(consumeKey);
            abortedBeforeInvokeDriftError = finalAnchorDrift;
            return false;
          }
          // 即将派发真实删除 IPC，停止建通道前漂移观察器避免写后刷新干扰
          stopObservingRemotes();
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
      const isUnknownStatus = response.refResult.status === 'Unknown';
      const needsRecovery = hasRefreshFailure || isUnknownStatus;
      const safeRefreshError =
        typeof response.refreshError === 'string' &&
        response.refreshError.trim().length > 0
          ? redactText(response.refreshError.trim())
          : null;

      if (sameSession) {
        if (needsRecovery) {
          repoOperationState.markRepoNeedsRecovery(
            targetRepoId,
            safeRefreshError ??
              `删除远端标签 ${request.remoteName}:${request.tagName} 后状态未知或刷新失败，请先刷新核对。`,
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

      const outcome: TagDeleteRemoteOutcomeKind = response.deleted
        ? 'deleted'
        : 'rejected';
      const message = response.deleted
        ? `已从远端 ${response.remoteName} 删除标签 ${response.tagName}（本地标签未受影响）。`
        : `未能从远端 ${response.remoteName} 删除标签 ${response.tagName}（状态：${response.refResult.status}${response.refResult.reason ? `，原因：${response.refResult.reason}` : ''}）。`;
      const nextStep = needsRecovery
        ? '请点击顶部「刷新恢复」并重新查询远端核对标签实际状态。'
        : !response.deleted
          ? '远端标签对象可能已发生变化（租约保护已拦截），请重新查询远端确认后再操作。'
          : null;

      if (sameSession) {
        setNotice({
          level: response.deleted
            ? hasRefreshFailure
              ? 'warning'
              : 'success'
            : 'warning',
          category: response.deleted
            ? hasRefreshFailure
              ? 'partial'
              : 'success'
            : 'rejected',
          title: response.deleted
            ? hasRefreshFailure
              ? '远端标签已删除（刷新未完成）'
              : '已删除远端标签'
            : '删除远端标签被拒绝或未完成',
          message,
          nextStep,
        });
      }

      // W4B-R2-P1-02：已确认删除成功但写后刷新失败时，Activity 记为 completed 并明确附带刷新失败警告，
      // 同时保留恢复锁；仅被拒绝或未知结果继续独立记为失败。
      if (response.deleted && !isUnknownStatus) {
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
            deleted: response.deleted,
            refStatus: response.refResult.status,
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
        remoteName: response.remoteName,
        tagName: response.tagName,
        message,
        nextStep,
        refResult: response.refResult,
        refreshFailed: hasRefreshFailure,
        refreshError: safeRefreshError,
        needsRecovery,
        response,
      };
    } catch (err) {
      if (abortedBeforeInvokeDriftError !== null) {
        channel?.close();
        channel = null;
        activityController.markCancelled(task.taskId, {
          message: abortedBeforeInvokeDriftError.message,
        });
        repoOperationState.updateRepoSyncActivity(targetRepoId, (prev) =>
          prev.operationId === operationId
            ? previousSyncActivity !== undefined && !previousSyncActivity.active
              ? { ...previousSyncActivity }
              : createIdleSyncActivityState()
            : prev,
        );
        throw abortedBeforeInvokeDriftError;
      }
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
          tagName: request.tagName,
          message: abortedBeforeInvokeReason,
          nextStep: null,
          refResult: null,
          refreshFailed: false,
          refreshError: null,
          needsRecovery: false,
        };
      }

      const normalized = sanitizeError(normalizeCommandError(err));
      const recovery = inspectWave3ErrorRecovery(normalized);
      const writeOutcome = inspectTagWriteOutcomeError(normalized);
      const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);
      if (writeOutcome.writeSucceededButRefreshFailed) {
        const formatted = formatTagWriteCompletedRefreshFailed(
          `删除远端标签 ${request.remoteName}:${request.tagName}`,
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
          outcome: 'deleted',
          operationId,
          remoteName: request.remoteName,
          tagName: request.tagName,
          message: formatted.message,
          nextStep: formatted.nextStep,
          refResult: null,
          refreshFailed: true,
          refreshError: normalized.message,
          needsRecovery: true,
          error: normalized,
        };
      }
      const isCancelledBeforeStart =
        normalized.code === 'Cancelled' &&
        recovery.clientProcessState === 'not_started' &&
        !recovery.remoteWritePossible &&
        !recovery.needsRecovery;

      if (isCancelledBeforeStart) {
        const msg = '删除远端标签在启动前已取消，远端标签未被修改。';
        if (sameSession) {
          setNotice({
            level: 'warning',
            category: 'cancelled',
            title: '删除远端标签已取消',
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
          tagName: request.tagName,
          message: msg,
          nextStep: null,
          refResult: null,
          refreshFailed: false,
          refreshError: null,
          needsRecovery: false,
          error: normalized,
        };
      }

      const isUncertain =
        normalized.code === 'Cancelled' ||
        recovery.needsRecovery ||
        recovery.remoteWritePossible;
      const msg =
        normalized.code === 'Cancelled'
          ? `删除远端标签 ${request.remoteName}:${request.tagName} 在途取消或中断，远端状态不确定。${normalized.message}`
          : `[${normalized.code}] ${normalized.message}`;
      const nextStep = isUncertain
        ? '已锁定写入口，请点击「刷新恢复」并重新查询远端核对标签是否已被删除（禁止自动重试）。'
        : '请重新查询远端标签对象 OID 或检查远端写入权限后重试。';

      if (sameSession) {
        if (isUncertain) {
          repoOperationState.markRepoNeedsRecovery(targetRepoId, msg, {
            scope: 'working_copy',
            generation: capturedGen,
            requiresRefsConfirmation: true,
          });
        }
        setNotice({
          level: normalized.code === 'Cancelled' ? 'warning' : 'error',
          category: normalized.code === 'Cancelled' ? 'cancelled' : 'error',
          title:
            normalized.code === 'Cancelled'
              ? '删除远端标签已取消（远端状态不确定）'
              : '删除远端标签失败',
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
        tagName: request.tagName,
        message: msg,
        nextStep,
        refResult: null,
        refreshFailed: false,
        refreshError: null,
        needsRecovery: isUncertain,
        error: normalized,
      };
    } finally {
      stopObservingRemotes();
      channel?.close();
      repoOperationState.deleteSyncChannel(targetRepoId, operationId);
      repoOperationState.deleteSyncTaskBinding(targetRepoId, operationId);
      repoOperationState.clearInFlightSyncOp(targetRepoId, operationId);
    }
  }

  return {
    prepareDeleteTagRemote,
    deleteTagRemote,
  };
}
