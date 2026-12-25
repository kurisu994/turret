// AI 流式协议处理器：请求身份签发、流会话开启、帧接收与回放、手改优先、预览采纳与上下文变更作废

import type { AiCommitMode, IpcStreamFrame } from '$lib/ipc';
import { normalizeAndSanitizeError, sanitizeAiErrorMessage } from './ai-redaction';
import {
  parseReplayStreamFramesJson,
  validateActiveStreamFrame,
} from './ai-stream-frame';
import type { AiStreamSession } from './ai-stream-session.svelte';
import type {
  AiStreamCancelCallback,
  AiStreamFrameContext,
  AiStreamIdentity,
} from './ai-types';
import { parseCommitMessagePreview } from './commit-message';
import { isIpcStreamFrame } from './ipc-adapter';
import {
  allocateAiRequestSeq,
  generateUniqueEntropy,
  isFiniteNumber,
  normalizeOid,
} from './primitives';

/**
 * 创建 AI 流式协议控制器：
 * 在 `AiStreamSession` 状态容器之上实现流式身份签发、帧校验与消费、JSON 回放、预览采纳及切仓/手改/HEAD 漂移响应。
 */
export function createAiStreamProtocol(sessionStore: AiStreamSession) {
  const { registry, host } = sessionStore;

  /** 签发全新的全局唯一 AI 流式请求身份（模块级单调序列 + 实例标识 + 随机熵，P1-16） */
  function issueAiStreamIdentity(params: {
    repoId?: string;
    indexVersion: number;
    draftRevision?: number;
    commitMode?: AiCommitMode;
    baseOid?: string | null;
    windowId?: string;
  }): AiStreamIdentity | null {
    const targetRepoId = params.repoId ?? host.getRepoId();
    if (
      targetRepoId === null ||
      targetRepoId.trim().length === 0 ||
      !isFiniteNumber(params.indexVersion)
    ) {
      return null;
    }
    const targetRevision = params.draftRevision ?? host.getDraftSnapshot().draftRevision;
    if (!isFiniteNumber(targetRevision)) {
      return null;
    }
    const aiRequestSeq = allocateAiRequestSeq();
    const entropy = generateUniqueEntropy();
    const suffix = `${targetRepoId}-${host.storeInstanceId}-${host.getRepoSwitchGeneration()}-${sessionStore.streamSessionGeneration + 1}-${aiRequestSeq}-${entropy}`;
    return {
      requestId: `ai-req-${suffix}`,
      operationId: `op-ai-${suffix}`,
      repoId: targetRepoId,
      indexVersion: params.indexVersion,
      draftRevision: targetRevision,
      ...(params.commitMode !== undefined ? { commitMode: params.commitMode } : {}),
      ...(params.baseOid !== undefined ? { baseOid: params.baseOid } : {}),
      ...(params.windowId !== undefined ? { windowId: params.windowId } : {}),
    };
  }

  /** 开启新的 AI 流式预览会话（不清空用户原草稿；递增本地会话代际并拒绝复用历史 requestId） */
  function beginAiStream(
    identity: AiStreamIdentity,
    onCancel?: AiStreamCancelCallback,
  ): boolean {
    if (
      host.isDisposed() ||
      identity.requestId.trim().length === 0 ||
      identity.operationId.trim().length === 0 ||
      identity.repoId.trim().length === 0 ||
      !isFiniteNumber(identity.indexVersion) ||
      !isFiniteNumber(identity.draftRevision)
    ) {
      return false;
    }

    if (registry.seenRequestIds.has(identity.requestId)) {
      return false;
    }

    const currentRepoId = host.getRepoId();
    if (currentRepoId !== null && currentRepoId !== identity.repoId) {
      return false;
    }
    const currentWindowId = host.getWindowId();
    if (
      identity.windowId !== undefined &&
      identity.windowId.trim().length > 0 &&
      identity.windowId.trim() !== currentWindowId
    ) {
      return false;
    }

    const repoCtx = host.getRepoStreamContext();
    const draft = host.getDraftSnapshot();
    if (
      repoCtx.knownIndexVersion !== null &&
      identity.indexVersion < repoCtx.knownIndexVersion
    ) {
      return false;
    }
    if (identity.draftRevision !== draft.draftRevision) {
      return false;
    }
    const currentMode: AiCommitMode = repoCtx.amend ? 'amend' : 'normal';
    if (identity.commitMode !== undefined && identity.commitMode !== currentMode) {
      return false;
    }

    const normalizedIdentityBaseOid =
      identity.baseOid !== undefined ? normalizeOid(identity.baseOid) : undefined;
    if (
      normalizedIdentityBaseOid !== undefined &&
      !host.isBaseOidMatchingCurrentContext(normalizedIdentityBaseOid)
    ) {
      return false;
    }

    if (sessionStore.streamPhase === 'streaming') {
      sessionStore.terminateActiveStream('superseded');
    }

    host.bindRepoAndIndexForStream(identity.repoId, identity.indexVersion);

    const boundIdentity: AiStreamIdentity = {
      requestId: identity.requestId,
      operationId: identity.operationId,
      repoId: identity.repoId,
      indexVersion: identity.indexVersion,
      draftRevision: identity.draftRevision,
      ...(identity.commitMode !== undefined ? { commitMode: identity.commitMode } : {}),
      ...(identity.baseOid !== undefined ? { baseOid: identity.baseOid } : {}),
      ...(identity.windowId !== undefined ? { windowId: identity.windowId } : {}),
    };

    const resolvedHasBaseOid =
      normalizedIdentityBaseOid !== undefined ||
      repoCtx.hasKnownHeadOid ||
      (repoCtx.amend && repoCtx.hasAmendBaselineHead);
    const resolvedBaseOid =
      normalizedIdentityBaseOid !== undefined
        ? normalizedIdentityBaseOid
        : host.resolveAiBaseOid();

    const latestDraft = host.getDraftSnapshot();
    sessionStore.openStreamState({
      identity: boundIdentity,
      amend: repoCtx.amend,
      commitMode: identity.commitMode ?? currentMode,
      baseOid: resolvedBaseOid,
      hasBaseOid: resolvedHasBaseOid,
      headOid: repoCtx.hasKnownHeadOid ? repoCtx.knownHeadOid : null,
      hasHeadOid: repoCtx.hasKnownHeadOid,
      windowId:
        identity.windowId && identity.windowId.trim().length > 0
          ? identity.windowId.trim()
          : currentWindowId,
      preGenerationDraft: {
        subject: latestDraft.subject,
        body: latestDraft.body,
        draftRevision: latestDraft.draftRevision,
      },
      onCancel: onCancel ?? null,
    });
    return true;
  }

  /** 为当前活跃流式会话绑定永久附带本地会话代际的帧接收闭包；会话中止或切换后永久失效 */
  function createSessionFrameHandler(): (
    frame: IpcStreamFrame,
    context?: Omit<AiStreamFrameContext, 'sessionGeneration'>,
  ) => boolean {
    const boundGeneration = sessionStore.getTransportGuardState().activeStreamSessionGen;
    return (frame, context) => {
      if (boundGeneration <= 0) {
        return false;
      }
      return applyStreamFrame(frame, {
        ...context,
        sessionGeneration: boundGeneration,
      });
    };
  }

  /** 喂入单帧后端 `IpcStreamFrame`；严格校验会话代际、双 ID、上下文归属、严格递增 seq 与唯一终态 */
  function applyStreamFrame(
    frame: IpcStreamFrame,
    context?: AiStreamFrameContext,
  ): boolean {
    // 10I P0-09：归属处于 in_flight 且已开启 discardPreview 的取消竞态请求时，丢弃增量并仅收口真实终态帧
    if (isIpcStreamFrame(frame)) {
      const candidateReqId =
        frame.kind === 'progress' ? (frame.requestId ?? null) : frame.requestId;
      if (candidateReqId !== null) {
        const discardedSession = registry.trackedSessions.get(candidateReqId);
        if (
          discardedSession !== undefined &&
          discardedSession.discardPreview &&
          discardedSession.dispatchState === 'in_flight'
        ) {
          return registry.handleDiscardedInFlightFrame(discardedSession, frame);
        }
      }
    }

    const guard = sessionStore.getTransportGuardState();
    const repoCtx = host.getRepoStreamContext();
    const draft = host.getDraftSnapshot();
    const isValid = validateActiveStreamFrame(
      frame,
      {
        activeStream: guard.activeStream,
        streamPhase: guard.streamPhase,
        terminalSeen: guard.terminalSeen,
        activeStreamSessionGen: guard.activeStreamSessionGen,
        hasTerminalForActive:
          guard.activeStream !== null &&
          registry.requestTerminals.has(guard.activeStream.requestId),
        repoId: host.getRepoId(),
        windowId: host.getWindowId(),
        activeStreamWindowId: guard.activeStreamWindowId,
        knownIndexVersion: repoCtx.knownIndexVersion,
        activeStreamHasHeadOid: guard.activeStreamHasHeadOid,
        activeStreamHeadOid: guard.activeStreamHeadOid,
        hasKnownHeadOid: repoCtx.hasKnownHeadOid,
        knownHeadOid: repoCtx.knownHeadOid,
        activeStreamHasBaseOid: guard.activeStreamHasBaseOid,
        activeStreamBaseOid: guard.activeStreamBaseOid,
        baseOidMatchesCurrentContext:
          !guard.activeStreamHasBaseOid ||
          host.isBaseOidMatchingCurrentContext(guard.activeStreamBaseOid),
        draftRevision: draft.draftRevision,
        activeStreamAmend: guard.activeStreamAmend,
        amend: repoCtx.amend,
        activeStreamCommitMode: guard.activeStreamCommitMode,
        lastSeq: guard.lastSeq,
      },
      context,
    );
    if (!isValid || guard.activeStream === null) {
      return false;
    }

    sessionStore.advanceSeq(frame.seq);

    switch (frame.kind) {
      case 'progress':
        sessionStore.setProgressMessage(
          sanitizeAiErrorMessage(frame.message ?? frame.phase),
        );
        return true;

      case 'delta':
        sessionStore.appendDeltaChunk(frame.chunk, parseCommitMessagePreview);
        return true;

      case 'completed':
        sessionStore.completeActiveStream(guard.activeStream);
        return true;

      case 'failed':
        sessionStore.finalizeActiveStreamTerminalError(
          guard.activeStream,
          normalizeAndSanitizeError(frame.error),
          false,
        );
        return true;

      case 'cancelled':
        sessionStore.finalizeActiveStreamAsBackendCancelled(guard.activeStream);
        return true;
    }
  }

  /** 显式将有效 AI 预览内容采纳回用户草稿，递增 draftRevision 并清理预览区 */
  function adoptAiPreview(): boolean {
    if (!sessionStore.canAdoptPreview) {
      return false;
    }
    const parsed =
      sessionStore.previewSubject.length > 0 || sessionStore.previewBody.length > 0
        ? { subject: sessionStore.previewSubject, body: sessionStore.previewBody }
        : parseCommitMessagePreview(sessionStore.streamBuffer);

    if (parsed.subject.length === 0 && parsed.body.length === 0) {
      return false;
    }

    sessionStore.clearPreGenerationBackup();
    if (sessionStore.streamPhase === 'streaming') {
      sessionStore.terminateActiveStream('adopted');
    }

    host.applyAdoptedDraft(parsed.subject, parsed.body);
    sessionStore.clearPreviewState();
    host.persistAllSlots();
    return true;
  }

  /** 放弃当前 AI 预览并重置预览区（完整保留用户原草稿） */
  function dismissAiPreview(): void {
    if (sessionStore.streamPhase === 'streaming') {
      sessionStore.terminateActiveStream('dismissed');
    }
    sessionStore.clearPreviewState();
  }

  /** 逐帧回放后端 `IpcStreamFrame` 数组到当前流会话 */
  function replayStreamFrames(
    frames: readonly unknown[],
    context?: AiStreamFrameContext,
  ): boolean[] {
    const acceptedResults: boolean[] = [];
    for (const item of frames) {
      if (!isIpcStreamFrame(item)) {
        acceptedResults.push(false);
        continue;
      }
      acceptedResults.push(applyStreamFrame(item, context));
    }
    return acceptedResults;
  }

  /** 解析后端 Rust 序列化出的 `IpcStreamFrame[]` JSON 文本并逐帧回放到当前流会话 */
  function replayStreamFramesJson(
    jsonText: string,
    context?: AiStreamFrameContext,
  ): boolean[] {
    return replayStreamFrames(parseReplayStreamFramesJson(jsonText), context);
  }

  /** 响应用户手动编辑标题/正文：优先保护手改字段并中止/作废当前 AI 流或预览 */
  function onManualEdit(edited: { subject?: boolean; body?: boolean }): void {
    sessionStore.markManualEditFields(edited);
    if (sessionStore.streamPhase === 'streaming') {
      sessionStore.terminateActiveStream('manual_edit');
    } else {
      sessionStore.clearPreGenerationBackup();
      if (sessionStore.activeStream !== null || sessionStore.streamPhase === 'completed') {
        sessionStore.invalidateExistingPreview('manual_edit');
      }
    }
  }

  /** 响应 HEAD OID 变更：若活跃流绑定的 HEAD 或基准不再匹配，立即作废旧流与旧预览 */
  function handleHeadOidChanged(
    normalizedNext: string | null,
    headActuallyChanged: boolean,
  ): void {
    const guard = sessionStore.getTransportGuardState();
    if (guard.activeStream === null) {
      return;
    }
    if (guard.activeStreamHasHeadOid && guard.activeStreamHeadOid !== normalizedNext) {
      sessionStore.invalidateExistingPreview('head_changed');
    } else if (
      guard.activeStreamHasBaseOid &&
      !host.isBaseOidMatchingCurrentContext(guard.activeStreamBaseOid)
    ) {
      sessionStore.invalidateExistingPreview('head_changed');
    } else if (!guard.activeStreamHasBaseOid && headActuallyChanged) {
      sessionStore.invalidateExistingPreview('head_changed');
    }
  }

  /** 响应 indexVersion 变更：若与当前活跃流绑定的版本不一致，立即作废旧流与旧预览 */
  function handleIndexVersionChanged(newIndexVersion: number): void {
    const active = sessionStore.activeStream;
    if (active !== null && active.indexVersion !== newIndexVersion) {
      sessionStore.invalidateExistingPreview('index_changed');
    }
  }

  /** 提交成功后无条件终止或作废在途 AI 会话（P1-15） */
  function handleCommitSucceeded(): void {
    sessionStore.clearPreGenerationBackup();
    if (sessionStore.streamPhase === 'streaming') {
      sessionStore.terminateActiveStream('committed');
    } else if (sessionStore.activeStream !== null || sessionStore.streamPhase !== 'idle') {
      sessionStore.invalidateExistingPreview('committed');
    }
  }

  /** 切仓或窗口归属变化前中止/作废当前 AI 流 */
  function abortForScopeChange(reason: 'repo_switch' | 'disposed'): void {
    if (sessionStore.streamPhase === 'streaming') {
      sessionStore.terminateActiveStream(reason);
    } else if (sessionStore.activeStream !== null || sessionStore.streamPhase !== 'idle') {
      sessionStore.invalidateExistingPreview(reason);
    }
  }

  return {
    issueAiStreamIdentity,
    beginAiStream,
    createSessionFrameHandler,
    applyStreamFrame,
    adoptAiPreview,
    dismissAiPreview,
    replayStreamFrames,
    replayStreamFramesJson,
    onManualEdit,
    handleHeadOidChanged,
    handleIndexVersionChanged,
    handleCommitSucceeded,
    abortForScopeChange,
  };
}

export type AiStreamProtocol = ReturnType<typeof createAiStreamProtocol>;
