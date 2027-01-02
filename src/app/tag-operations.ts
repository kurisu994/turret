// 主壳 Wave 4B Tags 本地写操作编排与统一门面（12E.2）：
// - 本地操作：createTag / checkoutTag（强传 expectedTargetOid）/ deleteTagLocal；
// - 远端同步操作委托至 tag-remote-operations.ts；公共类型与纯解析委托至 tag-operation-types.ts。
import {
  normalizeCommandError,
  repoTagCreate,
  repoTagDeleteLocal,
  validateTagCreateRequest,
  validateTagDeleteLocalRequest,
  type BranchOperationResponse,
  type CommandError,
  type RepoSnapshot,
  type TagCreateRequest,
  type TagDeleteLocalRequest,
  type TagEntry,
} from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import {
  redactActivityText,
  redactCommandError,
} from '../components/toolbar/Activity.redact';
import {
  createBusyOrModalBlockedError,
  createRecoveryBlockedError,
  inspectWave3ErrorRecovery,
} from './m12-wave3-recovery';
import { generateUniqueOperationId } from './operation-id';
import {
  NON_UTF8_TAG_DISPLAY_PREFIX,
  NON_UTF8_TAG_DISPLAY_SUFFIX,
  extractPartialTagPushErrorDetails,
  formatTagWriteCompletedRefreshFailed,
  getReadOnlyTagReason,
  inspectTagWriteOutcomeError,
  isTagEntryReadOnly,
  isUnwritableNonUtf8TagName,
  summarizeTagPushRefResults,
  type CreateTagInput,
  type DeleteTagLocalInput,
  type DeleteTagRemoteInput,
  type PartialTagPushErrorDetails,
  type PrepareDeleteTagRemoteInput,
  type PushTagsInput,
  type TagCreateExecutionResult,
  type TagDeleteLocalExecutionResult,
  type TagDeleteRemoteExecutionResult,
  type TagDeleteRemoteOutcomeKind,
  type TagKnownOutcome,
  type TagOperationsDeps,
  type TagPushExecutionOutcomeKind,
  type TagPushExecutionResult,
  type TagPushOutcomeSummary,
  type TagPushReconciledTarget,
  type TagWriteErrorInspection,
} from './tag-operation-types';
import { createTagRemoteOperations } from './tag-remote-operations';

export {
  NON_UTF8_TAG_DISPLAY_PREFIX,
  NON_UTF8_TAG_DISPLAY_SUFFIX,
  extractPartialTagPushErrorDetails,
  formatTagWriteCompletedRefreshFailed,
  getReadOnlyTagReason,
  inspectTagWriteOutcomeError,
  isTagEntryReadOnly,
  isUnwritableNonUtf8TagName,
  summarizeTagPushRefResults,
  type CreateTagInput,
  type DeleteTagLocalInput,
  type DeleteTagRemoteInput,
  type PartialTagPushErrorDetails,
  type PrepareDeleteTagRemoteInput,
  type PushTagsInput,
  type TagCreateExecutionResult,
  type TagDeleteLocalExecutionResult,
  type TagDeleteRemoteExecutionResult,
  type TagDeleteRemoteOutcomeKind,
  type TagKnownOutcome,
  type TagOperationsDeps,
  type TagPushExecutionOutcomeKind,
  type TagPushExecutionResult,
  type TagPushOutcomeSummary,
  type TagPushReconciledTarget,
  type TagWriteErrorInspection,
};

/** 创建主壳 Tags 本地与远端操作编排控制器 */
export function createTagOperations(deps: TagOperationsDeps) {
  const {
    activityController,
    repoOperationState,
    invokeCancelBackendOperation,
    executeCheckoutRef,
    isSameActiveRepoSession,
    rescanRepoSnapshot,
    loadRefsForActiveRepo,
    loadTagsForActiveRepo,
    syncStoresAfterSnapshotApplied,
    bumpHistoryRefreshSeq,
    setNotice,
  } = deps;
  const sanitizeError = deps.sanitizeToolbarError ?? redactCommandError;
  const redactText = deps.redactActivityText ?? redactActivityText;
  const nextOpId = deps.nextOperationId ?? generateUniqueOperationId;

  function resolveActiveSnapshotForTagWrite(explicitRepoId?: string): {
    readonly snapshot: RepoSnapshot;
    readonly capturedGen: number;
    readonly initiatedLockSeq: number;
  } {
    const snap = repoStore.snapshot;
    if (snap === null) {
      throw createBusyOrModalBlockedError('当前没有已打开的仓库，无法执行标签操作。');
    }
    if (explicitRepoId !== undefined && explicitRepoId !== snap.repoId) {
      throw createBusyOrModalBlockedError('目标仓库已切换，已取消本次标签操作。');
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

  /** 创建本地标签（轻量 / 附注 / 签名附注，强绑定 expectedTargetOid，12E.2 -> repoTagCreate） */
  async function createTag(
    input: CreateTagInput,
  ): Promise<TagCreateExecutionResult> {
    const { snapshot, capturedGen, initiatedLockSeq } =
      resolveActiveSnapshotForTagWrite(input.repoId);
    const targetRepoId = snapshot.repoId;
    if (
      input.expectedStateVersion !== undefined &&
      input.expectedStateVersion !== snapshot.stateVersion
    ) {
      throw sanitizeError({
        code: 'StaleState',
        message: `确认创建标签时的仓库状态版本已变化（确认 v${input.expectedStateVersion}，当前 v${snapshot.stateVersion}），请重新确认目标后再创建。`,
        retryable: true,
        details: {
          reason: 'stale_create_tag_state_version',
          expectedStateVersion: input.expectedStateVersion,
          currentStateVersion: snapshot.stateVersion,
        },
      });
    }
    const operationId = nextOpId('tag-create');
    const isAnnotated = input.kind === 'Annotated';
    const sign = isAnnotated && input.sign === true;
    const trimmedSigningKey =
      sign &&
      typeof input.signingKey === 'string' &&
      input.signingKey.trim().length > 0
        ? input.signingKey.trim()
        : null;

    const request: TagCreateRequest = {
      repoId: targetRepoId,
      name: input.name,
      targetRef: input.targetRef,
      expectedTargetOid: input.expectedTargetOid,
      kind: input.kind,
      ...(isAnnotated ? { message: input.message ?? '' } : {}),
      sign,
      ...(trimmedSigningKey !== null ? { signingKey: trimmedSigningKey } : {}),
      operationId,
      expectedStateVersion: input.expectedStateVersion ?? snapshot.stateVersion,
    };

    const validation = validateTagCreateRequest(request);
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
      title: `Create Tag (${request.name})`,
      operationType: 'tag_create',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const response = await repoTagCreate(request);
      const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);
      const hasRefreshFailure = response.refreshFailed === true;
      const safeRefreshError =
        typeof response.refreshError === 'string' &&
        response.refreshError.trim().length > 0
          ? redactText(response.refreshError.trim())
          : null;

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
        if (hasRefreshFailure) {
          repoOperationState.markRepoNeedsRecovery(
            targetRepoId,
            safeRefreshError ??
              `标签 ${response.createdTagName} 已创建，但写后刷新标签元数据失败，请刷新恢复。`,
            {
              scope: 'working_copy',
              generation: capturedGen,
              requiresRefsConfirmation: true,
            },
          );
        } else if (snapshotApplied) {
          repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
            scope: 'working_copy',
            generation: capturedGen,
            minLockSeq: initiatedLockSeq,
          });
        }

        bumpHistoryRefreshSeq();
        void loadRefsForActiveRepo(targetRepoId, capturedGen, {
          invalidateHistoryOnRefChange: true,
        });
        void loadTagsForActiveRepo(targetRepoId, capturedGen);

        const kindText = request.kind === 'Annotated' ? '附注标签' : '轻量标签';
        const message = hasRefreshFailure
          ? `已创建${kindText} ${response.createdTagName}，但写后刷新标签元信息失败：${safeRefreshError ?? '请手动刷新恢复'}。`
          : `已在提交 ${request.expectedTargetOid.slice(0, 7)} 上创建${kindText} ${response.createdTagName}。`;
        setNotice({
          level: hasRefreshFailure ? 'warning' : 'success',
          category: hasRefreshFailure ? 'partial' : 'success',
          title: hasRefreshFailure ? '标签已创建（刷新未完成）' : '已创建标签',
          message,
          nextStep: hasRefreshFailure
            ? '请点击顶部「刷新恢复」同步最新标签列表。'
            : null,
        });
        activityController.completeTask(task.taskId, { message });
      } else {
        activityController.completeTask(task.taskId, {
          message: `已创建标签 ${response.createdTagName}`,
        });
      }

      return {
        response,
        snapshotApplied,
        refreshFailed: hasRefreshFailure,
        refreshError: safeRefreshError,
      };
    } catch (err) {
      const normalized = sanitizeError(normalizeCommandError(err));
      const recovery = inspectWave3ErrorRecovery(normalized);
      const writeOutcome = inspectTagWriteOutcomeError(normalized);
      const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);
      if (writeOutcome.writeSucceededButRefreshFailed) {
        // W4B-R1-P1-06：已确认写入成功但写后重扫失败 -> 明确告知“操作已完成，刷新失败”，保留恢复锁，绝不调用 failTask
        const formatted = formatTagWriteCompletedRefreshFailed(
          `创建标签 ${request.name}`,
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
        throw normalized;
      }
      if (normalized.code === 'Cancelled' && !recovery.needsRecovery) {
        if (sameSession) {
          void rescanRepoSnapshot(targetRepoId).catch(() => {});
          void loadTagsForActiveRepo(targetRepoId, capturedGen);
          void loadRefsForActiveRepo(targetRepoId, capturedGen);
          setNotice({
            level: 'warning',
            category: 'cancelled',
            title: '创建标签已取消',
            message: `创建标签 ${request.name} 已取消。`,
            nextStep: null,
            errorCode: 'Cancelled',
          });
        }
        activityController.markCancelled(task.taskId, {
          stateVersion: normalized.latestStateVersion ?? null,
        });
        throw normalized;
      }
      if (sameSession) {
        if (recovery.needsRecovery) {
          repoOperationState.markRepoNeedsRecovery(
            targetRepoId,
            `创建标签 ${request.name} 写后状态不确定：${normalized.message}`,
            {
              scope: 'working_copy',
              generation: capturedGen,
              requiresRefsConfirmation: true,
            },
          );
        }
        setNotice({
          level: 'error',
          category: 'error',
          title: '创建标签失败',
          message: `[${normalized.code}] ${normalized.message}`,
          nextStep:
            normalized.code === 'StaleState'
              ? '目标提交指向或仓库状态已变化，请刷新后重新确认。'
              : null,
          errorCode: normalized.code,
        });
      }
      activityController.failTask(task.taskId, normalized);
      throw normalized;
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  /** 安全检出本地标签：拦截非 UTF-8 不可写标签，并严格透传 expectedTargetOid 防错检出（12E.2） */
  async function checkoutTag(
    tag: TagEntry,
  ): Promise<BranchOperationResponse | null> {
    if (isTagEntryReadOnly(tag)) {
      const reason =
        getReadOnlyTagReason(tag) ??
        '该标签为只读不可写条目，已禁止执行检出操作。';
      const err: CommandError = {
        code: 'InvalidInput',
        message: reason,
        retryable: false,
        details: { reason: 'readonly_non_utf8_tag', tagName: tag.name },
      };
      setNotice({
        level: 'warning',
        category: 'rejected',
        title: '已禁止检出只读标签',
        message: reason,
        nextStep: null,
        errorCode: 'InvalidInput',
      });
      throw err;
    }
    const targetOid = tag.targetOid.trim();
    if (targetOid.length === 0) {
      throw sanitizeError({
        code: 'InvalidInput',
        message: `标签 ${tag.name} 缺少有效的目标提交 OID，无法安全检出。`,
        retryable: false,
        details: { tagName: tag.name },
      });
    }
    const fullRef = tag.fullName.startsWith('refs/tags/')
      ? tag.fullName
      : `refs/tags/${tag.name}`;
    return await executeCheckoutRef(fullRef, {
      rethrowError: false,
      expectedTargetOid: targetOid,
    });
  }

  /** 删除本地标签（严格仅删本地 refs/tags/<name>，绝不触碰远端或同名分支，12E.2 -> repoTagDeleteLocal） */
  async function deleteTagLocal(
    input: DeleteTagLocalInput,
  ): Promise<TagDeleteLocalExecutionResult> {
    if (input.confirmDelete !== true) {
      throw sanitizeError({
        code: 'InvalidInput',
        message: '删除本地标签需要用户显式二次确认，已阻止未确认调用。',
        retryable: false,
        details: { confirmDeleteRequired: true },
      });
    }
    if (isTagEntryReadOnly(input.tag)) {
      throw sanitizeError({
        code: 'InvalidInput',
        message:
          getReadOnlyTagReason(input.tag) ??
          '该标签包含非 UTF-8 原始字节，属于只读不可写条目，已禁止删除。',
        retryable: false,
        details: { reason: 'readonly_non_utf8_tag', tagName: input.tag.name },
      });
    }

    const { snapshot, capturedGen, initiatedLockSeq } =
      resolveActiveSnapshotForTagWrite(input.repoId);
    const targetRepoId = snapshot.repoId;
    const operationId = nextOpId('tag-delete-local');
    const request: TagDeleteLocalRequest = {
      repoId: targetRepoId,
      name: input.tag.name,
      expectedObjectOid: input.tag.objectOid,
      operationId,
      expectedStateVersion: snapshot.stateVersion,
    };
    const validation = validateTagDeleteLocalRequest(request);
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
      title: `Delete Local Tag (${request.name})`,
      operationType: 'tag_delete_local',
      cancellable: true,
      backendCancellable: true,
      onCancel: () => invokeCancelBackendOperation(operationId, targetRepoId),
      select: false,
    });

    repoOperationState.setInFlightWriteOp(targetRepoId, operationId);
    try {
      const response = await repoTagDeleteLocal(request);
      const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);
      const snapshotApplied =
        sameSession &&
        repoStore.applySnapshot(response.snapshot, { generation: capturedGen });

      if (sameSession) {
        if (snapshotApplied) {
          syncStoresAfterSnapshotApplied(response.snapshot, false, {
            skipRefsReload: true,
            skipRemotesReload: true,
            skipTagsReload: true,
          });
          repoOperationState.clearRepoNeedsRecovery(targetRepoId, {
            scope: 'working_copy',
            generation: capturedGen,
            minLockSeq: initiatedLockSeq,
          });
        }
        bumpHistoryRefreshSeq();
        void loadRefsForActiveRepo(targetRepoId, capturedGen, {
          invalidateHistoryOnRefChange: true,
        });
        void loadTagsForActiveRepo(targetRepoId, capturedGen);

        const message = `已删除本地标签 ${response.deletedTagName}（仅影响本地仓库，未修改任何远端）。`;
        setNotice({
          level: 'success',
          category: 'success',
          title: '已删除本地标签',
          message,
          nextStep: null,
        });
        activityController.completeTask(task.taskId, { message });
      } else {
        activityController.completeTask(task.taskId, {
          message: `已删除本地标签 ${response.deletedTagName}`,
        });
      }

      return { response, snapshotApplied };
    } catch (err) {
      const normalized = sanitizeError(normalizeCommandError(err));
      const recovery = inspectWave3ErrorRecovery(normalized);
      const writeOutcome = inspectTagWriteOutcomeError(normalized);
      const sameSession = isSameActiveRepoSession(targetRepoId, capturedGen);
      if (writeOutcome.writeSucceededButRefreshFailed) {
        // W4B-R1-P1-06：本地标签已确认删除但写后重扫失败 -> 明确展示“操作已完成，刷新失败”，保留恢复锁，不调用 failTask
        const formatted = formatTagWriteCompletedRefreshFailed(
          `删除本地标签 ${request.name}`,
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
        throw normalized;
      }
      if (sameSession) {
        if (recovery.needsRecovery) {
          repoOperationState.markRepoNeedsRecovery(
            targetRepoId,
            `删除本地标签 ${request.name} 写后状态不确定：${normalized.message}`,
            {
              scope: 'working_copy',
              generation: capturedGen,
              requiresRefsConfirmation: true,
            },
          );
        }
        setNotice({
          level: normalized.code === 'Cancelled' ? 'warning' : 'error',
          category: normalized.code === 'Cancelled' ? 'cancelled' : 'error',
          title:
            normalized.code === 'Cancelled'
              ? '删除本地标签已取消'
              : '删除本地标签失败',
          message: `[${normalized.code}] ${normalized.message}`,
          nextStep:
            normalized.code === 'StaleState'
              ? '本地标签对象已变化，请刷新标签列表后再确认。'
              : null,
          errorCode: normalized.code,
        });
      }
      if (normalized.code === 'Cancelled') {
        activityController.markCancelled(task.taskId, {
          stateVersion: normalized.latestStateVersion ?? null,
        });
      } else {
        activityController.failTask(task.taskId, normalized);
      }
      throw normalized;
    } finally {
      repoOperationState.clearInFlightWriteOp(targetRepoId, operationId);
    }
  }

  const remoteTagOps = createTagRemoteOperations(
    deps,
    resolveActiveSnapshotForTagWrite,
  );

  return {
    createTag,
    checkoutTag,
    deleteTagLocal,
    pushTags: remoteTagOps.pushTags,
    prepareDeleteTagRemote: remoteTagOps.prepareDeleteTagRemote,
    deleteTagRemote: remoteTagOps.deleteTagRemote,
  };
}

/** Tags 操作控制器类型 */
export type TagOperations = ReturnType<typeof createTagOperations>;
