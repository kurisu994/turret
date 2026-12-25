// AI 停止生成与显式重试取消控制器（10E P0-05/P0-06 / 10I P0-09）

import {
  requestBackendCancel,
  toStopGenerationResult,
} from './ai-cancel-workflow';
import type { AiStreamSession } from './ai-stream-session.svelte';
import type {
  AiCancelRetryResult,
  AiGenerationTransport,
  AiStopGenerationResult,
  AiStreamCancelReason,
  StopAiGenerationOptions,
} from './ai-types';

/** 创建停止 AI 生成与显式重试底层取消的独立控制器 */
export function createAiStopController(
  sessionStore: AiStreamSession,
  defaultAiTransport: AiGenerationTransport,
) {
  const { registry, cancelDefaults, host } = sessionStore;

  /** 重试先前失败的底层取消请求：无参时优先精准绑定 lastCancelErrorRequestId（10E P0-05） */
  function retryCancelAiGeneration(
    requestId?: string,
    transportOverride?: AiGenerationTransport,
  ): Promise<AiCancelRetryResult> {
    const guard = sessionStore.getTransportGuardState();
    const targetId =
      requestId && requestId.trim().length > 0
        ? requestId.trim()
        : (registry.lastCancelErrorRequestId ??
            registry.lastCancelRecord?.requestId ??
            guard.activeStream?.requestId ??
            '');
    if (targetId.length === 0) {
      return Promise.resolve({
        ok: false,
        requestId: null,
        operationId: null,
        status: 'not_found',
        attempts: 0,
        error: null,
        phase: 'none',
        backendConfirmed: false,
      });
    }
    const prevRecord = registry.cancelStatuses.get(targetId);
    const prevLifecycle = registry.cancelLifecycles.get(targetId);
    const boundOperationId =
      prevRecord?.operationId ??
      prevLifecycle?.operationId ??
      (guard.activeStream?.requestId === targetId ? guard.activeStream.operationId : null);

    if (registry.succeededCancelRequestIds.has(targetId)) {
      return Promise.resolve({
        ok: true,
        requestId: targetId,
        operationId: boundOperationId,
        status: 'succeeded',
        attempts: prevRecord?.attempts ?? 1,
        error: null,
        phase: 'cancelled',
        backendConfirmed: true,
        dispatchState: 'terminal',
      });
    }
    const existingTerminal = registry.requestTerminals.get(targetId);
    if (existingTerminal !== undefined) {
      const isCancelledTerminal = existingTerminal.terminal === 'cancelled';
      return Promise.resolve({
        ok: true,
        requestId: targetId,
        operationId: boundOperationId ?? existingTerminal.operationId,
        status: 'succeeded',
        attempts: prevRecord?.attempts ?? 0,
        error: null,
        phase: isCancelledTerminal ? 'cancelled' : 'local_discarded',
        backendConfirmed: isCancelledTerminal,
        dispatchState: 'terminal',
      });
    }
    const existingInFlight = registry.inFlightBackendCancelPromises.get(targetId);
    if (existingInFlight !== undefined) {
      return existingInFlight;
    }
    const transport =
      transportOverride ??
      registry.failedCancelTransports.get(targetId) ??
      registry.trackedSessions.get(targetId)?.transport ??
      (guard.activeTransportRequestId === targetId ? guard.activeTransport : null) ??
      defaultAiTransport;
    return requestBackendCancel(registry, cancelDefaults, targetId, transport, {
      operationId: boundOperationId,
      repoId: prevRecord?.repoId ?? prevLifecycle?.repoId ?? host.getRepoId(),
      windowId: prevRecord?.windowId ?? prevLifecycle?.windowId ?? host.getWindowId(),
      reason: prevLifecycle?.reason ?? 'user_cancel',
    });
  }

  /** 停止当前进行中的 AI 生成并返回结构化取消结果（10E P0-05 / P0-06 / 10I P0-09） */
  async function stopAiGeneration(
    reason: AiStreamCancelReason = 'user_cancel',
    options?: StopAiGenerationOptions,
  ): Promise<AiStopGenerationResult> {
    const guard = sessionStore.getTransportGuardState();
    const prevRequestId = guard.activeStream?.requestId ?? null;
    const prevOperationId = guard.activeStream?.operationId ?? null;
    const wasStreaming = guard.streamPhase === 'streaming' && !guard.terminalSeen;
    const prevTrackedSession =
      prevRequestId !== null
        ? (registry.trackedSessions.get(prevRequestId) ?? null)
        : null;
    const dispatchStateBeforeCancel =
      prevTrackedSession?.dispatchState ??
      (prevRequestId !== null
        ? (registry.requestDispatchStates.get(prevRequestId) ?? null)
        : null);
    const hadBoundTransport =
      prevTrackedSession !== null ||
      (guard.activeTransport !== null &&
        (guard.activeTransportRequestId === prevRequestId ||
          guard.activeTransportInFlight));

    sessionStore.terminateActiveStream(reason);

    if (prevRequestId === null) {
      return {
        ok: true,
        requestId: null,
        operationId: null,
        status: 'idle',
        attempts: 0,
        error: null,
        phase: 'none',
        localDiscarded: false,
        backendConfirmed: false,
        cancelledBeforeInvoke: false,
      };
    }

    // 10I P0-09：uninvoked 取消直接本地收口，绝不伪造后端确认也不产生无谓取消失败
    if (
      wasStreaming &&
      prevTrackedSession !== null &&
      dispatchStateBeforeCancel === 'uninvoked'
    ) {
      return {
        ok: true,
        requestId: prevRequestId,
        operationId: prevOperationId,
        status: 'succeeded',
        attempts: 0,
        error: null,
        phase: 'cancelled',
        localDiscarded: true,
        backendConfirmed: false,
        cancelledBeforeInvoke: true,
        dispatchState: 'uninvoked',
      };
    }

    const inFlight = registry.inFlightBackendCancelPromises.get(prevRequestId);
    if (inFlight !== undefined) {
      const settled = await inFlight;
      return toStopGenerationResult(
        registry,
        settled,
        prevRequestId,
        prevOperationId,
        true,
      );
    }

    if (registry.succeededCancelRequestIds.has(prevRequestId)) {
      const existing = registry.cancelStatuses.get(prevRequestId);
      return {
        ok: true,
        requestId: prevRequestId,
        operationId: existing?.operationId ?? prevOperationId,
        status: 'succeeded',
        attempts: existing?.attempts ?? 1,
        error: null,
        phase: 'cancelled',
        localDiscarded: true,
        backendConfirmed: true,
        cancelledBeforeInvoke: false,
        dispatchState: 'terminal',
      };
    }

    const prevStatus = registry.cancelStatuses.get(prevRequestId);
    if (prevStatus?.status === 'failed') {
      if (options?.retryFailed === true) {
        const retried = await retryCancelAiGeneration(prevRequestId);
        return toStopGenerationResult(
          registry,
          retried,
          prevRequestId,
          prevOperationId,
          true,
        );
      }
      return {
        ok: false,
        requestId: prevRequestId,
        operationId: prevStatus.operationId ?? prevOperationId,
        status: 'failed',
        attempts: prevStatus.attempts,
        error: prevStatus.error,
        phase: 'cancel_failed',
        localDiscarded: true,
        backendConfirmed: false,
        cancelledBeforeInvoke: false,
        dispatchState: registry.requestDispatchStates.get(prevRequestId) ?? 'in_flight',
      };
    }

    // 无底层传输层的纯本地流会话：完成本地废弃，但不伪造 backendConfirmed
    if (wasStreaming && !hadBoundTransport) {
      return {
        ok: true,
        requestId: prevRequestId,
        operationId: prevOperationId,
        status: 'succeeded',
        attempts: 0,
        error: null,
        phase: 'local_discarded',
        localDiscarded: true,
        backendConfirmed: false,
        cancelledBeforeInvoke: true,
        dispatchState: 'uninvoked',
      };
    }

    const lifecycle = registry.cancelLifecycles.get(prevRequestId);
    return {
      ok: lifecycle?.phase !== 'cancel_failed',
      requestId: prevRequestId,
      operationId: lifecycle?.operationId ?? prevOperationId,
      status:
        lifecycle?.backendConfirmed || lifecycle?.cancelledBeforeInvoke
          ? 'succeeded'
          : 'idle',
      attempts: lifecycle?.attempts ?? 0,
      error: lifecycle?.error ?? null,
      phase: lifecycle?.phase ?? 'local_discarded',
      localDiscarded: lifecycle?.localDiscarded ?? wasStreaming,
      backendConfirmed: lifecycle?.backendConfirmed ?? false,
      cancelledBeforeInvoke: lifecycle?.cancelledBeforeInvoke ?? false,
      dispatchState:
        lifecycle?.dispatchState ?? registry.requestDispatchStates.get(prevRequestId),
    };
  }

  return {
    retryCancelAiGeneration,
    stopAiGeneration,
  };
}

export type AiStopController = ReturnType<typeof createAiStopController>;
