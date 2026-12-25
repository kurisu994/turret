// AI 流式预览响应式状态容器：持有预览信号、派生采纳门控、注册表与活跃传输绑定

import type {
  AiCommitMode,
  AiGenerateCommitRequest,
  IpcChannelLike,
  IpcStreamFrame,
} from '$lib/ipc';
import type { BackendCancelDefaults } from './ai-cancel-workflow';
import { createAiDraftOverlay } from './ai-draft-overlay.svelte';
import {
  createAiSessionRegistry,
  type TrackedAiRequestSession,
} from './ai-session-registry.svelte';
import {
  completeActiveAiStream,
  finalizeActiveStreamAsBackendCancelled,
  finalizeActiveStreamTerminalError,
  invalidateExistingAiPreview,
  terminateActiveAiStream,
  type AiStreamTerminationPort,
} from './ai-stream-termination';
import type {
  AiActiveStreamMetadata,
  AiCancelErrorCallback,
  AiDraftSnapshot,
  AiGenerationTransport,
  AiRequestDispatchState,
  AiStreamCancelCallback,
  AiStreamCancelReason,
  AiStreamIdentity,
} from './ai-types';
import { normalizeOid } from './primitives';
import { normalizeConfirmedAiConfigBinding } from './store-config';
import type {
  AiConfirmedConfigBinding,
  AiControlsUiState,
  AiStreamApplyMode,
  AiStreamPhase,
  AiStreamTerminalKind,
  AppError,
} from './types';

/** AI 流式预览状态容器与外部编辑器/Amend 协调所需的最小接口 */
export interface AiStreamSessionHostPort {
  readonly storeInstanceId: string;
  readonly initialWindowId: string;
  readonly defaultOnCancelError: AiCancelErrorCallback | null;
  readonly maxRequestHistory: number;
  readonly maxSeenRequestIds: number;
  readonly initialConfirmedAiConfigBinding: AiConfirmedConfigBinding | null;
  readonly getRepoId: () => string | null;
  readonly getWindowId: () => string;
  readonly getRepoSwitchGeneration: () => number;
  readonly isDisposed: () => boolean;
  readonly getDraftSnapshot: () => {
    subject: string;
    body: string;
    draftRevision: number;
  };
  readonly getRepoStreamContext: () => {
    knownIndexVersion: number | null;
    knownHeadOid: string | null;
    hasKnownHeadOid: boolean;
    amend: boolean;
    hasAmendBaselineHead: boolean;
  };
  readonly resolveAiBaseOid: (fallbackHeadOid?: string | null) => string | null;
  readonly isBaseOidMatchingCurrentContext: (candidateBaseOid: string | null) => boolean;
  readonly bindRepoAndIndexForStream: (repoId: string, indexVersion: number) => void;
  readonly setDraftTextRaw: (subject: string, body: string) => boolean;
  readonly applyAdoptedDraft: (subject: string, body: string) => void;
  readonly persistAllSlots: () => void;
}

/** 打开新本地流式会话所需的完整初始绑定数据 */
export interface OpenAiStreamStateParams {
  identity: AiStreamIdentity;
  amend: boolean;
  commitMode: AiCommitMode;
  baseOid: string | null;
  hasBaseOid: boolean;
  headOid: string | null;
  hasHeadOid: boolean;
  windowId: string;
  preGenerationDraft: AiDraftSnapshot;
  onCancel: AiStreamCancelCallback | null;
}

/** 传输层绑定单次 AI 生成请求到当前流式会话的参数 */
export interface BindTransportSessionParams {
  applyMode: AiStreamApplyMode;
  request: AiGenerateCommitRequest;
  commitMode: AiCommitMode;
  explicitBaseOid?: string | null;
  windowId: string;
  transport: AiGenerationTransport;
  onCancelError: AiCancelErrorCallback | null;
  session: TrackedAiRequestSession;
  finalizeSession: (
    terminal: AiStreamTerminalKind,
    reason: AiStreamCancelReason | null,
    error: AppError | null,
  ) => void;
}

/**
 * 创建 AI 流式预览响应式状态容器：
 * 持有 AI 预览 `$state`/`$derived` 信号、原稿覆盖层、有界终态注册表及受控状态迁移方法。
 */
export function createAiStreamSession(host: AiStreamSessionHostPort) {
  let streamPhase = $state<AiStreamPhase>('idle');
  let activeStream = $state<AiStreamIdentity | null>(null);
  let activeRequest = $state<AiGenerateCommitRequest | null>(null);
  let streamBuffer = $state<string>('');
  let previewSubject = $state<string>('');
  let previewBody = $state<string>('');
  let lastSeq = $state<number>(0);
  let terminalSeen = $state<boolean>(false);
  let streamError = $state<AppError | null>(null);
  let streamProgressMessage = $state<string | null>(null);
  let cancelledByManualEdit = $state<boolean>(false);
  let previewInvalidated = $state<boolean>(false);
  let previewInvalidReason = $state<AiStreamCancelReason | null>(null);
  let activeStreamAmend = $state<boolean>(false);
  let activeStreamCommitMode = $state<AiCommitMode>('normal');
  let activeStreamBaseOid = $state<string | null>(null);
  let activeStreamHasBaseOid = $state<boolean>(false);
  let activeStreamHeadOid = $state<string | null>(null);
  let activeStreamHasHeadOid = $state<boolean>(false);
  let activeStreamWindowId = $state<string>(host.initialWindowId);
  let streamSessionGeneration = $state<number>(0);
  let discardPreview = $state<boolean>(false);
  let activeDispatchState = $state<AiRequestDispatchState | null>(null);
  let confirmedAiConfigBinding = $state<AiConfirmedConfigBinding | null>(
    normalizeConfirmedAiConfigBinding(host.initialConfirmedAiConfigBinding),
  );

  let onCancelStream: AiStreamCancelCallback | null = null;
  let onCancelErrorStream: AiCancelErrorCallback | null = null;
  let activeChannel: IpcChannelLike<IpcStreamFrame> | null = null;
  let activeTransport: AiGenerationTransport | null = null;
  let activeTransportRequestId: string | null = null;
  let activeTransportInFlight = false;
  let activeSession: TrackedAiRequestSession | null = null;
  let activeFinalizeCallback:
    | ((
        terminal: AiStreamTerminalKind,
        reason: AiStreamCancelReason | null,
        error: AppError | null,
      ) => void)
    | null = null;
  let activeStreamSessionGen = 0;

  const draftOverlay = createAiDraftOverlay({
    getDraftSnapshot: host.getDraftSnapshot,
    setDraftTextRaw: host.setDraftTextRaw,
    persistAllSlots: host.persistAllSlots,
  });

  const registry = createAiSessionRegistry({
    maxRequestHistory: host.maxRequestHistory,
    maxSeenRequestIds: host.maxSeenRequestIds,
    getProtectedRequestId: () => activeStream?.requestId ?? null,
    getFallbackTerminalMeta: () => ({
      windowId: activeStreamWindowId,
      commitMode: activeStreamCommitMode,
      baseOid: activeStreamBaseOid,
      lastSeq,
    }),
    onDispatchStateChanged: (reqId, nextState) => {
      if (activeStream?.requestId === reqId) {
        activeDispatchState = nextState;
      }
    },
    onSessionReleased: (session, ch) => {
      if (activeSession === session) {
        activeSession = null;
      }
      if (activeChannel === ch) {
        activeChannel = null;
      }
    },
    onRequestSettled: (reqId) => {
      if (activeTransportRequestId === reqId) {
        activeTransportInFlight = false;
        activeTransport = null;
        activeTransportRequestId = null;
      }
    },
  });

  const cancelDefaults: BackendCancelDefaults = {
    getRepoId: host.getRepoId,
    getWindowId: host.getWindowId,
    getFallbackOnCancelError: () => onCancelErrorStream ?? host.defaultOnCancelError,
  };

  // ── 派生状态机与可采纳性判定 ──
  const isGenerating = $derived<boolean>(streamPhase === 'streaming' && !terminalSeen);
  const aiUiState = $derived.by<AiControlsUiState>(() => {
    switch (streamPhase) {
      case 'streaming':
        return 'generating';
      case 'completed':
        return 'completed';
      case 'cancelled':
        return 'cancelled';
      case 'failed':
        return 'error';
      case 'idle':
        return 'idle';
    }
  });

  const activeStreamMeta = $derived<AiActiveStreamMetadata | null>(
    activeStream === null
      ? null
      : {
          requestId: activeStream.requestId,
          operationId: activeStream.operationId,
          repoId: activeStream.repoId,
          windowId: activeStreamWindowId,
          indexVersion: activeStream.indexVersion,
          draftRevision: activeStream.draftRevision,
          commitMode: activeStreamCommitMode,
          baseOid: activeStreamBaseOid,
        },
  );

  const hasPreviewText = $derived<boolean>(
    previewSubject.trim().length > 0 ||
      previewBody.trim().length > 0 ||
      streamBuffer.trim().length > 0,
  );
  const baseOidMatchesActiveStream = $derived.by<boolean>(() => {
    const repoCtx = host.getRepoStreamContext();
    if (
      activeStreamHasHeadOid &&
      repoCtx.hasKnownHeadOid &&
      activeStreamHeadOid !== repoCtx.knownHeadOid
    ) {
      return false;
    }
    return !activeStreamHasBaseOid || host.isBaseOidMatchingCurrentContext(activeStreamBaseOid);
  });
  const canAdoptPreview = $derived.by<boolean>(() => {
    const repoId = host.getRepoId();
    const repoCtx = host.getRepoStreamContext();
    const draft = host.getDraftSnapshot();
    return (
      !previewInvalidated &&
      activeStream !== null &&
      (streamPhase === 'completed' || streamPhase === 'streaming') &&
      hasPreviewText &&
      (repoId === null || activeStream.repoId === repoId) &&
      activeStreamWindowId === host.getWindowId() &&
      (repoCtx.knownIndexVersion === null ||
        activeStream.indexVersion === repoCtx.knownIndexVersion) &&
      baseOidMatchesActiveStream &&
      activeStream.draftRevision === draft.draftRevision &&
      activeStreamAmend === repoCtx.amend
    );
  });

  const terminationPort: AiStreamTerminationPort = {
    registry,
    cancelDefaults,
    getSnapshot: () => ({
      activeStream,
      streamPhase,
      terminalSeen,
      streamBuffer,
      lastSeq,
      activeStreamWindowId,
      onCancelStream,
      onCancelErrorStream,
      activeFinalizeCallback,
      activeChannel,
      activeTransport,
      activeTransportInFlight,
    }),
    clearCallbacksAndSessionGen: () => {
      onCancelStream = null;
      onCancelErrorStream = null;
      activeFinalizeCallback = null;
      activeStreamSessionGen = 0;
    },
    clearActiveChannelAndSession: () => {
      activeChannel = null;
      activeSession = null;
    },
    clearAllActiveTransportRefs: () => {
      activeChannel = null;
      activeTransport = null;
      activeTransportRequestId = null;
      activeTransportInFlight = false;
      activeSession = null;
    },
    restorePreGenerationDraft: draftOverlay.restoreUneditedFields,
    clearPreGenerationDraftOnly: draftOverlay.clearBackup,
    markStreamCancelledLocal: (reason) => {
      streamPhase = 'cancelled';
      terminalSeen = true;
      discardPreview = true;
      previewInvalidated = true;
      previewInvalidReason = reason;
      streamProgressMessage = null;
      if (reason === 'manual_edit') {
        cancelledByManualEdit = true;
      }
    },
    markStreamCompleted: () => {
      terminalSeen = true;
      streamPhase = 'completed';
      streamProgressMessage = null;
    },
    markStreamBackendCancelled: () => {
      terminalSeen = true;
      streamPhase = 'cancelled';
      streamProgressMessage = null;
      previewInvalidated = true;
      previewInvalidReason = 'user_cancel';
    },
    markStreamFailed: (error) => {
      terminalSeen = true;
      streamPhase = 'failed';
      streamError = error;
      streamProgressMessage = null;
      previewInvalidated = true;
      previewInvalidReason = null;
    },
    markPreviewInvalidatedLocal: (reason) => {
      terminalSeen = true;
      activeStreamSessionGen = 0;
      previewInvalidated = true;
      previewInvalidReason = reason;
      streamProgressMessage = null;
      onCancelStream = null;
      onCancelErrorStream = null;
      activeFinalizeCallback = null;
    },
    finishDraftOverlayOnCompleted: draftOverlay.finishOnStreamCompleted,
    clearActiveChannelOnly: () => {
      activeChannel = null;
    },
    clearActiveTransportOnly: () => {
      activeTransportInFlight = false;
      activeTransport = null;
      activeTransportRequestId = null;
    },
  };

  /** 同步或清除当前已获后端确认的 AI 配置绑定（P0-07 / R2-NEW-P0-01） */
  function setConfirmedAiConfigBinding(
    binding: AiConfirmedConfigBinding | null,
  ): void {
    confirmedAiConfigBinding = normalizeConfirmedAiConfigBinding(binding);
  }

  /** 在槽位持久化时保护 direct 流式生成期间尚未被用户手改的原始草稿文本 */
  function resolvePersistedDraftText(
    currentSubject: string,
    currentBody: string,
  ): { subject: string; body: string } {
    return draftOverlay.resolvePersistedDraftText(
      streamPhase === 'streaming' && !terminalSeen,
      currentSubject,
      currentBody,
    );
  }

  /** 中止当前进行中的 AI 流 */
  function terminateActiveStream(
    reason: AiStreamCancelReason = 'user_cancel',
  ): void {
    terminateActiveAiStream(terminationPort, reason);
  }

  /** 将已存在的 AI 预览标记为失效（禁止后续采纳，不修改用户草稿） */
  function invalidateExistingPreview(reason: AiStreamCancelReason): void {
    invalidateExistingAiPreview(terminationPort, reason);
  }

  /** 清空全部 AI 流式预览状态（不触碰用户草稿；保留仍在等后端终态的 in_flight 取消 Channel） */
  function clearPreviewState(): void {
    if (activeChannel !== null && !activeChannel.isDisposed) {
      const keepOpenForTracked =
        activeStream !== null &&
        registry.trackedSessions.get(activeStream.requestId)?.dispatchState ===
          'in_flight' &&
        registry.trackedSessions.get(activeStream.requestId)?.channel === activeChannel;
      if (!keepOpenForTracked) {
        activeChannel.dispose();
      }
    }
    const repoCtx = host.getRepoStreamContext();
    streamPhase = 'idle';
    activeStream = null;
    activeRequest = null;
    streamBuffer = '';
    previewSubject = '';
    previewBody = '';
    lastSeq = 0;
    terminalSeen = false;
    discardPreview = false;
    activeDispatchState = null;
    streamError = null;
    streamProgressMessage = null;
    cancelledByManualEdit = false;
    previewInvalidated = false;
    previewInvalidReason = null;
    activeStreamAmend = repoCtx.amend;
    activeStreamCommitMode = repoCtx.amend ? 'amend' : 'normal';
    activeStreamBaseOid = null;
    activeStreamHasBaseOid = false;
    activeStreamHeadOid = null;
    activeStreamHasHeadOid = false;
    activeStreamWindowId = host.getWindowId();
    draftOverlay.resetForClearPreview();
    activeChannel = null;
    activeTransport = null;
    activeTransportRequestId = null;
    activeTransportInFlight = false;
    activeSession = null;
    activeFinalizeCallback = null;
    activeStreamSessionGen = 0;
    onCancelStream = null;
    onCancelErrorStream = null;
  }

  /** 打开全新活跃流式会话的响应式状态 */
  function openStreamState(params: OpenAiStreamStateParams): void {
    streamSessionGeneration += 1;
    activeStreamSessionGen = streamSessionGeneration;
    registry.markRequestIdSeen(params.identity.requestId);

    activeStream = params.identity;
    activeStreamAmend = params.amend;
    activeStreamCommitMode = params.commitMode;
    activeStreamBaseOid = params.baseOid;
    activeStreamHasBaseOid = params.hasBaseOid;
    activeStreamHeadOid = params.headOid;
    activeStreamHasHeadOid = params.hasHeadOid;
    activeStreamWindowId = params.windowId;
    activeRequest = {
      repoId: params.identity.repoId,
      requestId: params.identity.requestId,
      operationId: params.identity.operationId,
      indexVersion: params.identity.indexVersion,
      commitMode: params.commitMode,
      baseOid: params.identity.baseOid ?? null,
      draftRevision: params.identity.draftRevision,
    };
    draftOverlay.captureForNewStream(params.preGenerationDraft);
    streamPhase = 'streaming';
    streamBuffer = '';
    previewSubject = '';
    previewBody = '';
    lastSeq = 0;
    terminalSeen = false;
    discardPreview = false;
    activeSession = null;
    registry.setRequestDispatchState(params.identity.requestId, 'uninvoked');
    streamError = null;
    streamProgressMessage = null;
    cancelledByManualEdit = false;
    previewInvalidated = false;
    previewInvalidReason = null;
    onCancelStream = params.onCancel;
    onCancelErrorStream = host.defaultOnCancelError;
  }

  /** 推进单调帧序号 */
  function advanceSeq(seq: number): void {
    lastSeq = seq;
    if (
      activeSession !== null &&
      activeStream !== null &&
      activeSession.identity.requestId === activeStream.requestId
    ) {
      activeSession.lastSeq = seq;
    }
  }

  /** 更新流式进度文案 */
  function setProgressMessage(message: string): void {
    streamProgressMessage = message;
  }

  /** 追加 delta 文本并更新预览与 direct 模式下未手改字段的草稿展示 */
  function appendDeltaChunk(
    chunk: string,
    parsePreview: (buffer: string) => { subject: string; body: string },
  ): void {
    streamBuffer += chunk;
    const parsed = parsePreview(streamBuffer);
    previewSubject = parsed.subject;
    previewBody = parsed.body;
    draftOverlay.applyDirectDelta(parsed);
  }

  /** 供传输层运行器将新建传输会话绑定到当前活跃流 */
  function bindTransportSession(params: BindTransportSessionParams): void {
    draftOverlay.setApplyMode(params.applyMode);
    activeRequest = params.request;
    activeStreamCommitMode = params.commitMode;
    if (params.explicitBaseOid !== undefined) {
      activeStreamBaseOid = normalizeOid(params.explicitBaseOid);
      activeStreamHasBaseOid = true;
    }
    activeStreamWindowId = params.windowId;
    activeTransport = params.transport;
    activeTransportRequestId = params.request.requestId;
    activeTransportInFlight = false;
    onCancelErrorStream = params.onCancelError;
    activeFinalizeCallback = params.finalizeSession;
    registry.trackedSessions.set(params.session.identity.requestId, params.session);
    activeSession = params.session;
    registry.setRequestDispatchState(params.session.identity.requestId, 'uninvoked');
  }

  /** 将安全 Channel 挂接到当前追踪会话 */
  function attachChannelToActiveSession(
    session: TrackedAiRequestSession,
    channel: IpcChannelLike<IpcStreamFrame>,
  ): void {
    session.channel = channel;
    activeChannel = channel;
  }

  /** 标记追踪会话已正式发出底层 invoke 进入 in_flight 态 */
  function markSessionDispatchedInFlight(session: TrackedAiRequestSession): void {
    session.dispatchState = 'in_flight';
    registry.setRequestDispatchState(session.identity.requestId, 'in_flight');
    if (activeSession === session) {
      activeTransportInFlight = true;
    }
  }

  /** 在底层传输 Promise 结束时按需清理当前活跃传输引用 */
  function clearTransportRefIfMatch(requestId: string): void {
    if (activeTransportRequestId === requestId) {
      activeTransportInFlight = false;
      activeTransport = null;
      activeTransportRequestId = null;
    }
  }

  /** 查询指定或当前请求是否已开启 discardPreview（10I P0-09） */
  function isPreviewDiscarded(requestId?: string): boolean {
    if (requestId !== undefined) {
      const tracked = registry.trackedSessions.get(requestId);
      if (tracked !== undefined) {
        return tracked.discardPreview;
      }
      return registry.cancelLifecycles.get(requestId)?.localDiscarded ?? false;
    }
    return discardPreview;
  }

  /** 等待指定请求的在途底层取消 Promise 落定 */
  async function awaitInFlightBackendCancel(requestId: string | null): Promise<void> {
    if (requestId === null) {
      return;
    }
    const inFlight = registry.inFlightBackendCancelPromises.get(requestId);
    if (inFlight !== undefined) {
      await inFlight;
    }
  }

  /** Store 完整重置时清理流式预览、配置绑定与全部请求历史 */
  function resetAll(): void {
    streamSessionGeneration += 1;
    registry.clearAllTerminalGraceTimers();
    if (streamPhase === 'streaming') {
      terminateActiveStream('reset');
    }
    registry.resetAll();
    clearPreviewState();
    confirmedAiConfigBinding = null;
  }

  return {
    registry,
    cancelDefaults,
    host,
    get streamPhase() {
      return streamPhase;
    },
    get isGenerating() {
      return isGenerating;
    },
    get aiUiState() {
      return aiUiState;
    },
    get activeStream() {
      return activeStream;
    },
    get activeStreamMeta() {
      return activeStreamMeta;
    },
    get activeRequest() {
      return activeRequest;
    },
    get activeStreamCommitMode() {
      return activeStreamCommitMode;
    },
    get activeStreamBaseOid() {
      return activeStreamBaseOid;
    },
    get streamBuffer() {
      return streamBuffer;
    },
    get previewSubject() {
      return previewSubject;
    },
    get previewBody() {
      return previewBody;
    },
    get lastSeq() {
      return lastSeq;
    },
    get terminalSeen() {
      return terminalSeen;
    },
    get streamError() {
      return streamError;
    },
    get streamProgressMessage() {
      return streamProgressMessage;
    },
    get preGenerationDraft() {
      return draftOverlay.preGenerationDraft;
    },
    get manuallyEditedFields() {
      return draftOverlay.manuallyEditedFields;
    },
    get discardPreview() {
      return discardPreview;
    },
    get activeDispatchState() {
      return activeDispatchState;
    },
    get confirmedAiConfigBinding(): Readonly<AiConfirmedConfigBinding> | null {
      return confirmedAiConfigBinding === null ? null : { ...confirmedAiConfigBinding };
    },
    get cancelledByManualEdit() {
      return cancelledByManualEdit;
    },
    get previewInvalidated() {
      return previewInvalidated;
    },
    get previewInvalidReason() {
      return previewInvalidReason;
    },
    get streamSessionGeneration() {
      return streamSessionGeneration;
    },
    get canAdoptPreview() {
      return canAdoptPreview;
    },
    getTransportGuardState: () => ({
      activeStreamSessionGen,
      activeStream,
      activeStreamWindowId,
      streamPhase,
      terminalSeen,
      activeTransport,
      activeTransportRequestId,
      activeTransportInFlight,
      activeStreamHasHeadOid,
      activeStreamHeadOid,
      activeStreamHasBaseOid,
      activeStreamBaseOid,
      activeStreamAmend,
      activeStreamCommitMode,
      lastSeq,
    }),
    setConfirmedAiConfigBinding,
    resolvePersistedDraftText,
    terminateActiveStream,
    invalidateExistingPreview,
    clearPreviewState,
    openStreamState,
    advanceSeq,
    setProgressMessage,
    appendDeltaChunk,
    completeActiveStream: (identity: AiStreamIdentity) =>
      completeActiveAiStream(terminationPort, identity),
    finalizeActiveStreamAsBackendCancelled: (identity: AiStreamIdentity) =>
      finalizeActiveStreamAsBackendCancelled(terminationPort, identity),
    finalizeActiveStreamTerminalError: (
      identity: AiStreamIdentity,
      normalizedErr: AppError,
      treatCancelledCodeAsCancel: boolean,
    ) =>
      finalizeActiveStreamTerminalError(
        terminationPort,
        identity,
        normalizedErr,
        treatCancelledCodeAsCancel,
      ),
    markManualEditFields: draftOverlay.markManualEdit,
    clearPreGenerationBackup: draftOverlay.clearBackup,
    bindTransportSession,
    attachChannelToActiveSession,
    markSessionDispatchedInFlight,
    clearTransportRefIfMatch,
    isPreviewDiscarded,
    awaitInFlightBackendCancel,
    resetAll,
  };
}

export type AiStreamSession = ReturnType<typeof createAiStreamSession>;
