// 有界 AI 请求终态、派发状态、在途追踪会话与取消生命周期注册表（10E P0-05/P0-06 / 10I P0-09）

import type { AiCommitMode, IpcChannelLike, IpcStreamFrame } from '$lib/ipc';
import { normalizeAndSanitizeError, sanitizeAiError } from './ai-redaction';
import type {
  AiCancelErrorCallback,
  AiCancelLifecycleEvent,
  AiCancelRetryResult,
  AiCancelStatusRecord,
  AiGenerationTransport,
  AiRequestDispatchState,
  AiStreamCancelReason,
  AiStreamIdentity,
  AiStreamTerminalRecord,
} from './ai-types';
import { isIpcStreamFrame } from './ipc-adapter';
import {
  addBoundedSetEntry,
  normalizeOid,
  setBoundedMapEntry,
} from './primitives';
import type { AiStreamTerminalKind, AppError } from './types';

/** 单个按 requestId 独立追踪的 AI 传输会话（隔离取消后的开放 Channel 与宽限定时器） */
export interface TrackedAiRequestSession {
  readonly identity: AiStreamIdentity;
  readonly windowId: string;
  readonly transport: AiGenerationTransport;
  readonly onCancelError: AiCancelErrorCallback | null;
  dispatchState: AiRequestDispatchState;
  discardPreview: boolean;
  cancelReason: AiStreamCancelReason | null;
  channel: IpcChannelLike<IpcStreamFrame> | null;
  terminalGraceTimer: ReturnType<typeof setTimeout> | null;
  lastSeq: number;
  finalizeDone: (
    terminal: AiStreamTerminalKind,
    reason: AiStreamCancelReason | null,
    error: AppError | null,
  ) => void;
}

/** 构造 AI 会话终态与取消注册表所需的最小回调配置 */
export interface CreateAiSessionRegistryOptions {
  readonly maxRequestHistory: number;
  readonly maxSeenRequestIds: number;
  readonly getProtectedRequestId: () => string | null;
  readonly getFallbackTerminalMeta: () => {
    windowId: string;
    commitMode: AiCommitMode;
    baseOid: string | null;
    lastSeq: number;
  };
  readonly onDispatchStateChanged: (
    requestId: string,
    state: AiRequestDispatchState,
  ) => void;
  readonly onSessionReleased: (
    session: TrackedAiRequestSession,
    channel: IpcChannelLike<IpcStreamFrame> | null,
  ) => void;
  readonly onRequestSettled: (requestId: string) => void;
}

/**
 * 创建按 requestId 隔离的有界 AI 终态/取消/会话追踪注册表。
 * 严格维护单请求唯一终态（transitionCount === 1）、FIFO 有界淘汰及开放 Channel / 定时器的零泄漏回收。
 */
export function createAiSessionRegistry(options: CreateAiSessionRegistryOptions) {
  const { maxRequestHistory, maxSeenRequestIds } = options;

  let lastTerminalRecord = $state<AiStreamTerminalRecord | null>(null);
  let lastCancelError = $state<AppError | null>(null);
  let lastCancelErrorRequestId = $state<string | null>(null);
  let lastCancelRecord = $state<AiCancelStatusRecord | null>(null);
  let lastCancelLifecycle = $state<AiCancelLifecycleEvent | null>(null);
  let cancelLifecycleVersion = $state<number>(0);

  const seenRequestIds = new Set<string>();
  const requestTerminals = new Map<string, AiStreamTerminalRecord>();
  const requestDispatchStates = new Map<string, AiRequestDispatchState>();
  const trackedSessions = new Map<string, TrackedAiRequestSession>();
  const aiLifecycleListeners = new Set<() => void>();
  const inFlightBackendCancelPromises = new Map<string, Promise<AiCancelRetryResult>>();
  const succeededCancelRequestIds = new Set<string>();
  const cancelStatuses = new Map<string, AiCancelStatusRecord>();
  const cancelLifecycles = new Map<string, AiCancelLifecycleEvent>();
  const failedCancelTransports = new Map<string, AiGenerationTransport>();

  /** 清理单个追踪会话的终态帧宽限等待定时器（防定时器泄漏与过期触发，R2-NEW-P1-02） */
  function clearSessionTerminalGraceTimer(
    session: TrackedAiRequestSession | null,
  ): void {
    if (session !== null && session.terminalGraceTimer !== null) {
      clearTimeout(session.terminalGraceTimer);
      session.terminalGraceTimer = null;
    }
  }

  /** 清理全部在途追踪会话的终态帧宽限定时器 */
  function clearAllTerminalGraceTimers(): void {
    for (const session of trackedSessions.values()) {
      clearSessionTerminalGraceTimer(session);
    }
  }

  /** 登记已见 requestId，防止已注销或已取消的请求 ID 被复用导致迟到帧污染 */
  function markRequestIdSeen(requestId: string): void {
    addBoundedSetEntry(seenRequestIds, requestId, maxSeenRequestIds, requestId);
  }

  /** 通知全部 AI 终态与取消生命周期监听方（驱动生产 Activity 协调器即时收口，10I P0-09） */
  function notifyAiLifecycleListeners(): void {
    if (aiLifecycleListeners.size === 0) {
      return;
    }
    for (const listener of [...aiLifecycleListeners]) {
      try {
        listener();
      } catch {
        // 隔离外部观测回调异常，避免破坏流式与取消状态机
      }
    }
  }

  /** 订阅 AI 生成终态与取消生命周期变更事件（返回幂等退订函数） */
  function subscribeAiLifecycle(listener: () => void): () => void {
    aiLifecycleListeners.add(listener);
    return () => {
      aiLifecycleListeners.delete(listener);
    };
  }

  /** 写入有界请求派发状态（uninvoked / in_flight / terminal） */
  function setRequestDispatchState(
    requestId: string,
    state: AiRequestDispatchState,
  ): void {
    setBoundedMapEntry(
      requestDispatchStates,
      requestId,
      state,
      maxRequestHistory,
      options.getProtectedRequestId(),
    );
    options.onDispatchStateChanged(requestId, state);
  }

  /** 为单个 requestId 写入有界唯一终态记录（FIFO 淘汰）；已存在终态时直接忽略以杜绝二次终态跳变 */
  function recordRequestTerminal(
    identity: AiStreamIdentity,
    terminal: AiStreamTerminalKind,
    reason: AiStreamCancelReason | null,
    error: AppError | null,
    seqOverride?: number,
    silent = false,
  ): boolean {
    if (requestTerminals.has(identity.requestId)) {
      return false;
    }
    const fallback = options.getFallbackTerminalMeta();
    const sanitizedError = sanitizeAiError(error);
    const record: AiStreamTerminalRecord = {
      requestId: identity.requestId,
      operationId: identity.operationId,
      repoId: identity.repoId,
      windowId: identity.windowId ?? fallback.windowId,
      indexVersion: identity.indexVersion,
      draftRevision: identity.draftRevision,
      commitMode: identity.commitMode ?? fallback.commitMode,
      baseOid:
        identity.baseOid !== undefined
          ? normalizeOid(identity.baseOid)
          : fallback.baseOid,
      terminal,
      reason,
      error: sanitizedError,
      lastSeq: seqOverride ?? fallback.lastSeq,
      terminalTransitionCount: 1,
    };
    setBoundedMapEntry(
      requestTerminals,
      identity.requestId,
      record,
      maxRequestHistory,
      options.getProtectedRequestId(),
    );
    lastTerminalRecord = record;
    if (!silent) {
      notifyAiLifecycleListeners();
    }
    return true;
  }

  /** 推进单个 requestId 的取消生命周期并保持底层已确认终态单调不可逆（10E P0-06 / 10I P0-09） */
  function updateCancelLifecycle(
    event: AiCancelLifecycleEvent,
    silent = false,
  ): void {
    const existing = cancelLifecycles.get(event.requestId);
    if (
      existing !== undefined &&
      existing.phase === 'cancelled' &&
      (existing.backendConfirmed || existing.cancelledBeforeInvoke === true)
    ) {
      return;
    }
    const merged: AiCancelLifecycleEvent = {
      ...event,
      operationId: event.operationId ?? existing?.operationId ?? null,
      repoId: event.repoId ?? existing?.repoId ?? null,
      reason: event.reason ?? existing?.reason ?? null,
      localDiscarded: event.localDiscarded || (existing?.localDiscarded ?? false),
      backendConfirmed: event.backendConfirmed || (existing?.backendConfirmed ?? false),
      cancelledBeforeInvoke:
        event.cancelledBeforeInvoke ?? existing?.cancelledBeforeInvoke ?? false,
      dispatchState:
        event.dispatchState ??
        existing?.dispatchState ??
        requestDispatchStates.get(event.requestId),
    };
    setBoundedMapEntry(
      cancelLifecycles,
      merged.requestId,
      merged,
      maxRequestHistory,
      options.getProtectedRequestId(),
    );
    lastCancelLifecycle = merged;
    cancelLifecycleVersion += 1;
    if (!silent) {
      notifyAiLifecycleListeners();
    }
  }

  /** 写入有界取消状态记录并同步最新记录 */
  function setCancelStatusRecord(record: AiCancelStatusRecord): void {
    setBoundedMapEntry(
      cancelStatuses,
      record.requestId,
      record,
      maxRequestHistory,
      options.getProtectedRequestId(),
    );
    lastCancelRecord = record;
  }

  /** 标记底层取消命令已成功并清理对应的失败传输缓存 */
  function markBackendCancelSucceeded(
    requestId: string,
    protectActive = true,
  ): void {
    addBoundedSetEntry(
      succeededCancelRequestIds,
      requestId,
      maxRequestHistory,
      protectActive ? options.getProtectedRequestId() : null,
    );
    failedCancelTransports.delete(requestId);
  }

  /** 记录底层取消失败的传输实例与最近取消错误，供用户显式重试 */
  function recordCancelFailure(
    requestId: string,
    transport: AiGenerationTransport,
    failRecord: AiCancelStatusRecord,
    sanitizedErr: AppError,
  ): void {
    setBoundedMapEntry(
      failedCancelTransports,
      requestId,
      transport,
      maxRequestHistory,
      options.getProtectedRequestId(),
    );
    setCancelStatusRecord(failRecord);
    lastCancelError = sanitizedErr;
    lastCancelErrorRequestId = requestId;
  }

  /** 当某个失败取消请求最终解决或后端已到达真实终态后，清理该请求的陈旧取消失败态 */
  function refreshRemainingCancelError(resolvedRequestId: string): void {
    if (lastCancelErrorRequestId !== resolvedRequestId) {
      return;
    }
    let nextFailed: AiCancelStatusRecord | null = null;
    for (const record of cancelStatuses.values()) {
      if (record.status === 'failed' && record.error !== null) {
        nextFailed = record;
      }
    }
    if (nextFailed !== null) {
      lastCancelError = nextFailed.error;
      lastCancelErrorRequestId = nextFailed.requestId;
    } else {
      lastCancelError = null;
      lastCancelErrorRequestId = null;
    }
  }

  /** 释放并从活跃映射摘除已进入终态的传输会话（确保 Channel 与宽限定时器零泄漏） */
  function releaseTrackedSession(
    requestId: string,
    disposeChannel = true,
  ): TrackedAiRequestSession | null {
    const session = trackedSessions.get(requestId) ?? null;
    if (session === null) {
      setRequestDispatchState(requestId, 'terminal');
      return null;
    }
    clearSessionTerminalGraceTimer(session);
    session.dispatchState = 'terminal';
    setRequestDispatchState(requestId, 'terminal');
    trackedSessions.delete(requestId);
    const ch = session.channel;
    session.channel = null;
    options.onSessionReleased(session, ch);
    if (disposeChannel && ch !== null && !ch.isDisposed) {
      ch.dispose();
    }
    return session;
  }

  /** 释放全部剩余追踪会话（用于 dispose/reset 彻底回收 Channel 与定时器） */
  function releaseAllTrackedSessions(): void {
    for (const [reqId] of [...trackedSessions.entries()]) {
      releaseTrackedSession(reqId, true);
    }
    trackedSessions.clear();
  }

  /**
   * 收口处于 `in_flight` 且已开启 `discardPreview` 的取消竞态请求（10I P0-09）：
   * - 绝不覆盖用户草稿或新会话预览；
   * - 释放持续监听终态帧的 Channel、清理陈旧取消失败态、写入唯一真实终态并通知生产 Activity 协调器收口。
   */
  function settleDiscardedInFlightSession(
    session: TrackedAiRequestSession,
    terminal: AiStreamTerminalKind,
    reason: AiStreamCancelReason | null,
    error: AppError | null,
  ): void {
    const reqId = session.identity.requestId;
    if (session.dispatchState === 'terminal' || requestTerminals.has(reqId)) {
      return;
    }

    releaseTrackedSession(reqId, true);
    options.onRequestSettled(reqId);

    failedCancelTransports.delete(reqId);
    const prevCancelStatus = cancelStatuses.get(reqId);
    if (prevCancelStatus !== undefined && prevCancelStatus.status === 'failed') {
      const resolvedRecord: AiCancelStatusRecord = {
        ...prevCancelStatus,
        status: 'succeeded',
        error: null,
      };
      setBoundedMapEntry(
        cancelStatuses,
        reqId,
        resolvedRecord,
        maxRequestHistory,
        options.getProtectedRequestId(),
      );
      if (lastCancelRecord?.requestId === reqId) {
        lastCancelRecord = resolvedRecord;
      }
    }
    refreshRemainingCancelError(reqId);

    // 先写入唯一终态记录，再更新取消生命周期，最后统一通知监听方，确保回调读取到完整一致的终态
    recordRequestTerminal(session.identity, terminal, reason, error, session.lastSeq, true);

    if (terminal === 'cancelled') {
      markBackendCancelSucceeded(reqId, true);
      updateCancelLifecycle(
        {
          requestId: reqId,
          operationId: session.identity.operationId,
          repoId: session.identity.repoId,
          windowId: session.windowId,
          phase: 'cancelled',
          reason: reason ?? session.cancelReason ?? 'user_cancel',
          localDiscarded: true,
          backendConfirmed: true,
          cancelledBeforeInvoke: false,
          dispatchState: 'terminal',
          attempts: cancelStatuses.get(reqId)?.attempts ?? 0,
          error: null,
        },
        true,
      );
    } else {
      updateCancelLifecycle(
        {
          requestId: reqId,
          operationId: session.identity.operationId,
          repoId: session.identity.repoId,
          windowId: session.windowId,
          phase: 'local_discarded',
          reason: session.cancelReason ?? 'user_cancel',
          localDiscarded: true,
          backendConfirmed: false,
          cancelledBeforeInvoke: false,
          dispatchState: 'terminal',
          attempts: cancelStatuses.get(reqId)?.attempts ?? 0,
          error: null,
        },
        true,
      );
    }

    notifyAiLifecycleListeners();
    session.finalizeDone(terminal, reason, error);
  }

  /** 处理 `in_flight` 取消后在开放 Channel 上继续接收的帧：丢弃预览增量，仅收口真实终态帧（10I P0-09） */
  function handleDiscardedInFlightFrame(
    session: TrackedAiRequestSession,
    frame: IpcStreamFrame,
  ): boolean {
    if (
      session.dispatchState !== 'in_flight' ||
      requestTerminals.has(session.identity.requestId)
    ) {
      return false;
    }
    if (!isIpcStreamFrame(frame)) {
      return false;
    }
    const frameRequestId =
      frame.kind === 'progress' ? (frame.requestId ?? null) : frame.requestId;
    if (
      frameRequestId !== session.identity.requestId ||
      frame.operationId !== session.identity.operationId
    ) {
      return false;
    }
    if (frame.seq <= session.lastSeq) {
      return false;
    }
    session.lastSeq = frame.seq;

    // 已开启 discardPreview：严禁再更新草稿或流式预览文本
    if (frame.kind === 'progress' || frame.kind === 'delta') {
      return false;
    }

    if (frame.kind === 'completed') {
      settleDiscardedInFlightSession(session, 'completed', null, null);
      return true;
    }
    if (frame.kind === 'failed') {
      settleDiscardedInFlightSession(
        session,
        'failed',
        null,
        normalizeAndSanitizeError(frame.error),
      );
      return true;
    }
    if (frame.kind === 'cancelled') {
      settleDiscardedInFlightSession(
        session,
        'cancelled',
        session.cancelReason ?? 'user_cancel',
        null,
      );
      return true;
    }
    return false;
  }

  /** 统计当前所有活跃追踪会话中尚未触发的终态帧宽限定时器数量 */
  function countPendingTerminalGraceTimers(): number {
    let count = 0;
    for (const session of trackedSessions.values()) {
      if (session.terminalGraceTimer !== null) {
        count += 1;
      }
    }
    return count;
  }

  /** 查询指定 requestId 的底层派发阶段（uninvoked / in_flight / terminal，10I P0-09） */
  function getRequestDispatchState(requestId: string): AiRequestDispatchState | null {
    return (
      trackedSessions.get(requestId)?.dispatchState ??
      requestDispatchStates.get(requestId) ??
      null
    );
  }

  /** 完整清空全部请求历史、取消状态、监听及追踪会话（供 reset() 使用） */
  function resetAll(): void {
    clearAllTerminalGraceTimers();
    releaseAllTrackedSessions();
    seenRequestIds.clear();
    requestTerminals.clear();
    requestDispatchStates.clear();
    inFlightBackendCancelPromises.clear();
    succeededCancelRequestIds.clear();
    cancelStatuses.clear();
    cancelLifecycles.clear();
    failedCancelTransports.clear();
    lastTerminalRecord = null;
    lastCancelError = null;
    lastCancelErrorRequestId = null;
    lastCancelRecord = null;
    lastCancelLifecycle = null;
    cancelLifecycleVersion = 0;
  }

  return {
    seenRequestIds,
    requestTerminals,
    requestDispatchStates,
    trackedSessions,
    inFlightBackendCancelPromises,
    succeededCancelRequestIds,
    cancelStatuses,
    cancelLifecycles,
    failedCancelTransports,
    get lastTerminalRecord() {
      return lastTerminalRecord;
    },
    get lastCancelError() {
      return lastCancelError;
    },
    get lastCancelErrorRequestId() {
      return lastCancelErrorRequestId;
    },
    get lastCancelRecord() {
      return lastCancelRecord;
    },
    get lastCancelLifecycle() {
      return lastCancelLifecycle;
    },
    get cancelLifecycleVersion() {
      return cancelLifecycleVersion;
    },
    get requestTerminalHistorySize() {
      return requestTerminals.size;
    },
    get pendingBackendCancelCount() {
      return inFlightBackendCancelPromises.size;
    },
    clearSessionTerminalGraceTimer,
    clearAllTerminalGraceTimers,
    markRequestIdSeen,
    notifyAiLifecycleListeners,
    subscribeAiLifecycle,
    setRequestDispatchState,
    recordRequestTerminal,
    updateCancelLifecycle,
    setCancelStatusRecord,
    markBackendCancelSucceeded,
    recordCancelFailure,
    refreshRemainingCancelError,
    releaseTrackedSession,
    releaseAllTrackedSessions,
    settleDiscardedInFlightSession,
    handleDiscardedInFlightFrame,
    countPendingTerminalGraceTimers,
    getRequestDispatchState,
    notifyRequestSettled: options.onRequestSettled,
    resetAll,
  };
}

export type AiSessionRegistry = ReturnType<typeof createAiSessionRegistry>;
