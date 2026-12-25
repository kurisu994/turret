// AI 流式会话中止（uninvoked / in_flight / 本地流三分支）、预览失效与错误/取消终态收口

import type { IpcChannelLike, IpcStreamFrame } from '$lib/ipc';
import {
  requestBackendCancel,
  shouldSkipImplicitBackendCancel,
  type BackendCancelDefaults,
} from './ai-cancel-workflow';
import type { AiSessionRegistry } from './ai-session-registry.svelte';
import type {
  AiCancelErrorCallback,
  AiGenerationTransport,
  AiStreamCancelCallback,
  AiStreamCancelReason,
  AiStreamIdentity,
} from './ai-types';
import type { AiStreamPhase, AiStreamTerminalKind, AppError } from './types';

/** 流终止、预览失效与终态收口逻辑所需的最小会话状态端口 */
export interface AiStreamTerminationPort {
  readonly registry: AiSessionRegistry;
  readonly cancelDefaults: BackendCancelDefaults;
  readonly getSnapshot: () => {
    activeStream: AiStreamIdentity | null;
    streamPhase: AiStreamPhase;
    terminalSeen: boolean;
    streamBuffer: string;
    lastSeq: number;
    activeStreamWindowId: string;
    onCancelStream: AiStreamCancelCallback | null;
    onCancelErrorStream: AiCancelErrorCallback | null;
    activeFinalizeCallback:
      | ((
          terminal: AiStreamTerminalKind,
          reason: AiStreamCancelReason | null,
          error: AppError | null,
        ) => void)
      | null;
    activeChannel: IpcChannelLike<IpcStreamFrame> | null;
    activeTransport: AiGenerationTransport | null;
    activeTransportInFlight: boolean;
  };
  readonly clearCallbacksAndSessionGen: () => void;
  readonly clearActiveChannelAndSession: () => void;
  readonly clearAllActiveTransportRefs: () => void;
  readonly restorePreGenerationDraft: (options?: {
    forceUneditedOnly?: boolean;
  }) => void;
  readonly clearPreGenerationDraftOnly: () => void;
  readonly markStreamCancelledLocal: (reason: AiStreamCancelReason) => void;
  readonly markStreamCompleted: () => void;
  readonly markStreamBackendCancelled: () => void;
  readonly markStreamFailed: (error: AppError) => void;
  readonly markPreviewInvalidatedLocal: (reason: AiStreamCancelReason) => void;
  readonly finishDraftOverlayOnCompleted: () => void;
  readonly clearActiveChannelOnly: () => void;
  readonly clearActiveTransportOnly: () => void;
}

/**
 * 中止当前进行中的 AI 流（10I P0-09 取消竞态闭环）：
 * - `uninvoked`：直接本地收口为已取消终态、释放 Channel 且绝不无谓调用后端取消；
 * - `in_flight`：置 `discardPreview = true` 停止更新草稿与预览，保持 Channel 开放直至收到真实终态帧或后端确认取消；
 * - 无传输层的纯本地流会话：本地废弃并保留原草稿。
 */
export function terminateActiveAiStream(
  port: AiStreamTerminationPort,
  reason: AiStreamCancelReason,
): void {
  const snap = port.getSnapshot();
  const prevIdentity = snap.activeStream;
  const cancelCb = snap.onCancelStream;
  const cancelErrCb = snap.onCancelErrorStream;
  const finalizeCb = snap.activeFinalizeCallback;
  const channelToCancel = snap.activeChannel;
  const transportForCancel = snap.activeTransport;
  const prevWindowId = snap.activeStreamWindowId;
  const wasStreaming = snap.streamPhase === 'streaming' && !snap.terminalSeen;
  const trackedSession =
    prevIdentity !== null
      ? (port.registry.trackedSessions.get(prevIdentity.requestId) ?? null)
      : null;
  const wasTransportInFlight =
    trackedSession !== null
      ? trackedSession.dispatchState === 'in_flight'
      : snap.activeTransportInFlight;

  port.clearCallbacksAndSessionGen();

  if (wasStreaming) {
    if (reason === 'manual_edit') {
      // P0-07：单字段手改时保留手改字段，并立即恢复另一未被手改字段的原稿
      port.restorePreGenerationDraft({ forceUneditedOnly: true });
    } else if (reason === 'adopted' || reason === 'committed') {
      port.clearPreGenerationDraftOnly();
    } else {
      port.restorePreGenerationDraft();
    }

    port.markStreamCancelledLocal(reason);

    // 分支 A：uninvoked -> 直接本地收口，不发后端取消
    if (trackedSession !== null && trackedSession.dispatchState === 'uninvoked') {
      port.registry.clearSessionTerminalGraceTimer(trackedSession);
      trackedSession.discardPreview = true;
      trackedSession.cancelReason = reason;
      trackedSession.dispatchState = 'terminal';
      port.registry.setRequestDispatchState(trackedSession.identity.requestId, 'terminal');
      port.registry.trackedSessions.delete(trackedSession.identity.requestId);
      const uninvokedCh = trackedSession.channel ?? channelToCancel;
      trackedSession.channel = null;
      port.clearAllActiveTransportRefs();
      if (uninvokedCh !== null && !uninvokedCh.isCancelled) {
        uninvokedCh.cancel();
      }

      port.registry.recordRequestTerminal(
        trackedSession.identity,
        'cancelled',
        reason,
        null,
        trackedSession.lastSeq,
        true,
      );
      port.registry.updateCancelLifecycle(
        {
          requestId: trackedSession.identity.requestId,
          operationId: trackedSession.identity.operationId,
          repoId: trackedSession.identity.repoId,
          windowId: prevWindowId,
          phase: 'cancelled',
          reason,
          localDiscarded: true,
          backendConfirmed: false,
          cancelledBeforeInvoke: true,
          dispatchState: 'uninvoked',
          attempts: 0,
          error: null,
        },
        true,
      );
      port.registry.notifyAiLifecycleListeners();
      trackedSession.finalizeDone('cancelled', reason, null);
      if (cancelCb !== null) {
        void cancelCb(trackedSession.identity, reason);
      }
      return;
    }

    // 分支 B：in_flight -> 停止更新草稿/预览，保持 Channel 开放等待后端真实终态或取消确认
    if (trackedSession !== null && trackedSession.dispatchState === 'in_flight') {
      port.registry.clearSessionTerminalGraceTimer(trackedSession);
      trackedSession.discardPreview = true;
      trackedSession.cancelReason = reason;
      port.clearActiveChannelAndSession();

      port.registry.updateCancelLifecycle({
        requestId: trackedSession.identity.requestId,
        operationId: trackedSession.identity.operationId,
        repoId: trackedSession.identity.repoId,
        windowId: prevWindowId,
        phase: 'local_discarded',
        reason,
        localDiscarded: true,
        backendConfirmed: false,
        cancelledBeforeInvoke: false,
        dispatchState: 'in_flight',
        attempts: 0,
        error: null,
      });

      void requestBackendCancel(
        port.registry,
        port.cancelDefaults,
        trackedSession.identity.requestId,
        trackedSession.transport,
        {
          operationId: trackedSession.identity.operationId,
          repoId: trackedSession.identity.repoId,
          windowId: prevWindowId,
          reason,
          onCancelError: cancelErrCb ?? trackedSession.onCancelError,
        },
      );

      if (cancelCb !== null) {
        void cancelCb(trackedSession.identity, reason);
      }
      return;
    }

    // 分支 C：无底层传输层的纯本地流会话（beginAiStream）-> 取消通道并本地废弃
    port.clearAllActiveTransportRefs();
    if (channelToCancel !== null && !channelToCancel.isCancelled) {
      channelToCancel.cancel();
    }

    if (prevIdentity !== null) {
      port.registry.setRequestDispatchState(prevIdentity.requestId, 'terminal');
      port.registry.recordRequestTerminal(
        prevIdentity,
        'cancelled',
        reason,
        null,
        snap.lastSeq,
        true,
      );
      port.registry.updateCancelLifecycle(
        {
          requestId: prevIdentity.requestId,
          operationId: prevIdentity.operationId,
          repoId: prevIdentity.repoId,
          windowId: prevWindowId,
          phase: 'local_discarded',
          reason,
          localDiscarded: true,
          backendConfirmed: false,
          cancelledBeforeInvoke: true,
          dispatchState: 'uninvoked',
          attempts: 0,
          error: null,
        },
        true,
      );
      port.registry.notifyAiLifecycleListeners();
    }

    finalizeCb?.('cancelled', reason, null);

    if (prevIdentity !== null && cancelCb !== null) {
      void cancelCb(prevIdentity, reason);
    }
  } else if (wasTransportInFlight && prevIdentity !== null) {
    // 末帧竞争保护：仅在尚未发起底层取消时发起一次清理，不静默重发已失败取消
    if (trackedSession !== null) {
      port.registry.clearSessionTerminalGraceTimer(trackedSession);
      trackedSession.discardPreview = true;
      trackedSession.cancelReason = reason;
    }
    if (!shouldSkipImplicitBackendCancel(port.registry, prevIdentity.requestId)) {
      void requestBackendCancel(
        port.registry,
        port.cancelDefaults,
        prevIdentity.requestId,
        trackedSession?.transport ?? transportForCancel,
        {
          operationId: prevIdentity.operationId,
          repoId: prevIdentity.repoId,
          windowId: prevWindowId,
          reason,
          onCancelError: cancelErrCb ?? trackedSession?.onCancelError,
        },
      );
    }
  } else {
    port.clearAllActiveTransportRefs();
    if (channelToCancel !== null && !channelToCancel.isCancelled) {
      channelToCancel.cancel();
    }
  }
}

/** 将已存在的 AI 预览标记为失效（禁止后续采纳，不修改用户草稿） */
export function invalidateExistingAiPreview(
  port: AiStreamTerminationPort,
  reason: AiStreamCancelReason,
): void {
  const snap = port.getSnapshot();
  if (snap.streamPhase === 'streaming') {
    terminateActiveAiStream(port, reason);
    return;
  }
  if (
    snap.activeStream !== null ||
    snap.streamPhase !== 'idle' ||
    snap.streamBuffer.length > 0
  ) {
    const tracked =
      snap.activeStream !== null
        ? (port.registry.trackedSessions.get(snap.activeStream.requestId) ?? null)
        : null;
    if (tracked !== null && tracked.dispatchState === 'in_flight') {
      port.registry.clearSessionTerminalGraceTimer(tracked);
      tracked.discardPreview = true;
      tracked.cancelReason = reason;
      if (!shouldSkipImplicitBackendCancel(port.registry, snap.activeStream!.requestId)) {
        void requestBackendCancel(
          port.registry,
          port.cancelDefaults,
          snap.activeStream!.requestId,
          tracked.transport,
          {
            operationId: snap.activeStream!.operationId,
            repoId: snap.activeStream!.repoId,
            windowId: snap.activeStreamWindowId,
            reason,
            onCancelError: snap.onCancelErrorStream ?? tracked.onCancelError,
          },
        );
      }
    } else if (snap.activeTransportInFlight && snap.activeStream !== null) {
      if (!shouldSkipImplicitBackendCancel(port.registry, snap.activeStream.requestId)) {
        void requestBackendCancel(
          port.registry,
          port.cancelDefaults,
          snap.activeStream.requestId,
          snap.activeTransport,
          {
            operationId: snap.activeStream.operationId,
            repoId: snap.activeStream.repoId,
            windowId: snap.activeStreamWindowId,
            reason,
            onCancelError: snap.onCancelErrorStream,
          },
        );
      }
      port.clearActiveTransportOnly();
    }
    if (snap.activeChannel !== null && !snap.activeChannel.isDisposed) {
      const keepOpenForTracked =
        tracked !== null &&
        tracked.dispatchState === 'in_flight' &&
        tracked.channel === snap.activeChannel;
      if (!keepOpenForTracked) {
        snap.activeChannel.dispose();
      }
      port.clearActiveChannelOnly();
    }
    port.markPreviewInvalidatedLocal(reason);
  }
}

/** 将当前活跃流收口为成功完成态 */
export function completeActiveAiStream(
  port: AiStreamTerminationPort,
  finalizedIdentity: AiStreamIdentity,
): void {
  const snap = port.getSnapshot();
  const finalizeCb = snap.activeFinalizeCallback;
  const channelToDispose = snap.activeChannel;
  port.markStreamCompleted();
  port.clearCallbacksAndSessionGen();
  port.clearAllActiveTransportRefs();
  port.finishDraftOverlayOnCompleted();
  port.registry.releaseTrackedSession(finalizedIdentity.requestId, true);
  if (channelToDispose !== null && !channelToDispose.isDisposed) {
    channelToDispose.dispose();
  }
  port.registry.recordRequestTerminal(finalizedIdentity, 'completed', null, null);
  finalizeCb?.('completed', null, null);
}

/** 将当前活跃流收口为后端确认已取消态（`cancelled` 帧与 `Cancelled` 传输错误共用） */
export function finalizeActiveStreamAsBackendCancelled(
  port: AiStreamTerminationPort,
  finalizedIdentity: AiStreamIdentity,
): void {
  const snap = port.getSnapshot();
  const finalizeCb = snap.activeFinalizeCallback;
  const channelToDispose = snap.activeChannel;
  const finalizedWindowId = finalizedIdentity.windowId ?? snap.activeStreamWindowId;
  port.restorePreGenerationDraft();
  port.markStreamBackendCancelled();
  port.clearCallbacksAndSessionGen();
  port.clearAllActiveTransportRefs();
  port.registry.releaseTrackedSession(finalizedIdentity.requestId, true);
  if (channelToDispose !== null && !channelToDispose.isDisposed) {
    channelToDispose.dispose();
  }
  port.registry.markBackendCancelSucceeded(finalizedIdentity.requestId, false);
  port.registry.recordRequestTerminal(
    finalizedIdentity,
    'cancelled',
    'user_cancel',
    null,
    snap.lastSeq,
    true,
  );
  port.registry.updateCancelLifecycle(
    {
      requestId: finalizedIdentity.requestId,
      operationId: finalizedIdentity.operationId,
      repoId: finalizedIdentity.repoId,
      windowId: finalizedWindowId,
      phase: 'cancelled',
      reason: 'user_cancel',
      localDiscarded: true,
      backendConfirmed: true,
      cancelledBeforeInvoke: false,
      dispatchState: 'terminal',
      attempts: port.registry.cancelStatuses.get(finalizedIdentity.requestId)?.attempts ?? 0,
      error: null,
    },
    true,
  );
  port.registry.refreshRemainingCancelError(finalizedIdentity.requestId);
  port.registry.notifyAiLifecycleListeners();
  finalizeCb?.('cancelled', 'user_cancel', null);
}

/** 将当前活跃流收口为失败或取消终态（供 `applyStreamFrame`、`handleTransportFailure` 与 `handleMissingTerminal` 共用） */
export function finalizeActiveStreamTerminalError(
  port: AiStreamTerminationPort,
  finalizedIdentity: AiStreamIdentity,
  normalizedErr: AppError,
  treatCancelledCodeAsCancel: boolean,
): void {
  if (treatCancelledCodeAsCancel && normalizedErr.code === 'Cancelled') {
    finalizeActiveStreamAsBackendCancelled(port, finalizedIdentity);
    return;
  }
  const snap = port.getSnapshot();
  const finalizeCb = snap.activeFinalizeCallback;
  const channelToDispose = snap.activeChannel;
  port.restorePreGenerationDraft();
  port.markStreamFailed(normalizedErr);
  port.clearCallbacksAndSessionGen();
  port.clearAllActiveTransportRefs();
  port.registry.releaseTrackedSession(finalizedIdentity.requestId, true);
  if (channelToDispose !== null && !channelToDispose.isDisposed) {
    channelToDispose.dispose();
  }
  port.registry.recordRequestTerminal(finalizedIdentity, 'failed', null, normalizedErr);
  finalizeCb?.('failed', null, normalizedErr);
}
