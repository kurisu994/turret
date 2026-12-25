// AI 底层取消命令调用、并发去重、失败可重试与结构化停止结果映射（10E P0-05/P0-06 / 10I P0-09）

import { normalizeAndSanitizeError } from './ai-redaction';
import type { AiSessionRegistry } from './ai-session-registry.svelte';
import type {
  AiCancelErrorCallback,
  AiCancelLifecyclePhase,
  AiCancelRetryResult,
  AiCancelStatusRecord,
  AiGenerationTransport,
  AiStopGenerationResult,
  AiStreamCancelReason,
} from './ai-types';

/** 发起底层取消命令时附带的上下文元信息 */
export interface BackendCancelMeta {
  operationId?: string | null;
  repoId?: string | null;
  windowId?: string;
  reason?: AiStreamCancelReason | null;
  onCancelError?: AiCancelErrorCallback | null;
}

/** 取消工作流所需的只读上下文默认值 */
export interface BackendCancelDefaults {
  readonly getRepoId: () => string | null;
  readonly getWindowId: () => string;
  readonly getFallbackOnCancelError: () => AiCancelErrorCallback | null;
}

/** 判定指定请求是否处于后端取消在途或 cancel_failed 态（严禁宽限定时器覆写待重试取消失败态，R2-NEW-P1-02） */
export function isPendingOrFailedBackendCancel(
  registry: AiSessionRegistry,
  requestId: string,
): boolean {
  if (registry.inFlightBackendCancelPromises.has(requestId)) {
    return true;
  }
  const cancelStatus = registry.cancelStatuses.get(requestId);
  if (cancelStatus !== undefined && cancelStatus.status === 'failed') {
    return true;
  }
  return registry.cancelLifecycles.get(requestId)?.phase === 'cancel_failed';
}

/**
 * 判定指定请求是否已进入取消失败/取消在途/取消已确认或已终态，从而禁止非显式重试路径静默重发底层取消：
 * 显式重试仅经 `retryCancelAiGeneration` 或 `stopAiGeneration(reason, { retryFailed: true })` 触发。
 */
export function shouldSkipImplicitBackendCancel(
  registry: AiSessionRegistry,
  requestId: string,
): boolean {
  if (
    registry.succeededCancelRequestIds.has(requestId) ||
    registry.inFlightBackendCancelPromises.has(requestId) ||
    registry.requestTerminals.has(requestId)
  ) {
    return true;
  }
  return registry.cancelStatuses.has(requestId);
}

/**
 * 按 requestId 调用底层 `aiCancelGeneration`（10E P0-05 / P0-06 / P2-05 / 10I P0-09）：
 * - 清晰推进 `cancelling -> cancelled`（底层确认）或 `cancel_failed`（保留失败 requestId 与重试能力）；
 * - 同 requestId 并发在途去重，已成功取消或已到达真实终态则幂等返回；
 * - 取消失败绝不静默吞错或伪造已取消，且保留开放 Channel 等待可能先到达的后端真实终态。
 */
export function requestBackendCancel(
  registry: AiSessionRegistry,
  defaults: BackendCancelDefaults,
  targetRequestId: string,
  transport: AiGenerationTransport | null,
  meta?: BackendCancelMeta,
): Promise<AiCancelRetryResult> {
  const trimmedId = targetRequestId.trim();
  if (transport === null || trimmedId.length === 0) {
    return Promise.resolve({
      ok: false,
      requestId: trimmedId.length > 0 ? trimmedId : null,
      operationId: meta?.operationId ?? null,
      status: 'not_found',
      attempts: 0,
      error: null,
      phase: trimmedId.length > 0 ? 'local_discarded' : 'none',
      backendConfirmed: false,
    });
  }

  if (registry.succeededCancelRequestIds.has(trimmedId)) {
    const existing = registry.cancelStatuses.get(trimmedId);
    const boundOp = meta?.operationId ?? existing?.operationId ?? null;
    return Promise.resolve({
      ok: true,
      requestId: trimmedId,
      operationId: boundOp,
      status: 'succeeded',
      attempts: existing?.attempts ?? 1,
      error: null,
      phase: 'cancelled',
      backendConfirmed: true,
      dispatchState: 'terminal',
    });
  }

  const alreadyTerminal = registry.requestTerminals.get(trimmedId);
  if (alreadyTerminal !== undefined) {
    const existing = registry.cancelStatuses.get(trimmedId);
    const boundOp =
      meta?.operationId ?? existing?.operationId ?? alreadyTerminal.operationId;
    const isCancelledTerminal = alreadyTerminal.terminal === 'cancelled';
    return Promise.resolve({
      ok: true,
      requestId: trimmedId,
      operationId: boundOp,
      status: 'succeeded',
      attempts: existing?.attempts ?? 0,
      error: null,
      phase: isCancelledTerminal ? 'cancelled' : 'local_discarded',
      backendConfirmed: isCancelledTerminal,
      dispatchState: 'terminal',
    });
  }

  const inFlight = registry.inFlightBackendCancelPromises.get(trimmedId);
  if (inFlight !== undefined) {
    return inFlight;
  }

  const prevStatus = registry.cancelStatuses.get(trimmedId);
  const prevLifecycle = registry.cancelLifecycles.get(trimmedId);
  const nextAttempts = (prevStatus?.attempts ?? 0) + 1;
  const boundOperationId =
    meta?.operationId ?? prevStatus?.operationId ?? prevLifecycle?.operationId ?? null;
  const boundRepoId =
    meta?.repoId ?? prevStatus?.repoId ?? prevLifecycle?.repoId ?? defaults.getRepoId();
  const boundWindowId =
    meta?.windowId ??
    prevStatus?.windowId ??
    prevLifecycle?.windowId ??
    defaults.getWindowId();
  const boundReason = meta?.reason ?? prevLifecycle?.reason ?? 'user_cancel';
  const errorCallback = meta?.onCancelError ?? defaults.getFallbackOnCancelError();

  const inFlightRecord: AiCancelStatusRecord = {
    requestId: trimmedId,
    operationId: boundOperationId,
    repoId: boundRepoId,
    windowId: boundWindowId,
    status: 'in_flight',
    attempts: nextAttempts,
    error: null,
  };
  registry.setCancelStatusRecord(inFlightRecord);
  registry.updateCancelLifecycle({
    requestId: trimmedId,
    operationId: boundOperationId,
    repoId: boundRepoId,
    windowId: boundWindowId,
    phase: 'cancelling',
    reason: boundReason,
    localDiscarded: true,
    backendConfirmed: false,
    cancelledBeforeInvoke: false,
    dispatchState: registry.requestDispatchStates.get(trimmedId) ?? 'in_flight',
    attempts: nextAttempts,
    error: null,
  });

  const handleCancelSucceeded = (): AiCancelRetryResult => {
    const existingTerminal = registry.requestTerminals.get(trimmedId);
    if (existingTerminal !== undefined && existingTerminal.terminal !== 'cancelled') {
      registry.releaseTrackedSession(trimmedId, true);
      registry.failedCancelTransports.delete(trimmedId);
      registry.refreshRemainingCancelError(trimmedId);
      return {
        ok: true,
        requestId: trimmedId,
        operationId: boundOperationId ?? existingTerminal.operationId,
        status: 'succeeded',
        attempts: nextAttempts,
        error: null,
        phase: 'local_discarded',
        backendConfirmed: false,
        dispatchState: 'terminal',
      };
    }

    const settledSession = registry.releaseTrackedSession(trimmedId, true);
    registry.notifyRequestSettled(trimmedId);
    registry.markBackendCancelSucceeded(trimmedId, true);

    const okRecord: AiCancelStatusRecord = {
      requestId: trimmedId,
      operationId: boundOperationId,
      repoId: boundRepoId,
      windowId: boundWindowId,
      status: 'succeeded',
      attempts: nextAttempts,
      error: null,
    };
    registry.setCancelStatusRecord(okRecord);
    if (settledSession !== null) {
      registry.recordRequestTerminal(
        settledSession.identity,
        'cancelled',
        boundReason,
        null,
        settledSession.lastSeq,
        true,
      );
    }
    registry.updateCancelLifecycle(
      {
        requestId: trimmedId,
        operationId: boundOperationId,
        repoId: boundRepoId,
        windowId: boundWindowId,
        phase: 'cancelled',
        reason: boundReason,
        localDiscarded: true,
        backendConfirmed: true,
        cancelledBeforeInvoke: false,
        dispatchState: 'terminal',
        attempts: nextAttempts,
        error: null,
      },
      true,
    );
    registry.refreshRemainingCancelError(trimmedId);
    registry.notifyAiLifecycleListeners();
    settledSession?.finalizeDone('cancelled', boundReason, null);
    return {
      ok: true,
      requestId: trimmedId,
      operationId: boundOperationId,
      status: 'succeeded',
      attempts: nextAttempts,
      error: null,
      phase: 'cancelled',
      backendConfirmed: true,
      dispatchState: 'terminal',
    };
  };

  const handleCancelFailed = (err: unknown): AiCancelRetryResult => {
    // 10I P0-09 竞态闭环：若取消 IPC 返回失败前，开放 Channel 已收到后端真实终态，
    // 则该请求已经按真实终态收口，严禁覆盖为 cancel_failed 导致陈旧重试错误滞留。
    const existingTerminal = registry.requestTerminals.get(trimmedId);
    if (existingTerminal !== undefined) {
      registry.releaseTrackedSession(trimmedId, true);
      registry.failedCancelTransports.delete(trimmedId);
      const resolvedRecord: AiCancelStatusRecord = {
        requestId: trimmedId,
        operationId: boundOperationId ?? existingTerminal.operationId,
        repoId: boundRepoId,
        windowId: boundWindowId,
        status: 'succeeded',
        attempts: nextAttempts,
        error: null,
      };
      registry.setCancelStatusRecord(resolvedRecord);
      registry.refreshRemainingCancelError(trimmedId);
      const isCancelledTerminal = existingTerminal.terminal === 'cancelled';
      return {
        ok: true,
        requestId: trimmedId,
        operationId: boundOperationId ?? existingTerminal.operationId,
        status: 'succeeded',
        attempts: nextAttempts,
        error: null,
        phase: isCancelledTerminal ? 'cancelled' : 'local_discarded',
        backendConfirmed: isCancelledTerminal,
        dispatchState: 'terminal',
      };
    }

    const sanitizedErr = normalizeAndSanitizeError(err);
    const failRecord: AiCancelStatusRecord = {
      requestId: trimmedId,
      operationId: boundOperationId,
      repoId: boundRepoId,
      windowId: boundWindowId,
      status: 'failed',
      attempts: nextAttempts,
      error: sanitizedErr,
    };
    registry.recordCancelFailure(trimmedId, transport, failRecord, sanitizedErr);
    registry.updateCancelLifecycle({
      requestId: trimmedId,
      operationId: boundOperationId,
      repoId: boundRepoId,
      windowId: boundWindowId,
      phase: 'cancel_failed',
      reason: boundReason,
      localDiscarded: true,
      backendConfirmed: false,
      cancelledBeforeInvoke: false,
      dispatchState: registry.requestDispatchStates.get(trimmedId) ?? 'in_flight',
      attempts: nextAttempts,
      error: sanitizedErr,
    });
    try {
      errorCallback?.(
        {
          requestId: trimmedId,
          operationId: boundOperationId,
          repoId: boundRepoId,
          windowId: boundWindowId,
        },
        sanitizedErr,
      );
    } catch {
      // 隔离外部观测回调异常，避免破坏取消状态机
    }
    return {
      ok: false,
      requestId: trimmedId,
      operationId: boundOperationId,
      status: 'failed',
      attempts: nextAttempts,
      error: sanitizedErr,
      phase: 'cancel_failed',
      backendConfirmed: false,
      dispatchState: registry.requestDispatchStates.get(trimmedId) ?? 'in_flight',
    };
  };

  let cancelPromise: Promise<AiCancelRetryResult>;
  try {
    const invoked = transport.cancelGeneration(trimmedId);
    cancelPromise = Promise.resolve(invoked)
      .then(handleCancelSucceeded)
      .catch(handleCancelFailed);
  } catch (err) {
    cancelPromise = Promise.resolve(handleCancelFailed(err));
  }

  registry.inFlightBackendCancelPromises.set(trimmedId, cancelPromise);
  void cancelPromise.finally(() => {
    if (registry.inFlightBackendCancelPromises.get(trimmedId) === cancelPromise) {
      registry.inFlightBackendCancelPromises.delete(trimmedId);
    }
  });

  return cancelPromise;
}

/** 将 `AiCancelRetryResult` 转为停止操作对外暴露的统一结构化取消结果 */
export function toStopGenerationResult(
  registry: AiSessionRegistry,
  retryRes: AiCancelRetryResult,
  fallbackRequestId: string | null,
  fallbackOperationId: string | null,
  localDiscarded: boolean,
): AiStopGenerationResult {
  const backendConfirmed =
    retryRes.backendConfirmed ?? (retryRes.ok && retryRes.status === 'succeeded');
  const resolvedPhase: AiCancelLifecyclePhase =
    retryRes.phase ??
    (backendConfirmed
      ? 'cancelled'
      : retryRes.status === 'failed'
        ? 'cancel_failed'
        : retryRes.status === 'in_flight'
          ? 'cancelling'
          : localDiscarded
            ? 'local_discarded'
            : 'none');
  return {
    ok: retryRes.ok,
    requestId: retryRes.requestId ?? fallbackRequestId,
    operationId: retryRes.operationId ?? fallbackOperationId,
    status: retryRes.status,
    attempts: retryRes.attempts,
    error: retryRes.error,
    phase: resolvedPhase,
    localDiscarded,
    backendConfirmed,
    cancelledBeforeInvoke: false,
    dispatchState:
      retryRes.dispatchState ??
      (fallbackRequestId !== null
        ? registry.requestDispatchStates.get(fallbackRequestId)
        : undefined),
  };
}
