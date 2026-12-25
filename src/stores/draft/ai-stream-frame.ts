// AI 流式帧上下文校验、启动参数与配置绑定校验及回放 JSON 解析（纯函数）

import type { AiCommitMode, IpcStreamFrame } from '$lib/ipc';
import type {
  AiGenerationSkipReason,
  AiStreamFrameContext,
  AiStreamIdentity,
  StartAiGenerationParams,
} from './ai-types';
import { isIpcStreamFrame } from './ipc-adapter';
import { isFiniteNumber, normalizeOid } from './primitives';
import type {
  AiConfirmedConfigBinding,
  AiStreamPhase,
  AppError,
} from './types';

/** 校验活跃流式会话接收单帧所需的只读状态视图 */
export interface ActiveStreamFrameCheckState {
  activeStream: AiStreamIdentity | null;
  streamPhase: AiStreamPhase;
  terminalSeen: boolean;
  activeStreamSessionGen: number;
  hasTerminalForActive: boolean;
  repoId: string | null;
  windowId: string;
  activeStreamWindowId: string;
  knownIndexVersion: number | null;
  activeStreamHasHeadOid: boolean;
  activeStreamHeadOid: string | null;
  hasKnownHeadOid: boolean;
  knownHeadOid: string | null;
  activeStreamHasBaseOid: boolean;
  activeStreamBaseOid: string | null;
  baseOidMatchesCurrentContext: boolean;
  draftRevision: number;
  activeStreamAmend: boolean;
  amend: boolean;
  activeStreamCommitMode: AiCommitMode;
  lastSeq: number;
}

/** 校验 `startAiGeneration` 启动入参所需的只读状态快照 */
export interface StartAiGenerationValidationContext {
  disposed: boolean;
  currentRepoId: string | null;
  currentWindowId: string;
  knownIndexVersion: number | null;
  amend: boolean;
  amendAiAllowed: boolean;
  isBaseOidMatching: (normalizedBaseOid: string | null) => boolean;
  confirmedBinding: Readonly<AiConfirmedConfigBinding> | null;
}

/** `startAiGeneration` 启动入参校验通过后的归一化结果 */
export interface ValidatedStartAiGenerationInput {
  targetRepoId: string;
  targetWindowId: string;
  expectedMode: AiCommitMode;
  configVersion?: number;
  expectedBaseUrl?: string;
  expectedModel?: string;
}

/**
 * 校验单帧 `IpcStreamFrame` 是否精确匹配当前活跃流式会话：
 * 逐项拦截迟到帧、代际过期帧、错 requestId/operationId、跨仓/跨窗/旧 Index/旧 HEAD/旧草稿/模式漂移及非单调 seq 帧。
 */
export function validateActiveStreamFrame(
  frame: IpcStreamFrame,
  state: ActiveStreamFrameCheckState,
  context?: AiStreamFrameContext,
): boolean {
  if (
    state.activeStream === null ||
    state.streamPhase !== 'streaming' ||
    state.terminalSeen ||
    state.activeStreamSessionGen <= 0 ||
    state.hasTerminalForActive
  ) {
    return false;
  }

  if (
    context?.sessionGeneration !== undefined &&
    context.sessionGeneration !== state.activeStreamSessionGen
  ) {
    return false;
  }

  if (!isIpcStreamFrame(frame)) {
    return false;
  }

  const frameRequestId =
    frame.kind === 'progress' ? (frame.requestId ?? null) : frame.requestId;
  if (
    frameRequestId !== state.activeStream.requestId ||
    frame.operationId !== state.activeStream.operationId
  ) {
    return false;
  }

  if (state.repoId !== null && state.activeStream.repoId !== state.repoId) {
    return false;
  }
  if (state.activeStreamWindowId !== state.windowId) {
    return false;
  }
  if (
    context?.currentRepoId !== undefined &&
    context.currentRepoId !== state.activeStream.repoId
  ) {
    return false;
  }
  if (
    context?.currentWindowId !== undefined &&
    context.currentWindowId.trim() !== state.activeStreamWindowId
  ) {
    return false;
  }
  if (
    state.knownIndexVersion !== null &&
    state.activeStream.indexVersion !== state.knownIndexVersion
  ) {
    return false;
  }
  if (
    context?.currentIndexVersion !== undefined &&
    context.currentIndexVersion !== state.activeStream.indexVersion
  ) {
    return false;
  }
  if (
    state.activeStreamHasHeadOid &&
    state.hasKnownHeadOid &&
    state.activeStreamHeadOid !== state.knownHeadOid
  ) {
    return false;
  }
  if (state.activeStreamHasBaseOid && !state.baseOidMatchesCurrentContext) {
    return false;
  }
  if (context?.currentHeadOid !== undefined && state.activeStreamHasHeadOid) {
    if (normalizeOid(context.currentHeadOid) !== state.activeStreamHeadOid) {
      return false;
    }
  }
  if (context?.currentBaseOid !== undefined && state.activeStreamHasBaseOid) {
    if (normalizeOid(context.currentBaseOid) !== state.activeStreamBaseOid) {
      return false;
    }
  }
  if (state.activeStream.draftRevision !== state.draftRevision) {
    return false;
  }
  if (
    context?.currentDraftRevision !== undefined &&
    context.currentDraftRevision !== state.activeStream.draftRevision
  ) {
    return false;
  }
  if (state.activeStreamAmend !== state.amend) {
    return false;
  }
  if (
    context?.currentCommitMode !== undefined &&
    context.currentCommitMode !== state.activeStreamCommitMode
  ) {
    return false;
  }

  if (frame.seq <= state.lastSeq) {
    return false;
  }

  return true;
}

/** 校验 `startAiGeneration` 参数、仓库/窗口/Index/BaseOid/Amend 归属及已确认 AI 配置绑定（P0-07） */
export function validateStartAiGenerationInput(
  params: StartAiGenerationParams,
  ctx: StartAiGenerationValidationContext,
):
  | { ok: true; value: ValidatedStartAiGenerationInput }
  | { ok: false; skipReason: AiGenerationSkipReason } {
  if (ctx.disposed) {
    return { ok: false, skipReason: 'disposed' };
  }

  const targetRepoId = params.repoId ?? ctx.currentRepoId;
  if (
    targetRepoId === null ||
    targetRepoId.trim().length === 0 ||
    !isFiniteNumber(params.indexVersion)
  ) {
    return { ok: false, skipReason: 'invalid_params' };
  }

  if (ctx.currentRepoId !== null && ctx.currentRepoId !== targetRepoId) {
    return { ok: false, skipReason: 'repo_mismatch' };
  }

  const targetWindowId =
    params.windowId && params.windowId.trim().length > 0
      ? params.windowId.trim()
      : ctx.currentWindowId;
  if (targetWindowId !== ctx.currentWindowId) {
    return { ok: false, skipReason: 'window_mismatch' };
  }

  if (ctx.knownIndexVersion !== null && params.indexVersion < ctx.knownIndexVersion) {
    return { ok: false, skipReason: 'stale_index_version' };
  }
  if (
    params.baseOid !== undefined &&
    !ctx.isBaseOidMatching(normalizeOid(params.baseOid))
  ) {
    return { ok: false, skipReason: 'stale_base_oid' };
  }

  const expectedMode: AiCommitMode = ctx.amend ? 'amend' : 'normal';
  if (params.commitMode !== undefined && params.commitMode !== expectedMode) {
    return { ok: false, skipReason: 'commit_mode_mismatch' };
  }
  if (ctx.amend && !ctx.amendAiAllowed) {
    return { ok: false, skipReason: 'amend_baseline_not_ready' };
  }

  const resolvedConfigVersion =
    params.configVersion !== undefined
      ? params.configVersion
      : ctx.confirmedBinding?.configVersion;
  const resolvedExpectedBaseUrl =
    params.expectedBaseUrl !== undefined
      ? params.expectedBaseUrl.trim()
      : ctx.confirmedBinding?.expectedBaseUrl;
  const resolvedExpectedModel =
    params.expectedModel !== undefined
      ? params.expectedModel.trim()
      : ctx.confirmedBinding?.expectedModel;

  if (
    resolvedConfigVersion !== undefined &&
    (typeof resolvedConfigVersion !== 'number' ||
      !Number.isSafeInteger(resolvedConfigVersion) ||
      resolvedConfigVersion < 1)
  ) {
    return { ok: false, skipReason: 'invalid_params' };
  }
  if (
    resolvedExpectedBaseUrl !== undefined &&
    resolvedExpectedBaseUrl.length === 0
  ) {
    return { ok: false, skipReason: 'invalid_params' };
  }
  if (resolvedExpectedModel !== undefined && resolvedExpectedModel.length === 0) {
    return { ok: false, skipReason: 'invalid_params' };
  }

  return {
    ok: true,
    value: {
      targetRepoId,
      targetWindowId,
      expectedMode,
      ...(resolvedConfigVersion !== undefined
        ? { configVersion: resolvedConfigVersion }
        : {}),
      ...(resolvedExpectedBaseUrl !== undefined
        ? { expectedBaseUrl: resolvedExpectedBaseUrl }
        : {}),
      ...(resolvedExpectedModel !== undefined
        ? { expectedModel: resolvedExpectedModel }
        : {}),
    },
  };
}

/** 解析后端 Rust 序列化出的 `IpcStreamFrame[]` JSON 文本，非法 JSON 或非数组时抛出标准 SerializationError */
export function parseReplayStreamFramesJson(jsonText: string): unknown[] {
  let parsed: unknown;
  try {
    parsed = JSON.parse(jsonText);
  } catch (err) {
    const serializationErr: AppError = {
      code: 'SerializationError',
      message: `Invalid stream frames JSON: ${err instanceof Error ? err.message : String(err)}`,
      retryable: false,
      details: null,
    };
    throw serializationErr;
  }

  if (!Array.isArray(parsed)) {
    const serializationErr: AppError = {
      code: 'SerializationError',
      message: 'Expected a JSON array of IpcStreamFrame objects.',
      retryable: false,
      details: null,
    };
    throw serializationErr;
  }

  return parsed;
}
