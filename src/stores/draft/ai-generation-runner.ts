// AI 流式传输层生成运行器（通道建立、微任务二次复核、终态宽限窗口与传输异常收口）

import {
  createIpcChannel,
  type AiGenerateCommitRequest,
  type IpcChannelLike,
  type IpcStreamFrame,
} from '$lib/ipc';
import { isPendingOrFailedBackendCancel } from './ai-cancel-workflow';
import { normalizeAndSanitizeError } from './ai-redaction';
import type { TrackedAiRequestSession } from './ai-session-registry.svelte';
import { validateStartAiGenerationInput } from './ai-stream-frame';
import type { AiStreamProtocol } from './ai-stream-protocol';
import type { AiStreamSession } from './ai-stream-session.svelte';
import type {
  AiCancelErrorCallback,
  AiGenerationHandle,
  AiGenerationOutcome,
  AiGenerationSkipReason,
  AiGenerationTransport,
  AiStreamCancelReason,
  AiStreamIdentity,
  StartAiGenerationOptions,
  StartAiGenerationParams,
} from './ai-types';
import { isPromiseLikeChannel } from './ipc-adapter';
import { resolveTerminalFrameGraceMs } from './store-config';
import type { AiStreamTerminalKind, AppError } from './types';

/** AI 传输层生成运行器所需的最小配置与准入判断回调 */
export interface AiGenerationRunnerConfig {
  readonly defaultAiTransport: AiGenerationTransport;
  readonly defaultOnCancelError: AiCancelErrorCallback | null;
  readonly defaultTerminalFrameGraceMs: number;
  readonly evaluateAmendAiReadiness: () => { allowed: boolean; reason: string | null };
}

/**
 * 创建 AI 流式生成传输运行器：
 * 负责安全 Channel 建立、invoke 前二次竞态复核、终态帧宽限等待与传输异常/缺失终态收口。
 */
export function createAiGenerationRunner(
  sessionStore: AiStreamSession,
  protocol: AiStreamProtocol,
  config: AiGenerationRunnerConfig,
) {
  const { registry, host } = sessionStore;

  /** 处理底层传输层 invoke / createChannel 失败：统一脱敏入库并仅在尚未终态时落盘唯一终态 */
  function handleTransportFailure(
    boundGeneration: number,
    expectedIdentity: AiStreamIdentity,
    err: unknown,
  ): void {
    const tracked = registry.trackedSessions.get(expectedIdentity.requestId) ?? null;
    if (
      tracked !== null &&
      tracked.discardPreview &&
      tracked.dispatchState === 'in_flight' &&
      !registry.requestTerminals.has(expectedIdentity.requestId)
    ) {
      const normalizedErr = normalizeAndSanitizeError(err);
      if (normalizedErr.code === 'Cancelled') {
        registry.settleDiscardedInFlightSession(
          tracked,
          'cancelled',
          tracked.cancelReason ?? 'user_cancel',
          null,
        );
      } else {
        registry.settleDiscardedInFlightSession(tracked, 'failed', null, normalizedErr);
      }
      return;
    }

    const guard = sessionStore.getTransportGuardState();
    if (
      guard.activeStreamSessionGen !== boundGeneration ||
      guard.activeStream === null ||
      guard.activeStream.requestId !== expectedIdentity.requestId ||
      guard.streamPhase !== 'streaming' ||
      guard.terminalSeen ||
      registry.requestTerminals.has(expectedIdentity.requestId)
    ) {
      return;
    }

    const normalizedErr = normalizeAndSanitizeError(err);
    sessionStore.finalizeActiveStreamTerminalError(expectedIdentity, normalizedErr, true);
  }

  /** 处理 P1-15：底层 invoke 已正常结束但流式通道超过宽限仍未收到终态事件时的明确收口 */
  function handleMissingTerminal(
    boundGeneration: number,
    expectedIdentity: AiStreamIdentity,
  ): void {
    const missingTerminalErr: AppError = {
      code: 'Internal',
      message: 'AI 生成流已结束但未收到终态事件，已自动中止并保留原提交草稿。',
      retryable: true,
      details: {
        reason: 'missing_terminal_frame',
        requestId: expectedIdentity.requestId,
        operationId: expectedIdentity.operationId,
      },
    };

    const tracked = registry.trackedSessions.get(expectedIdentity.requestId) ?? null;
    registry.clearSessionTerminalGraceTimer(tracked);
    if (isPendingOrFailedBackendCancel(registry, expectedIdentity.requestId)) {
      // R2-NEW-P1-02 / 10E-P0-05：后端取消在途或 cancel_failed 时，绝不覆写状态也不关闭等待真实终态帧的 Channel
      return;
    }
    if (
      tracked !== null &&
      tracked.discardPreview &&
      tracked.dispatchState === 'in_flight' &&
      !registry.requestTerminals.has(expectedIdentity.requestId)
    ) {
      registry.settleDiscardedInFlightSession(tracked, 'failed', null, missingTerminalErr);
      return;
    }

    const guard = sessionStore.getTransportGuardState();
    if (
      guard.activeStreamSessionGen !== boundGeneration ||
      guard.activeStream === null ||
      guard.activeStream.requestId !== expectedIdentity.requestId ||
      guard.streamPhase !== 'streaming' ||
      guard.terminalSeen ||
      registry.requestTerminals.has(expectedIdentity.requestId)
    ) {
      if (
        tracked !== null &&
        tracked.dispatchState === 'in_flight' &&
        !tracked.discardPreview &&
        !isPendingOrFailedBackendCancel(registry, expectedIdentity.requestId) &&
        !registry.requestTerminals.has(expectedIdentity.requestId)
      ) {
        registry.releaseTrackedSession(expectedIdentity.requestId, true);
      }
      return;
    }

    sessionStore.finalizeActiveStreamTerminalError(
      expectedIdentity,
      missingTerminalErr,
      false,
    );
  }

  /**
   * 通过可注入传输层发起完整 AI 流式生成：
   * - 校验仓库/窗口/Index/BaseOid/Amend/配置绑定后签发唯一身份；
   * - 在实际 invoke 前再次复核全部会话/代数/归属/终态条件，杜绝微任务窗口下的 cancel -> generate 乱序；
   * - invoke 结束但未收到终态事件时启用可取消宽限窗口明确收口。
   */
  function startAiGeneration(
    params: StartAiGenerationParams,
    options?: StartAiGenerationOptions,
  ): AiGenerationHandle {
    const makeRejected = (skipReason: AiGenerationSkipReason): AiGenerationHandle => {
      const draft = host.getDraftSnapshot();
      return {
        started: false,
        skipReason,
        request: null,
        identity: null,
        done: Promise.resolve({
          requestId: null,
          operationId: null,
          terminal: 'rejected',
          reason: null,
          error: null,
          subject: draft.subject,
          body: draft.body,
        }),
      };
    };

    const repoCtx = host.getRepoStreamContext();
    const validation = validateStartAiGenerationInput(params, {
      disposed: host.isDisposed(),
      currentRepoId: host.getRepoId(),
      currentWindowId: host.getWindowId(),
      knownIndexVersion: repoCtx.knownIndexVersion,
      amend: repoCtx.amend,
      amendAiAllowed: !repoCtx.amend || config.evaluateAmendAiReadiness().allowed,
      isBaseOidMatching: host.isBaseOidMatchingCurrentContext,
      confirmedBinding: sessionStore.confirmedAiConfigBinding,
    });
    if (!validation.ok) {
      return makeRejected(validation.skipReason);
    }

    const {
      targetRepoId,
      targetWindowId,
      expectedMode,
      configVersion,
      expectedBaseUrl,
      expectedModel,
    } = validation.value;

    // 已有进行中请求：若非显式重新生成（replaceActive），阻止重复触发
    if (sessionStore.streamPhase === 'streaming' && !sessionStore.terminalSeen) {
      if (options?.replaceActive !== true) {
        return makeRejected('already_streaming');
      }
      sessionStore.terminateActiveStream('superseded');
    }

    const resolvedBaseOidParam =
      params.baseOid !== undefined
        ? params.baseOid
        : repoCtx.hasKnownHeadOid || (repoCtx.amend && repoCtx.hasAmendBaselineHead)
          ? host.resolveAiBaseOid()
          : undefined;

    const baseIdentity = protocol.issueAiStreamIdentity({
      repoId: targetRepoId,
      indexVersion: params.indexVersion,
      draftRevision: host.getDraftSnapshot().draftRevision,
      commitMode: expectedMode,
      ...(resolvedBaseOidParam !== undefined ? { baseOid: resolvedBaseOidParam } : {}),
      ...(params.windowId !== undefined ? { windowId: targetWindowId } : {}),
    });
    if (baseIdentity === null) {
      return makeRejected('invalid_params');
    }

    const identity: AiStreamIdentity = {
      ...baseIdentity,
      requestId:
        params.requestId && params.requestId.trim().length > 0
          ? params.requestId.trim()
          : baseIdentity.requestId,
      operationId:
        params.operationId && params.operationId.trim().length > 0
          ? params.operationId.trim()
          : baseIdentity.operationId,
    };

    if (registry.seenRequestIds.has(identity.requestId)) {
      return makeRejected('duplicate_request_id');
    }

    if (!protocol.beginAiStream(identity, options?.onCancel)) {
      return makeRejected('invalid_params');
    }

    const effectiveTransport = options?.transport ?? config.defaultAiTransport;
    const effectiveTerminalGraceMs = resolveTerminalFrameGraceMs(
      options?.terminalFrameGraceMs,
      config.defaultTerminalFrameGraceMs,
    );
    const request: AiGenerateCommitRequest = {
      repoId: identity.repoId,
      requestId: identity.requestId,
      operationId: identity.operationId,
      indexVersion: identity.indexVersion,
      commitMode: expectedMode,
      baseOid: params.baseOid !== undefined ? params.baseOid : host.resolveAiBaseOid(),
      draftRevision: identity.draftRevision,
      ...(configVersion !== undefined ? { configVersion } : {}),
      ...(expectedBaseUrl !== undefined ? { expectedBaseUrl } : {}),
      ...(expectedModel !== undefined ? { expectedModel } : {}),
    };

    const effectiveOnCancelError = options?.onCancelError ?? config.defaultOnCancelError;
    const boundGeneration = sessionStore.getTransportGuardState().activeStreamSessionGen;
    const boundRepoGeneration = host.getRepoSwitchGeneration();
    const boundWindowId = targetWindowId;
    const sessionFrameHandler = protocol.createSessionFrameHandler();

    let sessionFinalized = false;
    let resolveDone!: (outcome: AiGenerationOutcome) => void;
    const done = new Promise<AiGenerationOutcome>((resolve) => {
      resolveDone = resolve;
    });

    const finalizeSession = (
      terminal: AiStreamTerminalKind,
      reason: AiStreamCancelReason | null,
      error: AppError | null,
    ): void => {
      if (sessionFinalized) {
        return;
      }
      sessionFinalized = true;
      resolveDone({
        requestId: identity.requestId,
        operationId: identity.operationId,
        terminal,
        reason,
        error,
        subject: sessionStore.previewSubject,
        body: sessionStore.previewBody,
      });
    };

    // 10I P0-09：创建独立按请求追踪的传输会话，初始状态严格为 uninvoked
    const session: TrackedAiRequestSession = {
      identity,
      windowId: targetWindowId,
      transport: effectiveTransport,
      onCancelError: effectiveOnCancelError,
      dispatchState: 'uninvoked',
      discardPreview: false,
      cancelReason: null,
      channel: null,
      terminalGraceTimer: null,
      lastSeq: 0,
      finalizeDone: finalizeSession,
    };

    sessionStore.bindTransportSession({
      applyMode: params.applyMode ?? 'preview',
      request,
      commitMode: expectedMode,
      ...(params.baseOid !== undefined ? { explicitBaseOid: params.baseOid } : {}),
      windowId: targetWindowId,
      transport: effectiveTransport,
      onCancelError: effectiveOnCancelError,
      session,
      finalizeSession,
    });

    const createChannelFn =
      effectiveTransport.createChannel ??
      ((onMsg, binding) => createIpcChannel<IpcStreamFrame>(onMsg, binding));

    const canDispatchToTransport = (channel: IpcChannelLike<IpcStreamFrame>): boolean => {
      const guard = sessionStore.getTransportGuardState();
      const latestCtx = host.getRepoStreamContext();
      const latestDraft = host.getDraftSnapshot();
      return !(
        host.isDisposed() ||
        sessionFinalized ||
        session.dispatchState !== 'uninvoked' ||
        session.discardPreview ||
        guard.activeStreamSessionGen !== boundGeneration ||
        guard.activeStream === null ||
        guard.activeStream.requestId !== identity.requestId ||
        guard.activeStream.operationId !== identity.operationId ||
        guard.streamPhase !== 'streaming' ||
        guard.terminalSeen ||
        registry.requestTerminals.has(identity.requestId) ||
        host.getRepoId() !== identity.repoId ||
        host.getRepoSwitchGeneration() !== boundRepoGeneration ||
        host.getWindowId() !== boundWindowId ||
        (latestCtx.knownIndexVersion !== null &&
          latestCtx.knownIndexVersion !== identity.indexVersion) ||
        (guard.activeStreamHasHeadOid &&
          latestCtx.hasKnownHeadOid &&
          guard.activeStreamHeadOid !== latestCtx.knownHeadOid) ||
        (guard.activeStreamHasBaseOid &&
          !host.isBaseOidMatchingCurrentContext(guard.activeStreamBaseOid)) ||
        latestDraft.draftRevision !== identity.draftRevision ||
        guard.activeStreamAmend !== latestCtx.amend ||
        channel.isCancelled ||
        channel.isDisposed
      );
    };

    const startTransportWithChannel = (channel: IpcChannelLike<IpcStreamFrame>): void => {
      if (!canDispatchToTransport(channel)) {
        if (!channel.isCancelled) {
          channel.cancel();
        }
        return;
      }

      sessionStore.attachChannelToActiveSession(session, channel);
      let dispatchedToBackend = false;

      void Promise.resolve()
        .then(() => {
          // P0-05 / P0-09：实际 invoke 前再次复核会话、uninvoked 态、代数、归属与终态
          if (!canDispatchToTransport(channel)) {
            if (!channel.isCancelled) {
              channel.cancel();
            }
            return;
          }
          dispatchedToBackend = true;
          sessionStore.markSessionDispatchedInFlight(session);
          return effectiveTransport.generateCommitMessage(request, channel);
        })
        .then(() => {
          // P1-15 / P0-09 / R2-NEW-P1-02：启用可取消的定时宽限窗口等待跨边界终态帧到达
          if (
            !dispatchedToBackend ||
            host.isDisposed() ||
            sessionFinalized ||
            session.dispatchState === 'terminal' ||
            session.discardPreview ||
            isPendingOrFailedBackendCancel(registry, identity.requestId) ||
            registry.requestTerminals.has(identity.requestId)
          ) {
            registry.clearSessionTerminalGraceTimer(session);
            return;
          }
          registry.clearSessionTerminalGraceTimer(session);
          session.terminalGraceTimer = setTimeout(() => {
            session.terminalGraceTimer = null;
            if (
              host.isDisposed() ||
              sessionFinalized ||
              session.dispatchState === 'terminal' ||
              session.discardPreview ||
              isPendingOrFailedBackendCancel(registry, identity.requestId) ||
              registry.requestTerminals.has(identity.requestId)
            ) {
              return;
            }
            handleMissingTerminal(boundGeneration, identity);
          }, effectiveTerminalGraceMs);
        })
        .catch((err) => {
          registry.clearSessionTerminalGraceTimer(session);
          handleTransportFailure(boundGeneration, identity, err);
        })
        .finally(() => {
          if (
            !dispatchedToBackend ||
            session.dispatchState === 'terminal' ||
            sessionFinalized
          ) {
            sessionStore.clearTransportRefIfMatch(request.requestId);
          }
        });
    };

    try {
      const maybeChannel = createChannelFn(
        (frame) => {
          if (session.dispatchState === 'terminal') {
            return;
          }
          if (session.discardPreview) {
            registry.handleDiscardedInFlightFrame(session, frame);
            return;
          }
          sessionFrameHandler(frame);
        },
        {
          requestId: request.requestId,
          operationId: request.operationId,
        },
      );

      if (isPromiseLikeChannel(maybeChannel)) {
        void maybeChannel
          .then((channel) => {
            startTransportWithChannel(channel);
          })
          .catch((err) => {
            handleTransportFailure(boundGeneration, identity, err);
          });
      } else {
        startTransportWithChannel(maybeChannel);
      }
    } catch (err) {
      handleTransportFailure(boundGeneration, identity, err);
    }

    return {
      started: true,
      request,
      identity,
      done,
    };
  }

  /** 重新生成 AI 提交信息：若已有进行中请求则先取消底层旧请求，再以全新 requestId 启动新请求 */
  function regenerateAiCommitMessage(
    params: StartAiGenerationParams,
    options?: Omit<StartAiGenerationOptions, 'replaceActive'>,
  ): AiGenerationHandle {
    return startAiGeneration(params, {
      ...options,
      replaceActive: true,
    });
  }

  return {
    startAiGeneration,
    regenerateAiCommitMessage,
  };
}

export type AiGenerationRunner = ReturnType<typeof createAiGenerationRunner>;
