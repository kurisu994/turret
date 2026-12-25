// AI 流式生成、取消生命周期与快捷键传输契约类型

import type { FocusScope } from '$lib/actions';
import type {
  AiCommitMode,
  AiGenerateCommitRequest,
  IpcChannelBinding,
  IpcChannelLike,
  IpcStreamFrame,
} from '$lib/ipc';
import type { AppError, AiStreamApplyMode, AiStreamTerminalKind } from './types';

export interface DomFocusElementLike {
  tagName?: string;
  type?: string;
  readOnly?: boolean;
  disabled?: boolean;
  isContentEditable?: boolean;
  parentElement?: DomFocusElementLike | null;
  getAttribute?: (name: string) => string | null;
  closest?: (selector: string) => DomFocusElementLike | null;
}

/** 类 KeyboardEvent 接口（兼容真实浏览器事件与 Node 单测桩） */
export interface AiKeyboardEventLike {
  key: string;
  code?: string;
  metaKey?: boolean;
  ctrlKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  repeat?: boolean;
  defaultPrevented?: boolean;
  target?: EventTarget | DomFocusElementLike | null;
  preventDefault?: () => void;
  stopPropagation?: () => void;
}

/** 发起 AI 生成前捕获的用户原稿快照（供停止或失败时完整恢复） */
export interface AiDraftSnapshot {
  subject: string;
  body: string;
  draftRevision: number;
}

/** 按字段独立追踪的用户手改状态（用于 direct 模式下单字段手改不丢失另一字段原稿） */
export interface AiManuallyEditedFields {
  subject: boolean;
  body: boolean;
}

/** AI 配置就绪检查结果 */
export interface AiConfigurationReadiness {
  configured: boolean;
  reason: string | null;
}

/** 真实 DOM 焦点归属解析结果 */
export interface ResolvedDomFocusContext {
  focusScope: FocusScope;
  isTextInputFocused: boolean;
}

/** AI 流式生成中止或预览失效原因 */
export type AiStreamCancelReason =
  | 'manual_edit'
  | 'user_cancel'
  | 'repo_switch'
  | 'index_changed'
  | 'head_changed'
  | 'amend_toggled'
  | 'committed'
  | 'adopted'
  | 'dismissed'
  | 'superseded'
  | 'disposed'
  | 'reset';

/** 冻结单次 AI 流式请求的完整身份四元组（requestId / repoId / indexVersion / draftRevision）与关联元数据 */
export interface AiStreamIdentity {
  requestId: string;
  operationId: string;
  repoId: string;
  indexVersion: number;
  draftRevision: number;
  commitMode?: AiCommitMode;
  baseOid?: string | null;
  windowId?: string;
}

/** 当前活跃 AI 请求绑定的完整仓库与窗口元数据 */
export interface AiActiveStreamMetadata {
  requestId: string;
  operationId: string;
  repoId: string;
  windowId: string;
  indexVersion: number;
  draftRevision: number;
  commitMode: AiCommitMode;
  baseOid: string | null;
}

/** 单个 AI 流式请求的不可变唯一终态记录 */
export interface AiStreamTerminalRecord {
  requestId: string;
  operationId: string;
  repoId: string;
  windowId: string;
  indexVersion: number;
  draftRevision: number;
  commitMode: AiCommitMode;
  baseOid: string | null;
  terminal: AiStreamTerminalKind;
  reason: AiStreamCancelReason | null;
  error: AppError | null;
  lastSeq: number;
  terminalTransitionCount: number;
}

/** 底层取消命令调用状态 */
export type AiCancelAttemptStatus = 'in_flight' | 'succeeded' | 'failed';

/** 单个 AI 生成请求的底层传输派发阶段（10I P0-09：严格区分未发出 invoke、在途与终态） */
export type AiRequestDispatchState = 'uninvoked' | 'in_flight' | 'terminal';

/** 单个 AI 请求的底层取消确认生命周期状态（清晰分离本地废弃、取消请求中、底层确认已取消与取消失败，10E P0-06） */
export type AiCancelLifecyclePhase =
  | 'none'
  | 'local_discarded'
  | 'cancelling'
  | 'cancelled'
  | 'cancel_failed';

/** 绑定 (requestId, operationId) 的 AI 取消生命周期记录 */
export interface AiCancelLifecycleEvent {
  requestId: string;
  operationId: string | null;
  repoId: string | null;
  windowId: string;
  phase: AiCancelLifecyclePhase;
  reason: AiStreamCancelReason | null;
  localDiscarded: boolean;
  backendConfirmed: boolean;
  /** 是否在尚未发出底层 invoke（uninvoked）前即已本地收口取消（10I P0-09） */
  cancelledBeforeInvoke?: boolean;
  /** 记录该事件时刻请求的底层派发阶段（10I P0-09） */
  dispatchState?: AiRequestDispatchState;
  attempts: number;
  error: AppError | null;
}

/** 停止 AI 生成返回的结构化取消结果（10E P0-05 / P0-06 / 10I P0-09） */
export interface AiStopGenerationResult {
  ok: boolean;
  requestId: string | null;
  operationId: string | null;
  status: AiCancelAttemptStatus | 'idle' | 'not_found';
  attempts: number;
  error: AppError | null;
  phase: AiCancelLifecyclePhase;
  localDiscarded: boolean;
  backendConfirmed: boolean;
  cancelledBeforeInvoke?: boolean;
  dispatchState?: AiRequestDispatchState;
}

/** 单个 requestId 的取消状态追踪记录（可观测且支持失败后重试） */
export interface AiCancelStatusRecord {
  requestId: string;
  operationId: string | null;
  repoId: string | null;
  windowId: string;
  status: AiCancelAttemptStatus;
  attempts: number;
  error: AppError | null;
}

/** 重试取消操作返回结果 */
export interface AiCancelRetryResult {
  ok: boolean;
  requestId: string | null;
  operationId?: string | null;
  status: AiCancelAttemptStatus | 'not_found';
  attempts: number;
  error: AppError | null;
  phase?: AiCancelLifecyclePhase;
  backendConfirmed?: boolean;
  dispatchState?: AiRequestDispatchState;
}

/** 取消失败可观测回调上下文 */
export interface AiCancelErrorContext {
  requestId: string;
  operationId?: string | null;
  repoId?: string | null;
  windowId?: string;
}

/** 底层取消失败回调签名 */
export type AiCancelErrorCallback = (
  identity: AiCancelErrorContext,
  error: AppError,
) => void;

/** 喂入流式帧时可选传入的当前外部仓库/暂存/草稿/模式/HEAD/窗口/会话代际上下文 */
export interface AiStreamFrameContext {
  currentRepoId?: string | null;
  currentIndexVersion?: number;
  currentDraftRevision?: number;
  currentCommitMode?: AiCommitMode;
  currentBaseOid?: string | null;
  currentHeadOid?: string | null;
  currentWindowId?: string;
  sessionGeneration?: number;
}

/** 流式取消回调签名 */
export type AiStreamCancelCallback = (
  identity: AiStreamIdentity,
  reason: AiStreamCancelReason,
) => void | Promise<void>;

/** 可注入的 AI 流式生成传输层接口（默认直连冻结 IPC 命令与安全 Channel） */
export interface AiGenerationTransport {
  /** 创建绑定双 ID 的安全流式 Channel（缺省使用 ipc.ts 的 createIpcChannel） */
  createChannel?: (
    onMessage: (frame: IpcStreamFrame) => void,
    binding: IpcChannelBinding,
  ) => Promise<IpcChannelLike<IpcStreamFrame>> | IpcChannelLike<IpcStreamFrame>;
  /** 发起底层 AI 流式生成请求 */
  generateCommitMessage: (
    request: AiGenerateCommitRequest,
    channel: IpcChannelLike<IpcStreamFrame>,
  ) => Promise<void>;
  /** 取消底层进行中的 AI 生成请求（终止 Rust HTTP 连接） */
  cancelGeneration: (requestId: string) => Promise<void> | void;
}

/** 发起 AI 流式生成入参 */
export interface StartAiGenerationParams {
  repoId?: string;
  indexVersion: number;
  baseOid?: string | null;
  commitMode?: AiCommitMode;
  requestId?: string;
  operationId?: string;
  windowId?: string;
  applyMode?: AiStreamApplyMode;
  /** 可选绑定的后端已确认 AI 配置版本号（P0-07，缺省读取 store.confirmedAiConfigBinding） */
  configVersion?: number;
  /** 可选绑定的预期 AI 端点 Base URL（P0-07 / R2-NEW-P0-01，缺省读取 store.confirmedAiConfigBinding） */
  expectedBaseUrl?: string;
  /** 可选绑定的预期 AI 模型名称（P0-07，缺省读取 store.confirmedAiConfigBinding） */
  expectedModel?: string;
}

/** 发起 AI 生成调用的可选扩展项 */
export interface StartAiGenerationOptions {
  transport?: AiGenerationTransport;
  /** 若为 true，先取消进行中的旧请求再立即启动新请求（用于重新生成） */
  replaceActive?: boolean;
  /** 可选覆盖本次请求的终态 Channel 帧宽限等待时间（毫秒，R2-NEW-P1-02） */
  terminalFrameGraceMs?: number;
  onCancel?: AiStreamCancelCallback;
  onCancelError?: AiCancelErrorCallback;
}

/** 停止 AI 生成调用可选扩展项 */
export interface StopAiGenerationOptions {
  /** 若上次底层取消命令失败，传 true 时允许立即重新向后端发送取消命令 */
  retryFailed?: boolean;
}

/** 跳过发起 AI 生成的原因 */
export type AiGenerationSkipReason =
  | 'already_streaming'
  | 'invalid_params'
  | 'repo_mismatch'
  | 'window_mismatch'
  | 'duplicate_request_id'
  | 'stale_index_version'
  | 'stale_base_oid'
  | 'commit_mode_mismatch'
  | 'amend_baseline_not_ready'
  | 'disposed';

/** 单次 AI 流式生成会话终态结果 */
export interface AiGenerationOutcome {
  requestId: string | null;
  operationId: string | null;
  terminal: AiStreamTerminalKind | 'rejected';
  reason: AiStreamCancelReason | null;
  error: AppError | null;
  subject: string;
  body: string;
}

/** 发起 AI 生成返回的会话句柄 */
export interface AiGenerationHandle {
  started: boolean;
  skipReason?: AiGenerationSkipReason;
  request: AiGenerateCommitRequest | null;
  identity: AiStreamIdentity | null;
  done: Promise<AiGenerationOutcome>;
}
