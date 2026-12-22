// 基于 Svelte 5 Runes 的提交编辑器状态库：按仓库隔离草稿与提交选项、严格分离用户草稿与 AI 流式预览、支持 50/72 软提示、Hook 实时输出与防串仓/乱序保护

import {
  IPC_COMMANDS,
  aiGenerateCommitMessage,
  buildAiConfigClearActionId,
  classifyAiEndpointBindingError,
  createIpcChannel,
  getIpcTransportAdapter,
  invokeCommand,
  isCommandError,
  isTauriRuntime,
  listenIpcEvent,
  normalizeCommandError,
  parseAiConfigMutationResponse,
  type AiCommitMode,
  type AiConfigAuthorityState,
  type AiGenerateCommitRequest,
  type CommandError,
  type CommitRequest,
  type HeadKind,
  type IpcChannelBinding,
  type IpcChannelLike,
  type IpcStreamFrame,
  type RepoOperationKind,
  type RepoSnapshot,
  type UnlistenFn,
} from '$lib/ipc';
import {
  repoGetAmendBaseline,
  type AmendBaselineRequest,
  type AmendBaselineResponse,
  type RefTreeSnapshot,
} from '$lib/ipc_m11';
import {
  getActionById,
  normalizeShortcut,
  type ActionRuntimeContext,
  type FocusScope,
} from '$lib/actions';
import {
  actionsStore,
  shouldInterceptShortcut,
  type ActionsStore,
} from '$stores/actions.svelte';
import {
  redactSecretFromMessage,
  validateBaseUrl,
  validateModel,
  type AiSettingsState,
} from '$stores/settings.svelte';

/** 与后端 AppError 等价的前端结构化错误别名 */
export type AppError = CommandError;

/** 提交标题建议字符上限（仅软提示，绝不截断） */
export const SUBJECT_SOFT_LIMIT = 50;

/** 提交正文单行建议字符上限（仅软提示，绝不截断） */
export const BODY_LINE_SOFT_LIMIT = 72;

/** `--no-verify` 跳过范围的如实说明文案 */
export const NO_VERIFY_SCOPE_NOTE =
  '仅跳过 pre-commit、commit-msg 等客户端可跳过钩子；不会跳过 prepare-commit-msg、提交签名、作者身份校验、仓库锁检查或远端服务端钩子。';

/** 后端 `repo_commit` 实时转发脱敏 Hook 输出的 Tauri 事件名（与 Rust `REPO_COMMIT_HOOK_OUTPUT_EVENT` 一致） */
export const REPO_COMMIT_HOOK_OUTPUT_EVENT = 'turret:repo-commit-hook-output';

/** 后端 `repo_commit` 推送的单条脱敏 Hook 输出事件载荷 */
export interface CommitHookOutputEvent {
  repoId: string;
  operationId: string;
  seq: number;
  line: string;
  stream?: 'stdout' | 'stderr';
}

/** AI 终态历史与取消状态缓存的最大有界保留条数（FIFO 淘汰，防止长期运行内存累积） */
export const MAX_AI_REQUEST_TERMINALS = 256;

/** 已见 requestId 防重集合的最大有界保留条数（FIFO 淘汰，绝不淘汰当前活跃请求） */
export const MAX_SEEN_REQUEST_IDS = 1024;

/** 生成 invoke 先于终态 Channel 帧到达时的默认宽限等待窗口（毫秒，R2-NEW-P1-02） */
export const DEFAULT_TERMINAL_FRAME_GRACE_MS = 1_000;

/** 与后端当前已确认 AI 运行时配置严格绑定的生成预期身份（P0-07 / R2-NEW-P0-01） */
export interface AiConfirmedConfigBinding {
  configVersion: number;
  expectedBaseUrl: string;
  expectedModel: string;
}

/** 默认窗口归属标识 */
export const DEFAULT_DRAFT_WINDOW_ID = 'window-main';

/** 冻结的 AI 提交信息生成动作 ID（与 src/lib/actions.ts 中 ACTION_CATALOG 一致） */
export const AI_GENERATE_ACTION_ID = 'composer.ai_generate';

/** AI 流式预览生命周期状态 */
export type AiStreamPhase = 'idle' | 'streaming' | 'completed' | 'failed' | 'cancelled';

/** 单个 AI 流式请求的唯一终态分类 */
export type AiStreamTerminalKind = 'completed' | 'cancelled' | 'failed';

/** AI 流式输出写入模式：默认隔离预览（10D.2 契约），可选直接流式填充草稿并在失败/停止时回滚原稿 */
export type AiStreamApplyMode = 'preview' | 'direct';

/** AiControls 面板按钮与反馈状态机枚举 */
export type AiControlsUiState = 'idle' | 'generating' | 'completed' | 'cancelled' | 'error';

/** AI 快捷键展示与裁决平台标识 */
export type AiShortcutPlatform = 'macos' | 'windows';

/** 真实 DOM 焦点解析兼容的最小元素节点结构（同时兼容真实 Element 与无头测试桩） */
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

/** 批量更新草稿字段入参 */
export interface DraftUpdatePatch {
  subject?: string;
  body?: string;
}

/** 触发提交所需的仓库版本上下文参数 */
export interface DraftCommitParams {
  repoId: string;
  stateVersion: number;
  indexVersion: number;
  operationId?: string;
  /** 可选提交前复核的当前仓库 HEAD OID（Amend 模式下与已确认基准双保险校验） */
  expectedHeadOid?: string | null;
}

/** 仓库状态落后或 Hook 修改后待确认的最新版本信息 */
export interface PendingLatestVersions {
  stateVersion: number | null;
  indexVersion: number | null;
}

/** 可注入的提交命令执行器（默认直连后端 `repo_commit`） */
export type CommitExecutor = (request: CommitRequest) => Promise<RepoSnapshot>;

/** 可注入的最新仓库快照拉取器（默认直连后端 `repo_get_snapshot`） */
export type SnapshotRefresher = (repoId: string) => Promise<RepoSnapshot>;

/** 接收刷新后最新快照的上层应用回调 */
export type SnapshotApplier = (snapshot: RepoSnapshot) => void | boolean;

/** 提交启动时通知上层（如 Activity 关联真实 operationId 与取消令牌） */
export interface DraftCommitStartContext {
  repoId: string;
  operationId: string;
  request: CommitRequest;
}

/** 提交落定（成功、失败、取消或 stale）时通知上层 */
export interface DraftCommitSettledContext {
  repoId: string;
  operationId: string;
  result: DraftCommitResult;
}

/** 可注入的提交操作取消器（默认走后端 action_dispatch `operation.cancel:<operationId>`） */
export type CommitOperationCanceller = (
  operationId: string,
  repoId: string,
) => Promise<void> | void;

/** 提交调用可选扩展项 */
export interface DraftCommitOptions {
  refreshSnapshot?: SnapshotRefresher;
  onSnapshotRefreshed?: SnapshotApplier;
  onCommitStart?: (context: DraftCommitStartContext) => void;
  onCommitSettled?: (context: DraftCommitSettledContext) => void;
}

/** 提交操作结构化结果 */
export interface DraftCommitResult {
  ok: boolean;
  /** 若提交在途期间发生切仓、重置或代际变更，则明确标记为 true 且绝不携带旧仓成功快照 */
  stale: boolean;
  snapshot: RepoSnapshot | null;
  error: AppError | null;
  request: CommitRequest | null;
  /** Hook 拒绝或 StaleState 触发刷新后取得的最新仓库快照（如有） */
  refreshedSnapshot?: RepoSnapshot | null;
}

/** 解析后的单行 Markdown 围栏信息 */
export interface ParsedFenceLine {
  char: '`' | '~';
  length: number;
  info: string;
}

/** 解析后的提交信息预览 */
export interface ParsedCommitPreview {
  subject: string;
  body: string;
}

/** 可注入的 Amend 基准信息加载器（默认直连后端 `repo_get_amend_baseline`） */
export type AmendBaselineLoader = (
  request: AmendBaselineRequest,
) => Promise<AmendBaselineResponse>;

/** 勾选 Amend 前保存的普通模式原稿备份（用于取消勾选 Amend 时无损恢复） */
export interface PreAmendDraftBackup {
  subject: string;
  body: string;
}

/** 规范化后的 Amend 基准状态视图（严格基于冻结 AmendBaselineResponse 派生，供 DraftStore 与 Composer 消费） */
export interface AmendBaselineState {
  repoId: string;
  stateVersion: number;
  indexVersion: number;
  headOid: string;
  parentOids: readonly string[];
  parentCount: number;
  subject: string;
  body: string;
  /** 与冻结字段 subject 一致的便捷别名 */
  headSubject: string;
  /** 与冻结字段 body 一致的便捷别名 */
  headBody: string;
  /** 当前仓库是否存在有效 HEAD 提交 */
  hasHead: boolean;
  /** 当前仓库状态是否允许执行 Amend（与后端 canAmendMessageOnly / check_amend_allowed 对齐） */
  canAmend: boolean;
  /** 是否允许无新增暂存变更的仅改说明 Amend 提交 */
  canAmendMessageOnly: boolean;
  /** 与 canAmendMessageOnly 一致的便捷别名 */
  allowMessageOnlyAmend: boolean;
  isRootCommit: boolean;
  isMergeCommit: boolean;
  isPushedToUpstream: boolean;
  upstreamRef: string | null;
  /** 已推送至上游分支时的客观风险提示文案（仅提示不阻断；未推送时为 null） */
  warningMessage: string | null;
  /** Amend 模式下 AI 生成 commit message 的 Diff 对比首父 OID（根提交为 null，表示相对空树） */
  aiDiffParentOid: string | null;
  /** 根提交或多父合并提交的 Amend 基准说明（普通单父提交时为 null） */
  commitStructureNote: string | null;
}

/** 切换 Amend 模式时的可选配置项 */
export interface SetAmendOptions {
  /** 可选注入自定义 Amend 基准加载器（单测或自定义链路） */
  baselineLoader?: AmendBaselineLoader;
  /** 已处于 Amend 模式时是否强制重新拉取基准（默认 false） */
  forceReload?: boolean;
}

/** 切换或加载 Amend 基准返回的结构化结果（永不 reject） */
export interface AmendToggleResult {
  ok: boolean;
  amend: boolean;
  /** 若异步加载期间发生取消 Amend、切仓、HEAD 漂移或被更新请求取代，则标记为 true */
  stale: boolean;
  baseline: AmendBaselineState | null;
  error: AppError | null;
}

/** createDraftStore 初始化选项 */
export interface CreateDraftStoreOptions {
  repoId?: string | null;
  indexVersion?: number | null;
  headOid?: string | null;
  headKind?: HeadKind | null;
  windowId?: string;
  initialSubject?: string;
  initialBody?: string;
  initialDraftRevision?: number;
  refreshSnapshot?: SnapshotRefresher;
  onSnapshotRefreshed?: SnapshotApplier;
  /** 可选注入默认 Amend 基准加载器（缺省在 Tauri 或 IPC 适配器环境下直连 repoGetAmendBaseline） */
  amendBaselineLoader?: AmendBaselineLoader;
  aiTransport?: AiGenerationTransport;
  onCancelError?: AiCancelErrorCallback;
  maxRequestHistory?: number;
  /** 可选自定义生成 invoke resolve 后等待终态 Channel 帧的宽限时长（毫秒，默认 1000ms，R2-NEW-P1-02） */
  terminalFrameGraceMs?: number;
  /** 可选初始已确认 AI 配置绑定（P0-07） */
  confirmedAiConfigBinding?: AiConfirmedConfigBinding | null;
}

/** 按字段独立追踪 Amend 基准加载期间的用户修改标记（避免单字段编辑造成混稿或失败丢稿，R1-P1-02） */
export interface AmendDraftModifiedFields {
  subject: boolean;
  body: boolean;
}

/** Amend 基准就绪校验所需的最小仓库快照字段集合 */
export type AmendSnapshotCheckTarget = Pick<
  RepoSnapshot,
  'repoId' | 'headOid' | 'headKind' | 'operationKind' | 'conflictCount'
>;

/** 确认 HEAD 漂移后的新 Amend 目标时的可选参数 */
export interface ConfirmAmendTargetOptions {
  /** 是否用新 HEAD 基准的原提交说明覆盖当前草稿（默认 false，保留用户已编辑内容） */
  applyBaselineMessage?: boolean;
}

/** 同步仓库引用树或重验 Amend 已推送风险时的可选参数（R1-P2-05） */
export interface SyncRepoRefsOptions {
  /** 可选注入自定义 Amend 基准加载器 */
  baselineLoader?: AmendBaselineLoader;
  /** 当 refs 指纹未变化时是否仍强制触发重验（默认 false） */
  forceReverify?: boolean;
}

/** 基于 RefTreeSnapshot 评估当前 HEAD 提交已推送上游风险的确定性结果（R1-P2-05） */
export interface AmendPushedRiskEvaluation {
  determined: boolean;
  isPushedToUpstream: boolean;
  upstreamRef: string | null;
  /** 是否通过非标准 refs/remotes/ 前缀的自定义跟踪引用映射完成判定 */
  usedCustomTrackingRef: boolean;
}

/** 单个仓库的隔离草稿与提交状态槽 */
interface RepoDraftSlot {
  subject: string;
  body: string;
  draftRevision: number;
  noVerify: boolean;
  amend: boolean;
  preAmendDraft: PreAmendDraftBackup | null;
  amendBaseline: AmendBaselineState | null;
  amendBaselineError: AppError | null;
  amendBaselineApplied: boolean;
  amendDraftModifiedFields: AmendDraftModifiedFields;
  amendTargetConfirmationRequired: boolean;
  amendDriftedFromHeadOid: string | null;
  amendBaselineAttempted: boolean;
  latestRepoRefs: RefTreeSnapshot | null;
  lastSyncedRefsFingerprint: string | null;
  hookLogs: string[];
  lastError: AppError | null;
  lastErrorStderr: string | null;
  knownIndexVersion: number | null;
  knownHeadOid: string | null;
  hasKnownHeadOid: boolean;
  knownHeadKind: HeadKind | null;
  knownOperationKind: RepoOperationKind;
  knownConflictCount: number;
  requiresRefreshReview: boolean;
  pendingLatestVersions: PendingLatestVersions | null;
  refreshedSnapshot: RepoSnapshot | null;
  snapshotAppliedForReview: boolean;
  minRequiredStateVersion: number | null;
  minRequiredIndexVersion: number | null;
}

function createEmptyRepoSlot(overrides?: Partial<RepoDraftSlot>): RepoDraftSlot {
  return {
    subject: '',
    body: '',
    draftRevision: 1,
    noVerify: false,
    amend: false,
    preAmendDraft: null,
    amendBaseline: null,
    amendBaselineError: null,
    amendBaselineApplied: false,
    amendDraftModifiedFields: { subject: false, body: false },
    amendTargetConfirmationRequired: false,
    amendDriftedFromHeadOid: null,
    amendBaselineAttempted: false,
    latestRepoRefs: null,
    lastSyncedRefsFingerprint: null,
    hookLogs: [],
    lastError: null,
    lastErrorStderr: null,
    knownIndexVersion: null,
    knownHeadOid: null,
    hasKnownHeadOid: false,
    knownHeadKind: null,
    knownOperationKind: 'None',
    knownConflictCount: 0,
    requiresRefreshReview: false,
    pendingLatestVersions: null,
    refreshedSnapshot: null,
    snapshotAppliedForReview: false,
    minRequiredStateVersion: null,
    minRequiredIndexVersion: null,
    ...overrides,
  };
}

function isFiniteNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

/** 按 Unicode 码点统计文本字符数（与 Rust `chars().count()` 一致） */
export function countCodePoints(text: string): number {
  return [...text].length;
}

/** 计算正文各行中的最大字符数（空正文返回 0） */
export function computeBodyMaxLineLength(body: string): number {
  if (body.length === 0) {
    return 0;
  }
  const normalized = body.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  let maxLen = 0;
  for (const line of normalized.split('\n')) {
    const len = countCodePoints(line);
    if (len > maxLen) {
      maxLen = len;
    }
  }
  return maxLen;
}

/** 解析已 trim 的单行 Markdown 围栏头或尾（与 Rust `parse_fence_line` 逐字符一致） */
export function parseFenceLine(trimmed: string): ParsedFenceLine | null {
  if (trimmed.length < 3) {
    return null;
  }
  const first = trimmed[0];
  if (first !== '`' && first !== '~') {
    return null;
  }

  let len = 0;
  while (len < trimmed.length && trimmed[len] === first) {
    len += 1;
  }
  if (len < 3) {
    return null;
  }

  const info = trimmed.slice(len).trim();
  // CommonMark 规则：反引号围栏的 info string 中不得包含反引号，避免误伤行内代码
  if (first === '`' && info.includes('`')) {
    return null;
  }

  return { char: first, length: len, info };
}

/** 仅剥离成对包裹整段文本的最外层 Markdown 代码块围栏（与 Rust `strip_outer_commit_fence` 逐字符一致） */
export function stripOuterMarkdownFence(raw: string): string {
  const normalized = raw.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const lines = normalized.split('\n');

  let firstNonBlank = -1;
  for (let i = 0; i < lines.length; i += 1) {
    if (lines[i].trim().length > 0) {
      firstNonBlank = i;
      break;
    }
  }
  if (firstNonBlank === -1) {
    return raw;
  }

  let lastNonBlank = -1;
  for (let i = lines.length - 1; i >= firstNonBlank; i -= 1) {
    if (lines[i].trim().length > 0) {
      lastNonBlank = i;
      break;
    }
  }
  if (lastNonBlank <= firstNonBlank) {
    return raw;
  }

  const openFence = parseFenceLine(lines[firstNonBlank].trim());
  if (openFence === null) {
    return raw;
  }

  const closeFence = parseFenceLine(lines[lastNonBlank].trim());
  if (
    closeFence === null ||
    closeFence.char !== openFence.char ||
    closeFence.length < openFence.length ||
    closeFence.info !== ''
  ) {
    return raw;
  }

  // 按嵌套深度追踪同字符且宽度 >= 外层的围栏：支持同宽子代码块，同时拒绝独立双代码块误剥离
  let depth = 1;
  for (let i = firstNonBlank + 1; i < lastNonBlank; i += 1) {
    const fence = parseFenceLine(lines[i].trim());
    if (fence === null) {
      continue;
    }
    if (fence.char === openFence.char && fence.length >= openFence.length) {
      if (fence.info.length === 0) {
        depth -= 1;
        if (depth === 0) {
          return raw;
        }
      } else {
        depth += 1;
      }
    }
  }

  if (depth !== 1) {
    return raw;
  }

  return lines.slice(firstNonBlank + 1, lastNonBlank).join('\n');
}

/** 确定性解析流式文本：剥离最外层围栏后取首非空行为 Subject，仅消费标题后唯一约定空行分隔符并完整保留正文首尾空行与换行 */
export function parseCommitMessagePreview(raw: string): ParsedCommitPreview {
  const stripped = stripOuterMarkdownFence(raw);
  const normalized = stripped.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const lines = normalized.split('\n');

  let subjectIdx = -1;
  for (let i = 0; i < lines.length; i += 1) {
    if (lines[i].trim().length > 0) {
      subjectIdx = i;
      break;
    }
  }

  if (subjectIdx === -1) {
    return { subject: '', body: '' };
  }

  const subject = lines[subjectIdx].trim();
  const rest = lines.slice(subjectIdx + 1);
  const hasNonBlankBody = rest.some((line) => line.trim().length > 0);
  if (!hasNonBlankBody) {
    return { subject, body: '' };
  }

  // 仅当标题后第一行为空白行时消费这唯一 1 行作为约定分隔符，正文内部与首尾空行全部保留
  const bodyLines = rest[0].trim().length === 0 ? rest.slice(1) : rest;
  return { subject, body: bodyLines.join('\n') };
}

/** 与 Rust `parse_commit_message` 对齐的导出别名 */
export const parseCommitMessage = parseCommitMessagePreview;

/** 从结构化 AppError.details 中提取脱敏后的 stderr 与可选流截断说明 */
export function extractErrorStderr(error: AppError | null): string | null {
  if (error === null || error.details === null || typeof error.details !== 'object') {
    return null;
  }

  const record = error.details as Record<string, unknown>;
  const parts: string[] = [];

  if (typeof record.stderr === 'string' && record.stderr.trim().length > 0) {
    parts.push(record.stderr.replace(/\r\n/g, '\n').replace(/\r/g, '\n'));
  }

  if (
    typeof record.hookStreamNote === 'string' &&
    record.hookStreamNote.trim().length > 0
  ) {
    const note = record.hookStreamNote.trim();
    if (!parts.some((chunk) => chunk.includes(note))) {
      parts.push(note);
    }
  }

  return parts.length > 0 ? parts.join('\n') : null;
}

/** 将多行 stderr 拆分为用于 Hook 面板展示的日志行数组 */
export function extractHookLogLines(stderr: string | null): string[] {
  if (stderr === null || stderr.trim().length === 0) {
    return [];
  }
  const normalized = stderr.replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  const lines = normalized.split('\n');
  while (lines.length > 0 && lines[lines.length - 1].length === 0) {
    lines.pop();
  }
  return lines;
}

/** 为提交失败错误生成简洁客观的中文操作指引 */
export function getCommitErrorGuidance(error: AppError): string {
  switch (error.code) {
    case 'HookFailed':
      return '本地 Git Hook 拒绝了本次提交。已完整保留提交草稿，请查看下方 stderr 输出并确认最新仓库快照后重试，或按需勾选 --no-verify 仅跳过可跳过客户端钩子。';
    case 'ExternalLock':
      return '检测到外部 Git 进程持有锁文件（如 index.lock），未自动删锁。已保留提交草稿，请等待外部操作完成后重试。';
    case 'StaleState':
      return '仓库 HEAD 或暂存区已在外部发生变化。已保留提交草稿，请刷新并确认最新暂存内容后重试提交。';
    case 'RepoConflict':
      return '当前工作区存在未解决的合并冲突，无法直接提交。已保留提交草稿，请先解决冲突并暂存。';
    case 'InvalidInput':
      return '提交参数或当前暂存状态不满足要求，已保留草稿，请检查后重试。';
    case 'Cancelled':
      return '提交操作已取消，当前草稿内容已完整保留。';
    case 'GitCliFailed':
      return 'Git 提交命令返回非零退出码，已保留草稿，请展开下方详细输出排查原因。';
    case 'AuthFailed':
      return '身份或签名校验失败，已保留草稿，请检查本机签名密钥与认证配置。';
    case 'IoError':
      return '本地文件读写失败，已保留草稿，请检查磁盘与目录权限。';
    case 'NotImplemented':
      return '当前功能尚未接入。';
    case 'SerializationError':
      return '前后端数据序列化异常，请检查请求参数。';
    case 'Internal':
      return '提交执行期间发生内部错误，草稿内容已完整保留。';
  }
}

/** 严格校验未知 JSON 对象是否符合 Rust/TS 冻结的 `IpcStreamFrame` 协议 */
export function isIpcStreamFrame(value: unknown): value is IpcStreamFrame {
  if (value === null || typeof value !== 'object') {
    return false;
  }

  const candidate = value as Record<string, unknown>;
  if (typeof candidate.kind !== 'string' || !isFiniteNumber(candidate.seq)) {
    return false;
  }

  switch (candidate.kind) {
    case 'progress':
      return (
        typeof candidate.operationId === 'string' &&
        (candidate.requestId === undefined ||
          candidate.requestId === null ||
          typeof candidate.requestId === 'string') &&
        typeof candidate.phase === 'string' &&
        (candidate.percent === null || isFiniteNumber(candidate.percent)) &&
        (candidate.message === null || typeof candidate.message === 'string')
      );
    case 'delta':
      return (
        typeof candidate.requestId === 'string' &&
        typeof candidate.operationId === 'string' &&
        typeof candidate.chunk === 'string'
      );
    case 'completed':
      return (
        typeof candidate.requestId === 'string' &&
        typeof candidate.operationId === 'string' &&
        isFiniteNumber(candidate.stateVersion)
      );
    case 'failed':
      return (
        typeof candidate.requestId === 'string' &&
        typeof candidate.operationId === 'string' &&
        isCommandError(candidate.error)
      );
    case 'cancelled':
      return (
        typeof candidate.requestId === 'string' &&
        typeof candidate.operationId === 'string'
      );
    default:
      return false;
  }
}

/** 判断未知载荷是否为合法的提交 Hook 实时输出事件 */
function isCommitHookOutputEvent(value: unknown): value is CommitHookOutputEvent {
  if (value === null || typeof value !== 'object') {
    return false;
  }
  const candidate = value as Record<string, unknown>;
  return (
    typeof candidate.repoId === 'string' &&
    typeof candidate.operationId === 'string' &&
    isFiniteNumber(candidate.seq) &&
    typeof candidate.line === 'string'
  );
}

/** 通过冻结 IPC 命令通道调用后端 `repo_commit` */
export function invokeRepoCommit(request: CommitRequest): Promise<RepoSnapshot> {
  return invokeCommand(IPC_COMMANDS.REPO_COMMIT, { request });
}

/** 通过冻结 IPC 命令通道调用后端 `repo_get_snapshot` */
export function invokeRepoGetSnapshot(repoId: string): Promise<RepoSnapshot> {
  return invokeCommand(IPC_COMMANDS.REPO_GET_SNAPSHOT, { repoId });
}

/** 通过冻结 M1.1 IPC 命令通道调用后端 `repo_get_amend_baseline` */
export function invokeRepoGetAmendBaseline(
  request: AmendBaselineRequest,
): Promise<AmendBaselineResponse> {
  return repoGetAmendBaseline(request);
}

/** 将远端上游全引用名（如 `refs/remotes/origin/main`）格式化为简洁可读名称 */
export function formatUpstreamRefLabel(upstreamRef: string | null): string | null {
  if (upstreamRef === null) {
    return null;
  }
  const trimmed = upstreamRef.trim();
  if (trimmed.length === 0) {
    return null;
  }
  if (trimmed.startsWith('refs/remotes/')) {
    return trimmed.slice('refs/remotes/'.length);
  }
  return trimmed;
}

/** 根据已推送标记与上游引用名生成统一的客观风险提示文案（仅提示不阻断） */
export function buildAmendPushedWarningMessage(
  isPushedToUpstream: boolean,
  upstreamRef: string | null,
): string | null {
  if (!isPushedToUpstream) {
    return null;
  }
  const upstreamLabel = formatUpstreamRefLabel(upstreamRef);
  return upstreamLabel !== null
    ? `当前 HEAD 提交已推送至上游分支（${upstreamLabel}）。Amend 将改写提交历史并生成新 SHA，后续推送可能需要安全强推（Force Push with Lease）；此提示不会阻断您继续 Amend。`
    : '当前 HEAD 提交已推送至上游远端分支。Amend 将改写提交历史并生成新 SHA，后续推送可能需要安全强推（Force Push with Lease）；此提示不会阻断您继续 Amend。';
}

/** 基于最新已推送状态与上游引用构造更新后的 AmendBaselineState 不可变副本 */
function applyPushedRiskToAmendBaseline(
  baseline: AmendBaselineState,
  isPushedToUpstream: boolean,
  upstreamRef: string | null,
): AmendBaselineState {
  const warningMessage = buildAmendPushedWarningMessage(
    isPushedToUpstream,
    upstreamRef,
  );
  if (
    baseline.isPushedToUpstream === isPushedToUpstream &&
    baseline.upstreamRef === upstreamRef &&
    baseline.warningMessage === warningMessage
  ) {
    return baseline;
  }
  return {
    ...baseline,
    isPushedToUpstream,
    upstreamRef,
    warningMessage,
  };
}

/** 计算 RefTreeSnapshot 的确定性指纹，用于检测 HEAD 不变时的远端/跟踪引用变动（R1-P2-05） */
function computeRepoRefsFingerprint(refs: RefTreeSnapshot): string {
  const localSig = refs.localBranches
    .map((branch) => ({
      fullName: branch.fullName,
      targetOid: normalizeOid(branch.targetOid) ?? '',
      isHead: branch.isHead,
      upstreamFullName: branch.upstreamFullName ?? null,
      ahead: branch.aheadBehind?.ahead ?? null,
      behind: branch.aheadBehind?.behind ?? null,
      diverged: branch.aheadBehind?.diverged ?? null,
    }))
    .sort((a, b) => a.fullName.localeCompare(b.fullName));
  const remoteSig = refs.remoteBranches
    .map((remote) => ({
      fullName: remote.fullName,
      targetOid: normalizeOid(remote.targetOid) ?? '',
      remoteName: remote.remoteName ?? null,
    }))
    .sort((a, b) => a.fullName.localeCompare(b.fullName));
  return JSON.stringify({
    repoId: refs.repoId,
    headRef: refs.headRef ?? null,
    headOid: normalizeOid(refs.headOid),
    localBranches: localSig,
    remoteBranches: remoteSig,
  });
}

/**
 * 基于前端已持有的 RefTreeSnapshot 重新核实指定 HEAD 提交的远端已推送风险（R1-P2-05）：
 * - 排除 `refs/heads/...` 本地跟踪分支（与后端 `remote=.` 边界保持一致）；
 * - 同时支持标准 `refs/remotes/...` 与自定义跟踪引用命名空间（如 `refs/tracked/...`、`refs/custom-remotes/...`）；
 * - 通过远端引用 OID 精确命中或 `aheadBehind.ahead === 0` 准确判断 HEAD 是否已被远端包含。
 */
export function evaluateAmendPushedRiskFromRefs(
  refs: RefTreeSnapshot,
  headOid: string,
): AmendPushedRiskEvaluation {
  const normalizedHeadOid = normalizeOid(headOid);
  if (normalizedHeadOid === null) {
    return {
      determined: false,
      isPushedToUpstream: false,
      upstreamRef: null,
      usedCustomTrackingRef: false,
    };
  }

  const refsHeadOid = normalizeOid(refs.headOid);
  if (refsHeadOid !== null && refsHeadOid !== normalizedHeadOid) {
    return {
      determined: false,
      isPushedToUpstream: false,
      upstreamRef: null,
      usedCustomTrackingRef: false,
    };
  }

  const headBranch =
    refs.localBranches.find((branch) => branch.isHead) ??
    (refs.headRef !== null
      ? refs.localBranches.find((branch) => branch.fullName === refs.headRef)
      : undefined);

  if (headBranch === undefined) {
    // 分离头指针（Detached HEAD）不绑定分支上游
    return {
      determined: true,
      isPushedToUpstream: false,
      upstreamRef: null,
      usedCustomTrackingRef: false,
    };
  }

  if (normalizeOid(headBranch.targetOid) !== normalizedHeadOid) {
    return {
      determined: false,
      isPushedToUpstream: false,
      upstreamRef: null,
      usedCustomTrackingRef: false,
    };
  }

  const rawUpstream = headBranch.upstreamFullName?.trim() ?? '';
  if (rawUpstream.length === 0 || rawUpstream.startsWith('refs/heads/')) {
    return {
      determined: true,
      isPushedToUpstream: false,
      upstreamRef: null,
      usedCustomTrackingRef: false,
    };
  }

  const usedCustomTrackingRef = !rawUpstream.startsWith('refs/remotes/');
  const matchedRemote = refs.remoteBranches.find(
    (remote) => remote.fullName.trim() === rawUpstream,
  );

  if (
    matchedRemote !== undefined &&
    normalizeOid(matchedRemote.targetOid) === normalizedHeadOid
  ) {
    return {
      determined: true,
      isPushedToUpstream: true,
      upstreamRef: rawUpstream,
      usedCustomTrackingRef,
    };
  }

  if (headBranch.aheadBehind !== null) {
    return {
      determined: true,
      isPushedToUpstream: headBranch.aheadBehind.ahead === 0,
      upstreamRef: rawUpstream,
      usedCustomTrackingRef,
    };
  }

  if (matchedRemote !== undefined) {
    // 远端跟踪引用存在但 OID 与 HEAD 不同且缺少 aheadBehind 时，需由后端祖先检查裁定
    return {
      determined: false,
      isPushedToUpstream: false,
      upstreamRef: rawUpstream,
      usedCustomTrackingRef,
    };
  }

  // 上游跟踪引用已失效（[gone]）且无 aheadBehind
  return {
    determined: true,
    isPushedToUpstream: false,
    upstreamRef: null,
    usedCustomTrackingRef,
  };
}

/**
 * 将后端冻结 DTO `AmendBaselineResponse` 确定性映射为前端消费的 `AmendBaselineState`：
 * - 保留全部原始冻结字段，并派生 `parentCount`、`aiDiffParentOid`（首父 HEAD^1 或根提交 null）、
 *   已推送上游风险提示 `warningMessage`（只提示不阻断）及根提交/多父合并提交说明 `commitStructureNote`。
 */
export function deriveAmendBaselineState(
  response: AmendBaselineResponse,
): AmendBaselineState {
  const normalizedHeadOid = normalizeOid(response.headOid) ?? response.headOid.trim();
  const normalizedParents = response.parentOids
    .map((oid) => normalizeOid(oid))
    .filter((oid): oid is string => oid !== null);
  const parentCount = normalizedParents.length;
  const isRootCommit = response.isRootCommit || parentCount === 0;
  const isMergeCommit = response.isMergeCommit || parentCount >= 2;
  const hasHead = normalizedHeadOid.length > 0;
  const canAmend = hasHead && response.canAmendMessageOnly;
  const aiDiffParentOid = isRootCommit ? null : (normalizedParents[0] ?? null);

  const warningMessage = buildAmendPushedWarningMessage(
    response.isPushedToUpstream,
    response.upstreamRef,
  );

  const commitStructureNote = isRootCommit
    ? '当前 HEAD 为根提交（0 个父提交）：Amend 后仍保持为无父根提交，AI 生成将相对空树（Empty Tree）计算变更范围。'
    : isMergeCommit
      ? `当前 HEAD 为多父合并提交（${parentCount} 个父提交）：Amend 将保留原有全部父提交关系，AI 生成将相对首父（HEAD^1）计算变更范围。`
      : null;

  return {
    repoId: response.repoId,
    stateVersion: response.stateVersion,
    indexVersion: response.indexVersion,
    headOid: normalizedHeadOid,
    parentOids: Object.freeze([...normalizedParents]),
    parentCount,
    subject: response.subject,
    body: response.body,
    headSubject: response.subject,
    headBody: response.body,
    hasHead,
    canAmend,
    canAmendMessageOnly: response.canAmendMessageOnly,
    allowMessageOnlyAmend: response.canAmendMessageOnly,
    isRootCommit,
    isMergeCommit,
    isPushedToUpstream: response.isPushedToUpstream,
    upstreamRef: response.upstreamRef,
    warningMessage,
    aiDiffParentOid,
    commitStructureNote,
  };
}

/** 统一评估当前仓库是否禁用 Amend 并给出清晰中文原因（允许 Amend 时返回 null） */
export function getAmendUnavailableReason(context: {
  hasRepo?: boolean;
  headKind?: HeadKind | null;
  operationKind?: RepoOperationKind | null;
  conflictCount?: number;
  baseline?: AmendBaselineState | null;
}): string | null {
  if (context.hasRepo === false) {
    return '请先打开本地仓库后再启用 Amend';
  }
  if (context.headKind === 'Unborn') {
    return '空仓库（Unborn HEAD）尚无历史提交，无法执行 Amend';
  }
  if ((context.conflictCount ?? 0) > 0) {
    return '工作区存在未解决冲突，请先解决冲突后再执行 Amend';
  }
  if (context.operationKind && context.operationKind !== 'None') {
    switch (context.operationKind) {
      case 'Merging':
        return '当前正在进行 Merge 操作，无法执行 Amend';
      case 'Rebasing':
        return '当前正在进行 Rebase 操作，无法执行 Amend';
      case 'CherryPicking':
        return '当前正在进行 Cherry-pick 操作，无法执行 Amend';
      case 'Reverting':
        return '当前正在进行 Revert 操作，无法执行 Amend';
    }
  }
  if (context.baseline !== undefined && context.baseline !== null) {
    if (!context.baseline.hasHead) {
      return '当前仓库尚无历史提交，无法执行 Amend';
    }
    if (!context.baseline.canAmend) {
      return '当前仓库状态不允许执行 Amend（存在进行中操作或未解决冲突）';
    }
  }
  return null;
}

function isPromiseLikeChannel(
  value: IpcChannelLike<IpcStreamFrame> | Promise<IpcChannelLike<IpcStreamFrame>>,
): value is Promise<IpcChannelLike<IpcStreamFrame>> {
  return (
    typeof value === 'object' &&
    value !== null &&
    typeof Reflect.get(value, 'then') === 'function'
  );
}

/** 通过冻结 IPC 命令通道调用后端 `ai_generate_commit_message` */
export function invokeAiGenerateCommitMessage(
  request: AiGenerateCommitRequest,
  channel: IpcChannelLike<IpcStreamFrame>,
): Promise<void> {
  return aiGenerateCommitMessage(request, channel);
}

/** 通过冻结 IPC 命令通道调用后端 `ai_cancel_generation` 终止底层 Rust HTTP 请求 */
export function invokeAiCancelGeneration(requestId: string): Promise<void> {
  return invokeCommand(IPC_COMMANDS.AI_CANCEL_GENERATION, { requestId });
}

/** 通过冻结 `action_dispatch` 取消后端进行中的真实 Git/Hook 操作（P0-06） */
export async function invokeCancelOperation(
  operationId: string,
  repoId: string | null = null,
): Promise<void> {
  const trimmed = operationId.trim();
  await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
    actionId: `operation.cancel:${trimmed}`,
    repoId,
  });
}

/** 同步前端有效 AI 运行时配置到后端 `action_dispatch`（10E P0-04 / P0-07：携带正整数单调 configVersion 与可选 CAS 基线 expectedBaseConfigVersion，严禁传伪造密钥/不安全标志） */
export interface AiRuntimeConfigSyncPayload {
  configVersion?: number;
  expectedBaseConfigVersion?: number | null;
  baseUrl: string;
  model: string;
  systemPrompt?: string;
  charBudget?: number;
  includeRecentTitles?: boolean;
  recentTitleLimit?: number;
}

let lastDispatchedAiConfigVersion = 0;

/** 按后端已确认水位抬高前端默认 AI 配置同步版本号下限，防止重载或多窗口从 0 撞墙（10I P0-07） */
export function syncDispatchedAiConfigVersionFloor(confirmedVersion: number): number {
  if (
    typeof confirmedVersion === 'number' &&
    Number.isSafeInteger(confirmedVersion) &&
    confirmedVersion > lastDispatchedAiConfigVersion
  ) {
    lastDispatchedAiConfigVersion = confirmedVersion;
  }
  return lastDispatchedAiConfigVersion;
}

/** 分配或推进单调递增的 AI 配置同步版本号（显式传入非正或非整数版本直接抛 InvalidInput） */
function resolveNextAiConfigVersion(requestedVersion?: number): number {
  if (requestedVersion !== undefined) {
    if (
      typeof requestedVersion !== 'number' ||
      !Number.isSafeInteger(requestedVersion) ||
      requestedVersion < 1
    ) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: 'ai.config.sync configVersion must be a positive safe integer (>= 1).',
        retryable: false,
        details: {
          reason: 'invalid_config_version',
          configVersion: requestedVersion,
        },
      };
      throw err;
    }
    lastDispatchedAiConfigVersion = Math.max(
      lastDispatchedAiConfigVersion,
      requestedVersion,
    );
    return requestedVersion;
  }
  lastDispatchedAiConfigVersion += 1;
  return lastDispatchedAiConfigVersion;
}

/** 通过冻结 `action_dispatch` 将已校验的 AI 非敏感配置按白名单与单调版本同步到后端运行时，并返回后端权威水位快照（10E P0-04 / P0-07） */
export async function invokeSyncAiRuntimeConfig(
  payload: AiRuntimeConfigSyncPayload,
): Promise<AiConfigAuthorityState> {
  const hasBase =
    payload.expectedBaseConfigVersion !== undefined &&
    payload.expectedBaseConfigVersion !== null;
  if (
    hasBase &&
    (typeof payload.expectedBaseConfigVersion !== 'number' ||
      !Number.isSafeInteger(payload.expectedBaseConfigVersion) ||
      payload.expectedBaseConfigVersion < 0)
  ) {
    const err: CommandError = {
      code: 'InvalidInput',
      message:
        'ai.config.sync expectedBaseConfigVersion must be a non-negative safe integer (>= 0).',
      retryable: false,
      details: {
        reason: 'invalid_expected_base_config_version',
        expectedBaseConfigVersion: payload.expectedBaseConfigVersion,
      },
    };
    throw err;
  }

  const configVersion = resolveNextAiConfigVersion(payload.configVersion);
  const sanitizedPayload: {
    configVersion: number;
    expectedBaseConfigVersion?: number;
    baseUrl: string;
    model: string;
    systemPrompt?: string;
    charBudget?: number;
    includeRecentTitles?: boolean;
    recentTitleLimit?: number;
  } = {
    configVersion,
    baseUrl: payload.baseUrl,
    model: payload.model,
  };
  if (hasBase && typeof payload.expectedBaseConfigVersion === 'number') {
    sanitizedPayload.expectedBaseConfigVersion = payload.expectedBaseConfigVersion;
  }
  if (payload.systemPrompt !== undefined) {
    sanitizedPayload.systemPrompt = payload.systemPrompt;
  }
  if (payload.charBudget !== undefined) {
    sanitizedPayload.charBudget = payload.charBudget;
  }
  if (payload.includeRecentTitles !== undefined) {
    sanitizedPayload.includeRecentTitles = payload.includeRecentTitles;
  }
  if (payload.recentTitleLimit !== undefined) {
    sanitizedPayload.recentTitleLimit = payload.recentTitleLimit;
  }

  const raw = await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
    actionId: `ai.config.sync:${JSON.stringify(sanitizedPayload)}`,
    repoId: null,
  });
  const authority = parseAiConfigMutationResponse(raw);
  if (authority.confirmedConfigVersion !== null) {
    syncDispatchedAiConfigVersionFloor(authority.confirmedConfigVersion);
  }
  return authority;
}

/** 通过冻结 `action_dispatch` 清除后端 AI 已配置状态（P0-04 / P0-07：支持携带正整数 configVersion 与可选 CAS 基线 expectedBaseConfigVersion，并返回后端权威水位快照） */
export async function invokeClearAiRuntimeConfig(
  configVersion?: number | null,
  expectedBaseConfigVersion?: number | null,
): Promise<AiConfigAuthorityState> {
  const actionId = buildAiConfigClearActionId(
    configVersion,
    expectedBaseConfigVersion,
  );
  if (
    typeof configVersion === 'number' &&
    Number.isSafeInteger(configVersion) &&
    configVersion >= 1
  ) {
    lastDispatchedAiConfigVersion = Math.max(
      lastDispatchedAiConfigVersion,
      configVersion,
    );
  }
  const raw = await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
    actionId,
    repoId: null,
  });
  const authority = parseAiConfigMutationResponse(raw);
  if (authority.confirmedConfigVersion !== null) {
    syncDispatchedAiConfigVersionFloor(authority.confirmedConfigVersion);
  }
  return authority;
}

/** 通过冻结 `action_dispatch` 取消并清理指定仓库的全部在途 AI 请求（P1-16） */
export async function invokeCancelRepoAiGenerations(repoId: string): Promise<void> {
  await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
    actionId: 'ai.cancel_repo',
    repoId,
  });
}

/** 默认生产 AI 生成传输层（直连冻结 IPC 命令与安全 Channel） */
const defaultAiGenerationTransportImpl: AiGenerationTransport = {
  createChannel: (onMessage, binding) =>
    createIpcChannel<IpcStreamFrame>(onMessage, binding),
  generateCommitMessage: invokeAiGenerateCommitMessage,
  cancelGeneration: invokeAiCancelGeneration,
};
export const defaultAiGenerationTransport: Readonly<AiGenerationTransport> = Object.freeze(
  defaultAiGenerationTransportImpl,
);

const URL_USERINFO_TERMINATORS: ReadonlySet<string> = new Set([
  '/',
  '?',
  '#',
  '"',
  "'",
  '<',
  '>',
  ' ',
  '\t',
  '\r',
  '\n',
]);

const EXACT_SENSITIVE_KEY_NAMES: ReadonlySet<string> = new Set([
  'authorization',
  'proxy_authorization',
  'api_key',
  'apikey',
  'x_api_key',
  'x_auth_token',
  'x_access_token',
  'x_secret_key',
  'x_token',
  'x_key',
  'auth_token',
  'access_token',
  'accesstoken',
  'refresh_token',
  'refreshtoken',
  'id_token',
  'private_token',
  'csrf_token',
  'session_token',
  'client_secret',
  'clientsecret',
  'private_key',
  'privatekey',
  'secret_key',
  'secretkey',
  'signing_key',
  'encryption_key',
  'raw_key',
  'rawkey',
  'password',
  'passwd',
  'pwd',
  'secret',
  'token',
  'credential',
  'credentials',
  'bearer',
  'cookie',
  'set_cookie',
]);

const SENSITIVE_KEY_SUFFIXES: readonly string[] = [
  '_api_key',
  '_apikey',
  '_auth_token',
  '_access_token',
  '_refresh_token',
  '_private_token',
  '_session_token',
  '_id_token',
  '_csrf_token',
  '_token',
  '_secret',
  '_secret_key',
  '_access_key',
  '_private_key',
  '_signing_key',
  '_encryption_key',
  '_auth_key',
  '_password',
  '_passwd',
  '_authorization',
  '_credential',
  '_credentials',
];

const SENSITIVE_KEY_SEGMENTS: ReadonlySet<string> = new Set([
  'secret',
  'password',
  'passwd',
  'apikey',
  'authorization',
  'credential',
  'credentials',
]);

const AUTH_HEADER_MULTI_PARAM_SCHEMES: ReadonlySet<string> = new Set([
  'digest',
  'aws4-hmac-sha256',
]);

const STANDALONE_AUTH_SCHEME_RE =
  /(^|[^A-Za-z0-9_-])(Bearer|Basic)([ \t]+)([^\s"',;}\])]+)/gi;

const STANDALONE_TOKEN_PREFIX_RE =
  /(^|[^A-Za-z0-9])(?:sk-[A-Za-z0-9_-]{4,}|(?:github_pat_|ghp_|gho_|ghu_|ghs_|ghr_|glpat-|gldt-|glrt-|xox[bpoas]-)[A-Za-z0-9_-]{6,}|AIza[0-9A-Za-z_-]{20,}|AKIA[0-9A-Z]{16}|eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{6,})/g;

function normalizeKeyForSensitivityCheck(rawKey: string): string {
  return rawKey
    .replace(/([a-z0-9])([A-Z])/g, '$1_$2')
    .replace(/-/g, '_')
    .toLowerCase();
}

/** 判断环境变量名、HTTP Header 名或错误详情属性名是否属于敏感凭据键（支持任意下划线/连字符前缀） */
function isSensitiveFieldKey(rawKey: string): boolean {
  const normalized = normalizeKeyForSensitivityCheck(rawKey);
  if (normalized.length === 0) {
    return false;
  }
  if (EXACT_SENSITIVE_KEY_NAMES.has(normalized)) {
    return true;
  }
  for (const suffix of SENSITIVE_KEY_SUFFIXES) {
    if (normalized.endsWith(suffix)) {
      return true;
    }
  }
  const segments = normalized.split('_').filter((part) => part.length > 0);
  for (let i = 0; i < segments.length; i += 1) {
    const seg = segments[i];
    if (SENSITIVE_KEY_SEGMENTS.has(seg)) {
      return true;
    }
    const next = segments[i + 1];
    if (
      next !== undefined &&
      ((seg === 'api' && next === 'key') ||
        (seg === 'private' && next === 'key') ||
        (seg === 'access' && next === 'key') ||
        (seg === 'auth' && (next === 'key' || next === 'token')) ||
        ((seg === 'access' || seg === 'refresh' || seg === 'bearer') &&
          next === 'token'))
    ) {
      return true;
    }
  }
  return false;
}

/** 确定性扫描并脱敏 URL authority 内嵌凭据（兼容密码中含 `@` 的场景） */
function redactUrlCredentialsInText(input: string): string {
  let out = '';
  let cursor = 0;

  while (cursor < input.length) {
    const schemeIdx = input.indexOf('://', cursor);
    if (schemeIdx === -1) {
      out += input.slice(cursor);
      break;
    }

    const schemeEnd = schemeIdx + 3;
    out += input.slice(cursor, schemeEnd);

    let authorityEnd = schemeEnd;
    while (
      authorityEnd < input.length &&
      !URL_USERINFO_TERMINATORS.has(input[authorityEnd])
    ) {
      authorityEnd += 1;
    }

    const authority = input.slice(schemeEnd, authorityEnd);
    const lastAtRel = authority.lastIndexOf('@');
    if (lastAtRel >= 0) {
      const userinfo = authority.slice(0, lastAtRel);
      if (userinfo.includes(':')) {
        out += '***:***@';
      } else if (userinfo.length > 0) {
        out += '***@';
      } else {
        out += '@';
      }
      cursor = schemeEnd + lastAtRel + 1;
    } else {
      cursor = schemeEnd;
    }
  }

  return out;
}

function isKeyIdentChar(ch: string): boolean {
  return /[A-Za-z0-9_-]/.test(ch);
}

function isUnquotedSecretDelimiter(ch: string): boolean {
  return (
    ch === ' ' ||
    ch === '\t' ||
    ch === '\r' ||
    ch === '\n' ||
    ch === '&' ||
    ch === ';' ||
    ch === ',' ||
    ch === '}' ||
    ch === ']' ||
    ch === ')' ||
    ch === '"' ||
    ch === "'"
  );
}

function matchSensitiveKeyTokenAt(
  input: string,
  idx: number,
): { rawKey: string; normalizedKey: string; afterKey: number } | null {
  // 1. 转义引号键，例如 \"OPENAI_API_KEY\" 或 \"x-api-key\"
  if (input.startsWith('\\"', idx)) {
    let end = idx + 2;
    while (end < input.length && isKeyIdentChar(input[end])) {
      end += 1;
    }
    if (end > idx + 2 && input.startsWith('\\"', end)) {
      const rawKey = input.slice(idx + 2, end);
      if (isSensitiveFieldKey(rawKey)) {
        return {
          rawKey,
          normalizedKey: normalizeKeyForSensitivityCheck(rawKey),
          afterKey: end + 2,
        };
      }
    }
    return null;
  }

  // 2. 标准单/双引号键，例如 "apiKey" 或 'X-Auth-Token'
  const ch = input[idx];
  if ((ch === '"' || ch === "'") && (idx === 0 || input[idx - 1] !== '\\')) {
    let end = idx + 1;
    while (end < input.length && isKeyIdentChar(input[end])) {
      end += 1;
    }
    if (end > idx + 1 && end < input.length && input[end] === ch) {
      const rawKey = input.slice(idx + 1, end);
      if (isSensitiveFieldKey(rawKey)) {
        return {
          rawKey,
          normalizedKey: normalizeKeyForSensitivityCheck(rawKey),
          afterKey: end + 1,
        };
      }
    }
    return null;
  }

  // 3. 无引号完整标识符（要求前后都不是标识符字符，彻底避免下划线边界漏匹配与普通词误伤）
  if (
    /[A-Za-z]/.test(ch) &&
    (idx === 0 || !isKeyIdentChar(input[idx - 1]))
  ) {
    let end = idx + 1;
    while (end < input.length && isKeyIdentChar(input[end])) {
      end += 1;
    }
    const rawKey = input.slice(idx, end);
    if (isSensitiveFieldKey(rawKey)) {
      return {
        rawKey,
        normalizedKey: normalizeKeyForSensitivityCheck(rawKey),
        afterKey: end,
      };
    }
  }

  return null;
}

/** 扫描并脱敏环境变量、HTTP 认证头（含自定义认证头）与 JSON 凭据键值对 */
function redactSensitiveKeyValues(input: string): string {
  let out = '';
  let idx = 0;

  while (idx < input.length) {
    const matched = matchSensitiveKeyTokenAt(input, idx);
    if (matched !== null) {
      let sepIdx = matched.afterKey;
      while (sepIdx < input.length && (input[sepIdx] === ' ' || input[sepIdx] === '\t')) {
        sepIdx += 1;
      }

      if (sepIdx < input.length && (input[sepIdx] === '=' || input[sepIdx] === ':')) {
        let valStart = sepIdx + 1;
        while (
          valStart < input.length &&
          (input[valStart] === ' ' || input[valStart] === '\t')
        ) {
          valStart += 1;
        }

        if (valStart < input.length && input[valStart] !== '\r' && input[valStart] !== '\n') {
          // A. 转义引号值 \"...\"
          if (input.startsWith('\\"', valStart)) {
            let scan = valStart + 2;
            let closed = false;
            while (scan < input.length) {
              if (input[scan] === '\r' || input[scan] === '\n') {
                break;
              }
              if (input.startsWith('\\"', scan)) {
                scan += 2;
                closed = true;
                break;
              }
              if (input[scan] === '\\' && scan + 1 < input.length) {
                scan += 2;
              } else {
                scan += 1;
              }
            }
            if (closed) {
              out += `${input.slice(idx, valStart)}\\"[REDACTED]\\"`;
              idx = scan;
              continue;
            }
          }

          // B. 标准单/双引号值 "..." / '...'
          const quote = input[valStart];
          if (quote === '"' || quote === "'") {
            let scan = valStart + 1;
            let closed = false;
            while (scan < input.length) {
              if (input[scan] === '\r' || input[scan] === '\n') {
                break;
              }
              if (input[scan] === '\\' && scan + 1 < input.length) {
                scan += 2;
                continue;
              }
              if (input[scan] === quote) {
                scan += 1;
                closed = true;
                break;
              }
              scan += 1;
            }
            if (closed) {
              out += `${input.slice(idx, valStart)}${quote}[REDACTED]${quote}`;
              idx = scan;
              continue;
            }
          }

          // C. 无引号值（含 Authorization / Proxy-Authorization 的方案+凭据与多参数方案）
          let firstEnd = valStart;
          while (
            firstEnd < input.length &&
            !isUnquotedSecretDelimiter(input[firstEnd])
          ) {
            firstEnd += 1;
          }

          if (firstEnd > valStart) {
            const firstToken = input.slice(valStart, firstEnd);
            const firstLower = firstToken.toLowerCase();
            const isAuthHeader =
              matched.normalizedKey === 'authorization' ||
              matched.normalizedKey === 'proxy_authorization' ||
              matched.normalizedKey.endsWith('_authorization');

            if (isAuthHeader) {
              let afterFirstSpaces = firstEnd;
              while (
                afterFirstSpaces < input.length &&
                (input[afterFirstSpaces] === ' ' || input[afterFirstSpaces] === '\t')
              ) {
                afterFirstSpaces += 1;
              }

              if (
                AUTH_HEADER_MULTI_PARAM_SCHEMES.has(firstLower) &&
                afterFirstSpaces > firstEnd &&
                afterFirstSpaces < input.length &&
                input[afterFirstSpaces] !== '\r' &&
                input[afterFirstSpaces] !== '\n'
              ) {
                let paramEnd = afterFirstSpaces;
                while (
                  paramEnd < input.length &&
                  input[paramEnd] !== '\r' &&
                  input[paramEnd] !== '\n' &&
                  input[paramEnd] !== ';' &&
                  input[paramEnd] !== '}' &&
                  input[paramEnd] !== ']' &&
                  input[paramEnd] !== ')'
                ) {
                  paramEnd += 1;
                }
                out += `${input.slice(idx, afterFirstSpaces)}[REDACTED]`;
                idx = paramEnd;
                continue;
              }

              // 形如 Authorization: Bearer <tok> 或 Authorization: CustomScheme <tok>
              if (
                /^[A-Za-z][A-Za-z0-9._-]{1,31}$/.test(firstToken) &&
                afterFirstSpaces > firstEnd &&
                afterFirstSpaces < input.length &&
                !isUnquotedSecretDelimiter(input[afterFirstSpaces])
              ) {
                let credEnd = afterFirstSpaces;
                while (
                  credEnd < input.length &&
                  !isUnquotedSecretDelimiter(input[credEnd])
                ) {
                  credEnd += 1;
                }
                const nextToken = input.slice(afterFirstSpaces, credEnd);
                // 避免吞掉紧随其后的下一个 Header 名（如 `X-Next:`）
                if (!nextToken.endsWith(':')) {
                  out += `${input.slice(idx, afterFirstSpaces)}[REDACTED]`;
                  idx = credEnd;
                  continue;
                }
              }
            }

            out += `${input.slice(idx, valStart)}[REDACTED]`;
            idx = firstEnd;
            continue;
          }
        }
      }
    }

    out += input[idx];
    idx += 1;
  }

  return out;
}

/** 脱敏错误消息、stderr 与 Hook 日志中可能残留的环境变量密钥、认证头、API Key、Bearer/Basic 或 URL 凭据（P1-18） */
export function sanitizeAiErrorMessage(message: string): string {
  if (message.length === 0) {
    return message;
  }
  let scrubbed = redactUrlCredentialsInText(message);
  scrubbed = redactSensitiveKeyValues(scrubbed);
  scrubbed = scrubbed.replace(
    STANDALONE_AUTH_SCHEME_RE,
    (_match, lead: string, scheme: string, space: string) =>
      `${lead}${scheme}${space}[REDACTED]`,
  );
  scrubbed = scrubbed.replace(STANDALONE_TOKEN_PREFIX_RE, '$1[REDACTED]');
  return redactSecretFromMessage(scrubbed);
}

function sanitizeUnknownErrorDetail(
  value: unknown,
  depth = 0,
  seen: WeakSet<object> = new WeakSet(),
): unknown {
  if (depth > 8 || value === null || value === undefined) {
    return value;
  }
  if (typeof value === 'string') {
    return sanitizeAiErrorMessage(value);
  }
  if (Array.isArray(value)) {
    if (seen.has(value)) {
      return '[CIRCULAR]';
    }
    seen.add(value);
    return value.map((item) => sanitizeUnknownErrorDetail(item, depth + 1, seen));
  }
  if (typeof value === 'object') {
    if (seen.has(value)) {
      return '[CIRCULAR]';
    }
    seen.add(value);
    const cleaned: Record<string, unknown> = {};
    for (const [key, entry] of Object.entries(value)) {
      if (isSensitiveFieldKey(key)) {
        if (typeof entry === 'string') {
          cleaned[key] = entry.length > 0 ? '[REDACTED]' : '';
        } else if (entry !== null && typeof entry === 'object') {
          cleaned[key] = sanitizeUnknownErrorDetail(entry, depth + 1, seen);
        } else {
          cleaned[key] = '[REDACTED]';
        }
      } else {
        cleaned[key] = sanitizeUnknownErrorDetail(entry, depth + 1, seen);
      }
    }
    return cleaned;
  }
  return value;
}

/** 构造脱敏后的错误副本供 Store 入库与界面展示（覆盖 message 与嵌套 details，绝不泄露明文凭据） */
export function sanitizeAiError(error: AppError | null): AppError | null {
  if (error === null) {
    return null;
  }
  return {
    ...error,
    message: sanitizeAiErrorMessage(error.message),
    details: sanitizeUnknownErrorDetail(error.details),
  };
}

/** 归一化并统一脱敏未知异常为可安全入库的 AppError */
function normalizeAndSanitizeError(err: unknown): AppError {
  const normalized = normalizeCommandError(err);
  return sanitizeAiError(normalized) ?? {
    ...normalized,
    message: sanitizeAiErrorMessage(normalized.message),
  };
}

/** 为后端 AI 生成错误提供可理解、可操作的中文指引（R2-NEW-P0-01：重点识别未绑定端点与端点不一致拒绝错误） */
export function getAiErrorGuidance(error: AppError | null): string | null {
  const bindingError = classifyAiEndpointBindingError(error);
  if (bindingError === 'missing') {
    return '已保存的 API Key 尚未绑定 AI 端点，已拒绝生成（绝不静默回落默认端点）。请前往设置页核对 Base URL 并重新保存 API Key 以建立端点绑定。';
  }
  if (bindingError === 'mismatch') {
    return '当前 AI Base URL 与已保存凭据绑定的端点不一致，已拒绝生成。请前往设置页核对端点并重新保存 API Key。';
  }
  return null;
}

/** 基于真实 AI 设置与凭据就绪状态评估是否允许启用 AI 生成入口（P0-04 / R2-NEW-P0-01，绝不静默回退默认外部服务） */
export function evaluateAiConfigurationReadiness(
  aiSettings:
    | Pick<AiSettingsState, 'baseUrl' | 'model' | 'apiKeyConfigured'>
    | null
    | undefined,
  options?: {
    apiKeyUnavailable?: boolean;
    apiKeyError?: string | null;
    endpointBindingRequired?: boolean;
    endpointBindingMismatch?: boolean;
  },
): AiConfigurationReadiness {
  if (aiSettings === null || aiSettings === undefined) {
    return {
      configured: false,
      reason: '尚未加载 AI 配置，请先在设置中完成端点、模型与 API Key 配置',
    };
  }
  const baseUrlErr = validateBaseUrl(aiSettings.baseUrl);
  if (baseUrlErr !== null) {
    return {
      configured: false,
      reason: `AI 接口地址未就绪：${baseUrlErr}`,
    };
  }
  const modelErr = validateModel(aiSettings.model);
  if (modelErr !== null) {
    return {
      configured: false,
      reason: `AI 模型未就绪：${modelErr}`,
    };
  }
  if (options?.apiKeyUnavailable === true) {
    const customErr = options.apiKeyError?.trim();
    return {
      configured: false,
      reason:
        customErr && customErr.length > 0
          ? customErr
          : '系统凭据库当前不可用，API Key 未就绪，已禁用 AI 生成',
    };
  }
  if (!aiSettings.apiKeyConfigured) {
    return {
      configured: false,
      reason: '尚未配置 AI API Key，请先在设置中保存凭据后再生成',
    };
  }
  if (options?.endpointBindingRequired === true) {
    return {
      configured: false,
      reason:
        '已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点），请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定',
    };
  }
  if (options?.endpointBindingMismatch === true) {
    return {
      configured: false,
      reason:
        '当前 AI Base URL 与已保存凭据绑定的端点不一致，已阻止生成，请在设置中重新保存该端点对应的 API Key',
    };
  }
  return {
    configured: true,
    reason: null,
  };
}

const VALID_DOM_FOCUS_SCOPES: ReadonlySet<FocusScope> = new Set<FocusScope>([
  'global',
  'bookmarks',
  'sidebar',
  'working_copy',
  'file_list',
  'composer',
  'commit_list',
  'stash_list',
  'diff_viewer',
  'text_input',
]);

const NON_TEXT_INPUT_TYPES: ReadonlySet<string> = new Set([
  'button',
  'checkbox',
  'color',
  'file',
  'hidden',
  'image',
  'radio',
  'range',
  'reset',
  'submit',
]);

function asDomElementLike(value: unknown): DomFocusElementLike | null {
  if (value === null || typeof value !== 'object') {
    return null;
  }
  const candidate = value as DomFocusElementLike;
  if (
    typeof candidate.tagName === 'string' ||
    typeof candidate.getAttribute === 'function' ||
    typeof candidate.closest === 'function'
  ) {
    return candidate;
  }
  return null;
}

function isEditableDomElement(el: DomFocusElementLike | null): boolean {
  if (el === null) {
    return false;
  }
  if (el.isContentEditable === true) {
    return true;
  }
  const tag = (el.tagName ?? '').toUpperCase();
  if (tag === 'TEXTAREA') {
    return el.readOnly !== true && el.disabled !== true;
  }
  if (tag === 'INPUT') {
    const inputType = (el.type ?? el.getAttribute?.('type') ?? 'text').toLowerCase();
    if (NON_TEXT_INPUT_TYPES.has(inputType)) {
      return false;
    }
    return el.readOnly !== true && el.disabled !== true;
  }
  return false;
}

function findFocusScopeFromDomElement(el: DomFocusElementLike | null): FocusScope | null {
  if (el === null) {
    return null;
  }
  if (typeof el.closest === 'function') {
    const host = el.closest('[data-focus-scope]');
    const raw = host?.getAttribute?.('data-focus-scope') ?? null;
    if (raw !== null && VALID_DOM_FOCUS_SCOPES.has(raw as FocusScope)) {
      return raw as FocusScope;
    }
  }
  let cursor: DomFocusElementLike | null = el;
  let guard = 0;
  while (cursor !== null && guard < 64) {
    const raw = cursor.getAttribute?.('data-focus-scope') ?? null;
    if (raw !== null && VALID_DOM_FOCUS_SCOPES.has(raw as FocusScope)) {
      return raw as FocusScope;
    }
    cursor = cursor.parentElement ?? null;
    guard += 1;
  }
  return null;
}

/** 基于真实事件目标或 `document.activeElement` 解析当前 DOM 焦点作用域与文本输入态（P1-17） */
export function resolveDomFocusContext(
  target?: EventTarget | Element | DomFocusElementLike | null,
  fallbackScope: FocusScope = 'global',
): ResolvedDomFocusContext {
  const activeEl =
    typeof document !== 'undefined' ? asDomElementLike(document.activeElement) : null;
  const targetEl = asDomElementLike(target);

  // 若事件 target 是有效子元素（而非 window/document/body），优先使用真实焦点元素或 target
  const primaryEl =
    activeEl !== null && (activeEl.tagName ?? '').toUpperCase() !== 'BODY'
      ? activeEl
      : targetEl ?? activeEl;

  const resolvedScope =
    findFocusScopeFromDomElement(primaryEl) ??
    (primaryEl !== targetEl ? findFocusScopeFromDomElement(targetEl) : null) ??
    fallbackScope;

  const isTextInputFocused =
    isEditableDomElement(primaryEl) ||
    (primaryEl !== targetEl && isEditableDomElement(targetEl));

  return {
    focusScope: resolvedScope,
    isTextInputFocused,
  };
}

function normalizeOid(oid: string | null | undefined): string | null {
  if (typeof oid !== 'string') {
    return null;
  }
  const trimmed = oid.trim().toLowerCase();
  return trimmed.length > 0 ? trimmed : null;
}

// 模块级单调序列与实例标识：确保跨 store、跨窗口、同仓并发签发的 requestId / operationId 全局唯一（P1-16）
let globalStoreInstanceSeq = 0;
let globalAiRequestSeq = 0;
let globalCommitOpSeq = 0;

function generateUniqueEntropy(): string {
  if (
    typeof globalThis !== 'undefined' &&
    typeof globalThis.crypto !== 'undefined' &&
    typeof globalThis.crypto.randomUUID === 'function'
  ) {
    return globalThis.crypto.randomUUID().replace(/-/g, '').slice(0, 12);
  }
  const timePart = Date.now().toString(36);
  const randPart = Math.floor(Math.random() * 0xffffffff)
    .toString(36)
    .padStart(7, '0');
  return `${timePart}${randPart}`;
}

function addBoundedSetEntry(
  set: Set<string>,
  value: string,
  maxSize: number,
  protectedValue?: string | null,
): void {
  if (set.has(value)) {
    return;
  }
  while (set.size >= maxSize) {
    let evicted = false;
    for (const oldest of set) {
      if (oldest === protectedValue) {
        continue;
      }
      set.delete(oldest);
      evicted = true;
      break;
    }
    if (!evicted) {
      break;
    }
  }
  set.add(value);
}

function setBoundedMapEntry<V>(
  map: Map<string, V>,
  key: string,
  value: V,
  maxSize: number,
  protectedKey?: string | null,
): void {
  if (map.has(key)) {
    map.delete(key);
  }
  while (map.size >= maxSize) {
    let evicted = false;
    for (const oldestKey of map.keys()) {
      if (oldestKey === protectedKey) {
        continue;
      }
      map.delete(oldestKey);
      evicted = true;
      break;
    }
    if (!evicted) {
      break;
    }
  }
  map.set(key, value);
}

const IGNORED_AI_MODIFIER_KEYS: ReadonlySet<string> = new Set([
  'Meta',
  'Control',
  'Alt',
  'Shift',
  'CapsLock',
]);

/** 检测当前运行环境的快捷键平台家族（macOS vs Windows/Linux） */
export function detectAiShortcutPlatform(): AiShortcutPlatform {
  if (typeof navigator === 'undefined') {
    return 'macos';
  }
  const source = `${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`;
  return /Mac|iPhone|iPad|iPod/i.test(source) ? 'macos' : 'windows';
}

/** 从冻结动作目录读取 `composer.ai_generate` 在指定平台的标准快捷键提示文本 */
export function getAiGenerateShortcutLabel(
  platform: AiShortcutPlatform = detectAiShortcutPlatform(),
): string {
  const action = getActionById(AI_GENERATE_ACTION_ID);
  const shortcut =
    platform === 'macos' ? action?.macosShortcut : action?.windowsShortcut;
  return shortcut ?? (platform === 'macos' ? 'Cmd+Shift+G' : 'Ctrl+Shift+G');
}

/** 将键盘事件归一化为与 ACTION_CATALOG 一致的快捷键表达式 */
export function formatAiKeyboardEventShortcut(
  event: AiKeyboardEventLike,
  platform: AiShortcutPlatform,
): string | null {
  if (!event.key && !event.code) {
    return null;
  }
  if (IGNORED_AI_MODIFIER_KEYS.has(event.key)) {
    return null;
  }

  const parts: string[] = [];
  if (platform === 'macos') {
    if (event.metaKey) {
      parts.push('Cmd');
    }
    if (event.ctrlKey) {
      parts.push('Ctrl');
    }
  } else {
    if (event.ctrlKey) {
      parts.push('Ctrl');
    }
    if (event.metaKey) {
      parts.push('Meta');
    }
  }

  if (event.altKey) {
    parts.push('Alt');
  }
  if (event.shiftKey) {
    parts.push('Shift');
  }

  let keyToken = event.key === ' ' || event.code === 'Space' ? 'Space' : event.key;
  if (event.code) {
    const keyMatch = /^Key([A-Z])$/.exec(event.code);
    const digitMatch = /^Digit([0-9])$/.exec(event.code);
    if (event.altKey && keyMatch) {
      keyToken = keyMatch[1];
    } else if (event.altKey && digitMatch) {
      keyToken = digitMatch[1];
    } else if ((!keyToken || keyToken.length === 0) && keyMatch) {
      keyToken = keyMatch[1];
    }
  }

  parts.push(keyToken);
  const normalized = normalizeShortcut(parts.join('+'));
  return normalized.length > 0 ? normalized : null;
}

/** 判定键盘事件是否精确命中当前平台下的 AI 生成快捷键（Cmd+Shift+G / Ctrl+Shift+G） */
export function matchesAiGenerateShortcut(
  event: AiKeyboardEventLike,
  platform: AiShortcutPlatform = detectAiShortcutPlatform(),
): boolean {
  const expected = normalizeShortcut(getAiGenerateShortcutLabel(platform));
  const actual = formatAiKeyboardEventShortcut(event, platform);
  return actual !== null && expected.length > 0 && actual === expected;
}

function normalizeConfirmedAiConfigBinding(
  binding: AiConfirmedConfigBinding | null | undefined,
): AiConfirmedConfigBinding | null {
  if (binding === null || binding === undefined || typeof binding !== 'object') {
    return null;
  }
  const { configVersion, expectedBaseUrl, expectedModel } = binding;
  if (
    typeof configVersion !== 'number' ||
    !Number.isSafeInteger(configVersion) ||
    configVersion < 1 ||
    typeof expectedBaseUrl !== 'string' ||
    expectedBaseUrl.trim().length === 0 ||
    typeof expectedModel !== 'string' ||
    expectedModel.trim().length === 0
  ) {
    return null;
  }
  return {
    configVersion,
    expectedBaseUrl: expectedBaseUrl.trim(),
    expectedModel: expectedModel.trim(),
  };
}

function resolveTerminalFrameGraceMs(
  overrideMs: number | undefined,
  fallbackMs: number,
): number {
  const candidate = overrideMs !== undefined ? overrideMs : fallbackMs;
  if (typeof candidate === 'number' && Number.isFinite(candidate) && candidate >= 0) {
    return Math.floor(candidate);
  }
  return DEFAULT_TERMINAL_FRAME_GRACE_MS;
}

/** 创建按仓库隔离草稿与提交选项、并严格隔离 AI 流式预览的 Store 实例 */
export function createDraftStore(
  initial?: string | null | CreateDraftStoreOptions,
) {
  const optionsObj =
    typeof initial === 'object' && initial !== null ? initial : undefined;
  const initialRepoId =
    typeof initial === 'string' || initial === null
      ? initial
      : (optionsObj?.repoId ?? null);
  const initialIndexVersion = optionsObj?.indexVersion ?? null;
  const hasInitialHeadOid = optionsObj?.headOid !== undefined;
  const initialHeadOid = hasInitialHeadOid ? normalizeOid(optionsObj.headOid) : null;
  const initialHeadKind = optionsObj?.headKind ?? null;
  const initialWindowId =
    typeof optionsObj?.windowId === 'string' && optionsObj.windowId.trim().length > 0
      ? optionsObj.windowId.trim()
      : DEFAULT_DRAFT_WINDOW_ID;
  const initialSubject = optionsObj?.initialSubject ?? '';
  const initialBody = optionsObj?.initialBody ?? '';
  const initialDraftRevision =
    optionsObj?.initialDraftRevision !== undefined &&
    isFiniteNumber(optionsObj.initialDraftRevision) &&
    optionsObj.initialDraftRevision >= 1
      ? optionsObj.initialDraftRevision
      : 1;
  const defaultRefreshSnapshot = optionsObj?.refreshSnapshot ?? null;
  const defaultOnSnapshotRefreshed = optionsObj?.onSnapshotRefreshed ?? null;
  const defaultAmendBaselineLoader = optionsObj?.amendBaselineLoader ?? null;
  const defaultAiTransport = optionsObj?.aiTransport ?? defaultAiGenerationTransport;
  const defaultOnCancelError = optionsObj?.onCancelError ?? null;
  const maxRequestHistory =
    optionsObj?.maxRequestHistory !== undefined &&
    isFiniteNumber(optionsObj.maxRequestHistory) &&
    optionsObj.maxRequestHistory >= 1
      ? Math.floor(optionsObj.maxRequestHistory)
      : MAX_AI_REQUEST_TERMINALS;
  const maxSeenRequestIds = Math.max(MAX_SEEN_REQUEST_IDS, maxRequestHistory * 2);
  const defaultTerminalFrameGraceMs = resolveTerminalFrameGraceMs(
    optionsObj?.terminalFrameGraceMs,
    DEFAULT_TERMINAL_FRAME_GRACE_MS,
  );
  const storeInstanceId = `s${++globalStoreInstanceSeq}-${generateUniqueEntropy().slice(0, 6)}`;

  // 按 repoId 独立维护各仓库草稿槽与提交诊断状态，切仓 A->B->A 绝不串仓也绝不丢稿
  const repoSlots = new Map<string, RepoDraftSlot>();

  // ── 当前激活仓库的用户草稿与提交状态（与 AI 流式预览严格隔离） ──
  let repoId = $state<string | null>(initialRepoId);
  let windowId = $state<string>(initialWindowId);
  let subject = $state<string>(initialSubject);
  let body = $state<string>(initialBody);
  let draftRevision = $state<number>(initialDraftRevision);
  let noVerify = $state<boolean>(false);
  let amend = $state<boolean>(false);
  let preAmendDraft = $state<PreAmendDraftBackup | null>(null);
  let amendBaseline = $state<AmendBaselineState | null>(null);
  let amendBaselineLoading = $state<boolean>(false);
  let amendBaselineError = $state<AppError | null>(null);
  let amendBaselineApplied = $state<boolean>(false);
  let amendDraftModifiedFields = $state<AmendDraftModifiedFields>({
    subject: false,
    body: false,
  });
  let amendTargetConfirmationRequired = $state<boolean>(false);
  let amendDriftedFromHeadOid = $state<string | null>(null);
  let amendBaselineAttempted = $state<boolean>(false);
  let latestRepoRefs = $state<RefTreeSnapshot | null>(null);
  let lastSyncedRefsFingerprint = $state<string | null>(null);
  let submitting = $state<boolean>(false);
  let refreshInFlight = $state<boolean>(false);
  let hookLogs = $state<string[]>([]);
  let lastError = $state<AppError | null>(null);
  let lastErrorStderr = $state<string | null>(null);
  let requiresRefreshReview = $state<boolean>(false);
  let pendingLatestVersions = $state<PendingLatestVersions | null>(null);
  let refreshedSnapshot = $state<RepoSnapshot | null>(null);
  let snapshotAppliedForReview = $state<boolean>(false);
  let minRequiredStateVersion = $state<number | null>(null);
  let minRequiredIndexVersion = $state<number | null>(null);

  // ── AI 流式预览状态（不经用户显式采纳绝不回写草稿；失效后禁止采纳） ──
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
  let activeStreamWindowId = $state<string>(initialWindowId);
  let preGenerationDraft = $state<AiDraftSnapshot | null>(null);
  let manuallyEditedFields = $state<AiManuallyEditedFields>({
    subject: false,
    body: false,
  });
  let directAppliedFields = $state<AiManuallyEditedFields>({
    subject: false,
    body: false,
  });
  let lastTerminalRecord = $state<AiStreamTerminalRecord | null>(null);
  let lastCancelError = $state<AppError | null>(null);
  let lastCancelErrorRequestId = $state<string | null>(null);
  let lastCancelRecord = $state<AiCancelStatusRecord | null>(null);
  let lastCancelLifecycle = $state<AiCancelLifecycleEvent | null>(null);
  let cancelLifecycleVersion = $state<number>(0);
  let streamSessionGeneration = $state<number>(0);
  let discardPreview = $state<boolean>(false);
  let activeDispatchState = $state<AiRequestDispatchState | null>(null);
  let confirmedAiConfigBinding = $state<AiConfirmedConfigBinding | null>(
    normalizeConfirmedAiConfigBinding(optionsObj?.confirmedAiConfigBinding ?? null),
  );

  interface TrackedAiRequestSession {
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

  /** 清理单个追踪会话的终态帧宽限等待定时器（防定时器泄漏与过期触发，R2-NEW-P1-02） */
  function clearSessionTerminalGraceTimer(
    session: TrackedAiRequestSession | null,
  ): void {
    if (session !== null && session.terminalGraceTimer !== null) {
      clearTimeout(session.terminalGraceTimer);
      session.terminalGraceTimer = null;
    }
  }

  /** 判定指定请求是否处于后端取消在途或 cancel_failed 态（严禁宽限定时器覆写待重试取消失败态，R2-NEW-P1-02） */
  function isPendingOrFailedBackendCancel(requestId: string): boolean {
    if (inFlightBackendCancelPromises.has(requestId)) {
      return true;
    }
    const cancelStatus = cancelStatuses.get(requestId);
    if (cancelStatus !== undefined && cancelStatus.status === 'failed') {
      return true;
    }
    return cancelLifecycles.get(requestId)?.phase === 'cancel_failed';
  }

  /** 同步或清除当前已获后端确认的 AI 配置绑定（供 App.svelte 在同步确认/清空/恢复阻断时更新，P0-07 / R2-NEW-P0-01） */
  function setConfirmedAiConfigBinding(
    binding: AiConfirmedConfigBinding | null,
  ): void {
    confirmedAiConfigBinding = normalizeConfirmedAiConfigBinding(binding);
  }

  // 内部代际、已消费请求集合、有界终态记录、按请求隔离的在途会话与可重试取消状态（10I P0-09）
  let knownIndexVersion = $state<number | null>(initialIndexVersion);
  let knownHeadOid = $state<string | null>(initialHeadOid);
  let hasKnownHeadOid = $state<boolean>(hasInitialHeadOid);
  let knownHeadKind = $state<HeadKind | null>(initialHeadKind);
  let knownOperationKind = $state<RepoOperationKind>('None');
  let knownConflictCount = $state<number>(0);
  let amendBaselineRequestSeq = 0;
  let amendRiskReverifySeq = 0;
  const lastAmendBaselineLoaders = new Map<string, AmendBaselineLoader>();
  let activeCommitOperationId = $state<string | null>(null);
  let onCancelStream: AiStreamCancelCallback | null = null;
  let onCancelErrorStream: AiCancelErrorCallback | null = null;
  let activeApplyMode: AiStreamApplyMode = 'preview';
  let activeChannel: IpcChannelLike<IpcStreamFrame> | null = null;
  let activeTransport: AiGenerationTransport | null = null;
  let activeTransportRequestId: string | null = null;
  let activeTransportInFlight = false;
  let activeSession: TrackedAiRequestSession | null = null;
  let disposed = false;
  let activeFinalizeCallback:
    | ((
        terminal: AiStreamTerminalKind,
        reason: AiStreamCancelReason | null,
        error: AppError | null,
      ) => void)
    | null = null;
  let repoSwitchGeneration = $state<number>(1);
  let activeStreamSessionGen = 0;
  let lastHookEventSeq = 0;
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

  if (initialRepoId !== null) {
    repoSlots.set(
      initialRepoId,
      createEmptyRepoSlot({
        subject: initialSubject,
        body: initialBody,
        draftRevision: initialDraftRevision,
        knownIndexVersion: initialIndexVersion,
        knownHeadOid: initialHeadOid,
        hasKnownHeadOid,
        knownHeadKind: initialHeadKind,
      }),
    );
  }

  // ── 50/72 软提示派生值（仅提示，绝不截断） ──
  const subjectLength = $derived<number>(countCodePoints(subject));
  const subjectOverLimit = $derived<boolean>(subjectLength > SUBJECT_SOFT_LIMIT);
  const bodyMaxLineLength = $derived<number>(computeBodyMaxLineLength(body));
  const bodyOverLimit = $derived<boolean>(bodyMaxLineLength > BODY_LINE_SOFT_LIMIT);

  // ── Amend 能力门控、严格基准就绪校验与当前 AI 基准派生值（R1-P1-01 / R1-P1-02） ──
  const amendDisabledReason = $derived<string | null>(
    getAmendUnavailableReason({
      hasRepo: repoId !== null,
      headKind: knownHeadKind,
      operationKind: knownOperationKind,
      conflictCount: knownConflictCount,
      baseline: amendBaseline,
    }),
  );
  const canAmendCurrentRepo = $derived<boolean>(amendDisabledReason === null);

  /**
   * 评估当前 Amend 基准是否已加载、与仓库/HEAD 完全匹配且已通过 HEAD 漂移目标确认（R1-P1-01）：
   * - 非 Amend 模式下返回 `{ ready: true, reason: null }`；
   * - Amend 模式下严禁接受空基准、错仓基准、旧 HEAD 基准或未经确认的漂移目标。
   */
  function evaluateAmendReadiness(
    snapshotOverride?: AmendSnapshotCheckTarget | null,
  ): { ready: boolean; reason: string | null } {
    if (!amend) {
      return { ready: true, reason: null };
    }
    if (amendBaselineLoading) {
      return {
        ready: false,
        reason: '正在加载 Amend 基准信息，请稍候',
      };
    }

    if (snapshotOverride !== undefined) {
      if (snapshotOverride === null) {
        return {
          ready: false,
          reason: '请先打开本地仓库后再执行 Amend',
        };
      }
      if (repoId === null || snapshotOverride.repoId !== repoId) {
        return {
          ready: false,
          reason: '正在同步当前仓库 Amend 基准绑定，请稍候',
        };
      }
      const snapUnavailable = getAmendUnavailableReason({
        hasRepo: true,
        headKind: snapshotOverride.headKind,
        operationKind: snapshotOverride.operationKind,
        conflictCount: snapshotOverride.conflictCount,
        baseline: amendBaseline,
      });
      if (snapUnavailable !== null) {
        return { ready: false, reason: snapUnavailable };
      }
    } else if (amendDisabledReason !== null) {
      return { ready: false, reason: amendDisabledReason };
    }

    const expectedHead =
      snapshotOverride !== undefined && snapshotOverride !== null
        ? normalizeOid(snapshotOverride.headOid)
        : hasKnownHeadOid
          ? knownHeadOid
          : undefined;

    if (amendTargetConfirmationRequired) {
      if (
        amendBaseline === null ||
        repoId === null ||
        amendBaseline.repoId !== repoId ||
        (expectedHead !== undefined &&
          (expectedHead === null || amendBaseline.headOid !== expectedHead))
      ) {
        return {
          ready: false,
          reason: '仓库 HEAD 已发生变化，请先重新加载新 HEAD 基准并确认 Amend 目标后再继续',
        };
      }
      return {
        ready: false,
        reason: '仓库 HEAD 已发生变化，请先确认是否以新 HEAD 作为 Amend 目标（或取消 Amend）后再继续',
      };
    }

    if (amendBaseline === null) {
      return {
        ready: false,
        reason: 'Amend 基准信息尚未加载完成，请先重新加载当前 HEAD 基准后再执行 Amend',
      };
    }
    if (repoId === null || amendBaseline.repoId !== repoId) {
      return {
        ready: false,
        reason: 'Amend 基准所属仓库与当前仓库不匹配，请重新加载基准后再执行 Amend',
      };
    }
    if (!amendBaseline.hasHead || !amendBaseline.canAmend) {
      return {
        ready: false,
        reason: '当前仓库状态不允许执行 Amend（存在进行中操作或未解决冲突）',
      };
    }
    if (
      expectedHead !== undefined &&
      (expectedHead === null || amendBaseline.headOid !== expectedHead)
    ) {
      return {
        ready: false,
        reason: 'Amend 基准与当前仓库 HEAD 不匹配，请先重新加载并确认新目标后再执行 Amend',
      };
    }
    return { ready: true, reason: null };
  }

  const amendReadiness = $derived(evaluateAmendReadiness());
  const isAmendBaselineReady = $derived<boolean>(amend && amendReadiness.ready);
  const amendNotReadyReason = $derived<string | null>(
    amend && !amendReadiness.ready ? amendReadiness.reason : null,
  );
  const canAmendMessageOnlyNow = $derived<boolean>(
    amend &&
      canAmendCurrentRepo &&
      isAmendBaselineReady &&
      amendBaseline !== null &&
      amendBaseline.allowMessageOnlyAmend,
  );

  /** 供 App.svelte / Composer.svelte 结合实时快照复核当前 Amend 基准是否已就绪 */
  function isAmendBaselineReadyFor(
    snapshotOverride?: AmendSnapshotCheckTarget | null,
  ): boolean {
    if (!amend) {
      return false;
    }
    return evaluateAmendReadiness(snapshotOverride).ready;
  }

  /**
   * 评估当前 Amend 模式下是否允许发起 AI 生成（R1-P1-01）：
   * - 生产与全部已知 HEAD / 存在基准加载器 / 发生过漂移的场景均严格要求 `isAmendBaselineReady`；
   * - 仅在无头且未注入加载器、未绑定 HEAD、无漂移与无错误的纯兼容单测模式下保留既有无加载器回退。
   */
  function evaluateAmendAiReadiness(
    snapshotOverride?: AmendSnapshotCheckTarget | null,
  ): { allowed: boolean; reason: string | null } {
    if (!amend) {
      return { allowed: true, reason: null };
    }
    const readiness = evaluateAmendReadiness(snapshotOverride);
    if (readiness.ready) {
      return { allowed: true, reason: null };
    }
    const isLegacyHeadlessNoLoader =
      !amendBaselineLoading &&
      amendBaseline === null &&
      amendBaselineError === null &&
      !amendBaselineAttempted &&
      !amendTargetConfirmationRequired &&
      !hasKnownHeadOid &&
      resolveAmendBaselineLoader() === null &&
      (snapshotOverride === undefined ||
        (snapshotOverride !== null &&
          snapshotOverride.headKind !== 'Unborn' &&
          snapshotOverride.conflictCount === 0 &&
          snapshotOverride.operationKind === 'None'));
    if (isLegacyHeadlessNoLoader) {
      return { allowed: true, reason: null };
    }
    return { allowed: false, reason: readiness.reason };
  }

  /** 解析当前提交模式下 AI 生成应使用的基准 OID（普通模式取 HEAD，Amend 模式优先取首父 HEAD^1，根提交为 null） */
  function resolveAiBaseOid(fallbackHeadOid?: string | null): string | null {
    const fallbackNormalized =
      fallbackHeadOid !== undefined
        ? normalizeOid(fallbackHeadOid)
        : hasKnownHeadOid
          ? knownHeadOid
          : null;
    if (amend && amendBaseline !== null && amendBaseline.hasHead) {
      if (!hasKnownHeadOid || knownHeadOid === null || amendBaseline.headOid === knownHeadOid) {
        return amendBaseline.aiDiffParentOid;
      }
    }
    return fallbackNormalized;
  }

  /** 判定指定 baseOid 是否与当前提交模式及实时 HEAD/Amend 基准匹配 */
  function isBaseOidMatchingCurrentContext(candidateBaseOid: string | null): boolean {
    if (amend && amendBaseline !== null && amendBaseline.hasHead) {
      if (candidateBaseOid === amendBaseline.aiDiffParentOid) {
        return !hasKnownHeadOid || knownHeadOid === null || amendBaseline.headOid === knownHeadOid;
      }
      // 与后端 lib.rs 保持一致：Amend 模式下亦兼容直接传入待修订 HEAD OID 的既有调用方
      if (hasKnownHeadOid && candidateBaseOid === knownHeadOid) {
        return true;
      }
      return false;
    }
    return !hasKnownHeadOid || candidateBaseOid === knownHeadOid;
  }

  const effectiveAiBaseOid = $derived<string | null>(resolveAiBaseOid());

  // ── 当前提交模式与 AI 控制状态机派生值 ──
  const commitMode = $derived<AiCommitMode>(amend ? 'amend' : 'normal');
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

  // ── 当前活跃流式会话元数据（绑定 repoId 与 windowId，P1-16） ──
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

  // ── AI 预览是否处于可安全采纳的有效态（取消、失败、手改、indexVersion/HEAD/mode/window 漂移或换仓均禁止采纳） ──
  const hasPreviewText = $derived<boolean>(
    previewSubject.trim().length > 0 ||
      previewBody.trim().length > 0 ||
      streamBuffer.trim().length > 0,
  );
  const baseOidMatchesActiveStream = $derived.by<boolean>(() => {
    if (activeStreamHasHeadOid && hasKnownHeadOid && activeStreamHeadOid !== knownHeadOid) {
      return false;
    }
    if (!activeStreamHasBaseOid) {
      return true;
    }
    return isBaseOidMatchingCurrentContext(activeStreamBaseOid);
  });
  const canAdoptPreview = $derived<boolean>(
    !previewInvalidated &&
      activeStream !== null &&
      (streamPhase === 'completed' || streamPhase === 'streaming') &&
      hasPreviewText &&
      (repoId === null || activeStream.repoId === repoId) &&
      activeStreamWindowId === windowId &&
      (knownIndexVersion === null || activeStream.indexVersion === knownIndexVersion) &&
      baseOidMatchesActiveStream &&
      activeStream.draftRevision === draftRevision &&
      activeStreamAmend === amend,
  );

  /** 将当前激活仓库的草稿与提交选项状态写回对应槽位（direct 未完成流期间对未手改字段持久保留原稿，绝不丢稿） */
  function persistCurrentSlot(): void {
    if (repoId === null) {
      return;
    }
    const preDraft =
      activeApplyMode === 'direct' && streamPhase === 'streaming' && !terminalSeen
        ? preGenerationDraft
        : null;
    const persistedSubject =
      preDraft !== null && !manuallyEditedFields.subject ? preDraft.subject : subject;
    const persistedBody =
      preDraft !== null && !manuallyEditedFields.body ? preDraft.body : body;

    repoSlots.set(repoId, {
      subject: persistedSubject,
      body: persistedBody,
      draftRevision,
      noVerify,
      amend,
      preAmendDraft: preAmendDraft === null ? null : { ...preAmendDraft },
      amendBaseline,
      amendBaselineError,
      amendBaselineApplied,
      amendDraftModifiedFields: { ...amendDraftModifiedFields },
      amendTargetConfirmationRequired,
      amendDriftedFromHeadOid,
      amendBaselineAttempted,
      latestRepoRefs,
      lastSyncedRefsFingerprint,
      hookLogs: [...hookLogs],
      lastError,
      lastErrorStderr,
      knownIndexVersion,
      knownHeadOid,
      hasKnownHeadOid,
      knownHeadKind,
      knownOperationKind,
      knownConflictCount,
      requiresRefreshReview,
      pendingLatestVersions:
        pendingLatestVersions === null ? null : { ...pendingLatestVersions },
      refreshedSnapshot,
      snapshotAppliedForReview,
      minRequiredStateVersion,
      minRequiredIndexVersion,
    });
  }

  /** 将指定槽位状态加载到当前激活视图 */
  function loadSlotIntoState(slot: RepoDraftSlot): void {
    subject = slot.subject;
    body = slot.body;
    draftRevision = slot.draftRevision;
    noVerify = slot.noVerify;
    amend = slot.amend;
    preAmendDraft = slot.preAmendDraft === null ? null : { ...slot.preAmendDraft };
    amendBaseline = slot.amendBaseline;
    amendBaselineError = slot.amendBaselineError;
    amendBaselineApplied = slot.amendBaselineApplied;
    amendDraftModifiedFields = { ...slot.amendDraftModifiedFields };
    amendTargetConfirmationRequired = slot.amendTargetConfirmationRequired;
    amendDriftedFromHeadOid = slot.amendDriftedFromHeadOid;
    amendBaselineAttempted = slot.amendBaselineAttempted;
    latestRepoRefs = slot.latestRepoRefs;
    lastSyncedRefsFingerprint = slot.lastSyncedRefsFingerprint;
    hookLogs = [...slot.hookLogs];
    lastError = slot.lastError;
    lastErrorStderr = slot.lastErrorStderr;
    knownIndexVersion = slot.knownIndexVersion;
    knownHeadOid = slot.knownHeadOid;
    hasKnownHeadOid = slot.hasKnownHeadOid;
    knownHeadKind = slot.knownHeadKind;
    knownOperationKind = slot.knownOperationKind;
    knownConflictCount = slot.knownConflictCount;
    requiresRefreshReview = slot.requiresRefreshReview;
    pendingLatestVersions =
      slot.pendingLatestVersions === null ? null : { ...slot.pendingLatestVersions };
    refreshedSnapshot = slot.refreshedSnapshot;
    snapshotAppliedForReview = slot.snapshotAppliedForReview;
    minRequiredStateVersion = slot.minRequiredStateVersion;
    minRequiredIndexVersion = slot.minRequiredIndexVersion;
  }

  function createCommitOperationId(targetRepoId: string): string {
    globalCommitOpSeq += 1;
    const entropy = generateUniqueEntropy().slice(0, 8);
    return `op-commit-${targetRepoId}-${storeInstanceId}-${repoSwitchGeneration}-${globalCommitOpSeq}-${entropy}`;
  }

  /** 签发全新的全局唯一 AI 流式请求身份（模块级单调序列 + 实例标识 + 随机熵，杜绝跨 store/跨窗口碰撞，P1-16） */
  function issueAiStreamIdentity(params: {
    repoId?: string;
    indexVersion: number;
    draftRevision?: number;
    commitMode?: AiCommitMode;
    baseOid?: string | null;
    windowId?: string;
  }): AiStreamIdentity | null {
    const targetRepoId = params.repoId ?? repoId;
    if (
      targetRepoId === null ||
      targetRepoId.trim().length === 0 ||
      !isFiniteNumber(params.indexVersion)
    ) {
      return null;
    }
    const targetRevision = params.draftRevision ?? draftRevision;
    if (!isFiniteNumber(targetRevision)) {
      return null;
    }
    globalAiRequestSeq += 1;
    const entropy = generateUniqueEntropy();
    const suffix = `${targetRepoId}-${storeInstanceId}-${repoSwitchGeneration}-${streamSessionGeneration + 1}-${globalAiRequestSeq}-${entropy}`;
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
      activeStream?.requestId ?? null,
    );
    if (activeStream?.requestId === requestId) {
      activeDispatchState = state;
    }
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
    const sanitizedError = sanitizeAiError(error);
    const record: AiStreamTerminalRecord = {
      requestId: identity.requestId,
      operationId: identity.operationId,
      repoId: identity.repoId,
      windowId: identity.windowId ?? activeStreamWindowId,
      indexVersion: identity.indexVersion,
      draftRevision: identity.draftRevision,
      commitMode: identity.commitMode ?? activeStreamCommitMode,
      baseOid:
        identity.baseOid !== undefined
          ? normalizeOid(identity.baseOid)
          : activeStreamBaseOid,
      terminal,
      reason,
      error: sanitizedError,
      lastSeq: seqOverride ?? lastSeq,
      terminalTransitionCount: 1,
    };
    setBoundedMapEntry(
      requestTerminals,
      identity.requestId,
      record,
      maxRequestHistory,
      activeStream?.requestId ?? null,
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
      activeStream?.requestId ?? null,
    );
    lastCancelLifecycle = merged;
    cancelLifecycleVersion += 1;
    if (!silent) {
      notifyAiLifecycleListeners();
    }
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
    if (activeSession === session) {
      activeSession = null;
    }
    const ch = session.channel;
    session.channel = null;
    if (activeChannel === ch) {
      activeChannel = null;
    }
    if (disposeChannel && ch !== null && !ch.isDisposed) {
      ch.dispose();
    }
    return session;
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

    if (activeTransportRequestId === reqId) {
      activeTransportInFlight = false;
      activeTransport = null;
      activeTransportRequestId = null;
    }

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
        activeStream?.requestId ?? null,
      );
      if (lastCancelRecord?.requestId === reqId) {
        lastCancelRecord = resolvedRecord;
      }
    }
    refreshRemainingCancelError(reqId);

    // 先写入唯一终态记录，再更新取消生命周期，最后统一通知监听方，确保回调读取到完整一致的终态
    recordRequestTerminal(session.identity, terminal, reason, error, session.lastSeq, true);

    if (terminal === 'cancelled') {
      addBoundedSetEntry(
        succeededCancelRequestIds,
        reqId,
        maxRequestHistory,
        activeStream?.requestId ?? null,
      );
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

  /**
   * 按 requestId 调用底层 aiCancelGeneration（10E P0-05 / P0-06 / P2-05 / 10I P0-09）：
   * - 清晰推进 cancelling -> cancelled（底层确认）或 cancel_failed（保留失败 requestId 与重试能力）；
   * - 仅对 `in_flight` 请求调用底层取消；取消成功或后端已先到达终态时安全释放开放 Channel 并通知生产回调收口；
   * - 同 requestId 并发在途去重，已成功取消则幂等返回；取消失败绝不静默吞错或伪造已取消。
   */
  function requestBackendCancel(
    targetRequestId: string,
    transport: AiGenerationTransport | null,
    meta?: {
      operationId?: string | null;
      repoId?: string | null;
      windowId?: string;
      reason?: AiStreamCancelReason | null;
      onCancelError?: AiCancelErrorCallback | null;
    },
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

    if (succeededCancelRequestIds.has(trimmedId)) {
      const existing = cancelStatuses.get(trimmedId);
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

    const alreadyTerminal = requestTerminals.get(trimmedId);
    if (alreadyTerminal !== undefined) {
      const existing = cancelStatuses.get(trimmedId);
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

    const inFlight = inFlightBackendCancelPromises.get(trimmedId);
    if (inFlight !== undefined) {
      return inFlight;
    }

    const prevStatus = cancelStatuses.get(trimmedId);
    const prevLifecycle = cancelLifecycles.get(trimmedId);
    const nextAttempts = (prevStatus?.attempts ?? 0) + 1;
    const boundOperationId =
      meta?.operationId ?? prevStatus?.operationId ?? prevLifecycle?.operationId ?? null;
    const boundRepoId =
      meta?.repoId ?? prevStatus?.repoId ?? prevLifecycle?.repoId ?? repoId;
    const boundWindowId =
      meta?.windowId ?? prevStatus?.windowId ?? prevLifecycle?.windowId ?? windowId;
    const boundReason = meta?.reason ?? prevLifecycle?.reason ?? 'user_cancel';
    const errorCallback = meta?.onCancelError ?? onCancelErrorStream ?? defaultOnCancelError;

    const inFlightRecord: AiCancelStatusRecord = {
      requestId: trimmedId,
      operationId: boundOperationId,
      repoId: boundRepoId,
      windowId: boundWindowId,
      status: 'in_flight',
      attempts: nextAttempts,
      error: null,
    };
    setBoundedMapEntry(
      cancelStatuses,
      trimmedId,
      inFlightRecord,
      maxRequestHistory,
      activeStream?.requestId ?? null,
    );
    lastCancelRecord = inFlightRecord;
    updateCancelLifecycle({
      requestId: trimmedId,
      operationId: boundOperationId,
      repoId: boundRepoId,
      windowId: boundWindowId,
      phase: 'cancelling',
      reason: boundReason,
      localDiscarded: true,
      backendConfirmed: false,
      cancelledBeforeInvoke: false,
      dispatchState: requestDispatchStates.get(trimmedId) ?? 'in_flight',
      attempts: nextAttempts,
      error: null,
    });

    const handleCancelSucceeded = (): AiCancelRetryResult => {
      const existingTerminal = requestTerminals.get(trimmedId);
      if (existingTerminal !== undefined && existingTerminal.terminal !== 'cancelled') {
        releaseTrackedSession(trimmedId, true);
        failedCancelTransports.delete(trimmedId);
        refreshRemainingCancelError(trimmedId);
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

      const settledSession = releaseTrackedSession(trimmedId, true);
      if (activeTransportRequestId === trimmedId) {
        activeTransportInFlight = false;
        activeTransport = null;
        activeTransportRequestId = null;
      }

      addBoundedSetEntry(
        succeededCancelRequestIds,
        trimmedId,
        maxRequestHistory,
        activeStream?.requestId ?? null,
      );
      failedCancelTransports.delete(trimmedId);
      const okRecord: AiCancelStatusRecord = {
        requestId: trimmedId,
        operationId: boundOperationId,
        repoId: boundRepoId,
        windowId: boundWindowId,
        status: 'succeeded',
        attempts: nextAttempts,
        error: null,
      };
      setBoundedMapEntry(
        cancelStatuses,
        trimmedId,
        okRecord,
        maxRequestHistory,
        activeStream?.requestId ?? null,
      );
      lastCancelRecord = okRecord;
      if (settledSession !== null) {
        recordRequestTerminal(
          settledSession.identity,
          'cancelled',
          boundReason,
          null,
          settledSession.lastSeq,
          true,
        );
      }
      updateCancelLifecycle(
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
      refreshRemainingCancelError(trimmedId);
      notifyAiLifecycleListeners();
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
      // 10I P0-09 竞态闭环：若取消 IPC 返回失败前，开放 Channel 已收到后端真实终态（Completed/Failed/Cancelled），
      // 则该请求已经按真实终态收口，严禁覆盖为 cancel_failed 导致陈旧重试错误滞留。
      const existingTerminal = requestTerminals.get(trimmedId);
      if (existingTerminal !== undefined) {
        releaseTrackedSession(trimmedId, true);
        failedCancelTransports.delete(trimmedId);
        const resolvedRecord: AiCancelStatusRecord = {
          requestId: trimmedId,
          operationId: boundOperationId ?? existingTerminal.operationId,
          repoId: boundRepoId,
          windowId: boundWindowId,
          status: 'succeeded',
          attempts: nextAttempts,
          error: null,
        };
        setBoundedMapEntry(
          cancelStatuses,
          trimmedId,
          resolvedRecord,
          maxRequestHistory,
          activeStream?.requestId ?? null,
        );
        lastCancelRecord = resolvedRecord;
        refreshRemainingCancelError(trimmedId);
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
      setBoundedMapEntry(
        failedCancelTransports,
        trimmedId,
        transport,
        maxRequestHistory,
        activeStream?.requestId ?? null,
      );
      const failRecord: AiCancelStatusRecord = {
        requestId: trimmedId,
        operationId: boundOperationId,
        repoId: boundRepoId,
        windowId: boundWindowId,
        status: 'failed',
        attempts: nextAttempts,
        error: sanitizedErr,
      };
      setBoundedMapEntry(
        cancelStatuses,
        trimmedId,
        failRecord,
        maxRequestHistory,
        activeStream?.requestId ?? null,
      );
      lastCancelRecord = failRecord;
      lastCancelError = sanitizedErr;
      lastCancelErrorRequestId = trimmedId;
      updateCancelLifecycle({
        requestId: trimmedId,
        operationId: boundOperationId,
        repoId: boundRepoId,
        windowId: boundWindowId,
        phase: 'cancel_failed',
        reason: boundReason,
        localDiscarded: true,
        backendConfirmed: false,
        cancelledBeforeInvoke: false,
        dispatchState: requestDispatchStates.get(trimmedId) ?? 'in_flight',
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
        dispatchState: requestDispatchStates.get(trimmedId) ?? 'in_flight',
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

    inFlightBackendCancelPromises.set(trimmedId, cancelPromise);
    void cancelPromise.finally(() => {
      if (inFlightBackendCancelPromises.get(trimmedId) === cancelPromise) {
        inFlightBackendCancelPromises.delete(trimmedId);
      }
    });

    return cancelPromise;
  }

  /** 按字段恢复未手改的原稿（P0-07：手改字段始终保留，未手改字段完整恢复用户原稿） */
  function restorePreGenerationDraftFields(options?: { forceUneditedOnly?: boolean }): void {
    const snapshot = preGenerationDraft;
    preGenerationDraft = null;
    const hadDirectApplied = directAppliedFields;
    directAppliedFields = { subject: false, body: false };
    if (snapshot === null) {
      return;
    }

    const restoreSubject =
      !manuallyEditedFields.subject &&
      (options?.forceUneditedOnly === true
        ? hadDirectApplied.subject || subject !== snapshot.subject
        : draftRevision === snapshot.draftRevision);
    const restoreBody =
      !manuallyEditedFields.body &&
      (options?.forceUneditedOnly === true
        ? hadDirectApplied.body || body !== snapshot.body
        : draftRevision === snapshot.draftRevision);

    let changed = false;
    if (restoreSubject && subject !== snapshot.subject) {
      subject = snapshot.subject;
      changed = true;
    }
    if (restoreBody && body !== snapshot.body) {
      body = snapshot.body;
      changed = true;
    }
    if (changed) {
      persistCurrentSlot();
    }
  }

  /**
   * 判定指定请求是否已进入取消失败/取消在途/取消已确认或已终态，从而禁止非显式重试路径静默重发底层取消：
   * 显式重试仅经 `retryCancelAiGeneration` 或 `stopAiGeneration(reason, { retryFailed: true })` 触发。
   */
  function shouldSkipImplicitBackendCancel(targetRequestId: string): boolean {
    if (
      succeededCancelRequestIds.has(targetRequestId) ||
      inFlightBackendCancelPromises.has(targetRequestId) ||
      requestTerminals.has(targetRequestId)
    ) {
      return true;
    }
    return cancelStatuses.has(targetRequestId);
  }

  /**
   * 中止当前进行中的 AI 流（10I P0-09 取消竞态闭环）：
   * - `uninvoked`（尚未发出底层 invoke）：直接本地收口为已取消终态、释放 Channel 且绝不无谓调用后端取消，立即通知 Activity 收口；
   * - `in_flight`（已发出底层 invoke）：仅置 `discardPreview = true` 停止更新草稿与预览，保持 Channel 开放直至收到真实终态帧或后端 `ai_cancel_generation` 确认取消；
   * - 无传输层的纯本地流会话：本地废弃并保留原草稿。
   */
  function terminateActiveStream(reason: AiStreamCancelReason): void {
    const prevIdentity = activeStream;
    const cancelCb = onCancelStream;
    const cancelErrCb = onCancelErrorStream;
    const finalizeCb = activeFinalizeCallback;
    const channelToCancel = activeChannel;
    const transportForCancel = activeTransport;
    const prevWindowId = activeStreamWindowId;
    const wasStreaming = streamPhase === 'streaming' && !terminalSeen;
    const trackedSession =
      prevIdentity !== null ? (trackedSessions.get(prevIdentity.requestId) ?? null) : null;
    const wasTransportInFlight =
      trackedSession !== null
        ? trackedSession.dispatchState === 'in_flight'
        : activeTransportInFlight;

    onCancelStream = null;
    onCancelErrorStream = null;
    activeFinalizeCallback = null;
    activeStreamSessionGen = 0;

    if (wasStreaming) {
      if (reason === 'manual_edit') {
        // P0-07：单字段手改时保留手改字段，并立即恢复另一未被手改字段的原稿
        restorePreGenerationDraftFields({ forceUneditedOnly: true });
      } else if (reason === 'adopted' || reason === 'committed') {
        preGenerationDraft = null;
        directAppliedFields = { subject: false, body: false };
      } else {
        restorePreGenerationDraftFields();
      }

      streamPhase = 'cancelled';
      terminalSeen = true;
      discardPreview = true;
      previewInvalidated = true;
      previewInvalidReason = reason;
      streamProgressMessage = null;
      if (reason === 'manual_edit') {
        cancelledByManualEdit = true;
      }

      // 分支 A：已由 startAiGeneration 创建但尚未发出底层 invoke（uninvoked）-> 直接本地收口，不发后端取消
      if (trackedSession !== null && trackedSession.dispatchState === 'uninvoked') {
        clearSessionTerminalGraceTimer(trackedSession);
        trackedSession.discardPreview = true;
        trackedSession.cancelReason = reason;
        trackedSession.dispatchState = 'terminal';
        setRequestDispatchState(trackedSession.identity.requestId, 'terminal');
        trackedSessions.delete(trackedSession.identity.requestId);
        if (activeSession === trackedSession) {
          activeSession = null;
        }
        const uninvokedCh = trackedSession.channel ?? channelToCancel;
        trackedSession.channel = null;
        activeChannel = null;
        activeTransport = null;
        activeTransportRequestId = null;
        activeTransportInFlight = false;
        if (uninvokedCh !== null && !uninvokedCh.isCancelled) {
          uninvokedCh.cancel();
        }

        recordRequestTerminal(
          trackedSession.identity,
          'cancelled',
          reason,
          null,
          trackedSession.lastSeq,
          true,
        );
        updateCancelLifecycle(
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
        notifyAiLifecycleListeners();
        trackedSession.finalizeDone('cancelled', reason, null);
        if (cancelCb !== null) {
          void cancelCb(trackedSession.identity, reason);
        }
        return;
      }

      // 分支 B：底层 invoke 已发出（in_flight）-> 立即清理终态宽限定时器并停止更新草稿/预览，保持 Channel 开放等待后端真实终态或取消确认
      if (trackedSession !== null && trackedSession.dispatchState === 'in_flight') {
        clearSessionTerminalGraceTimer(trackedSession);
        trackedSession.discardPreview = true;
        trackedSession.cancelReason = reason;
        activeChannel = null;
        activeSession = null;

        updateCancelLifecycle({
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
      activeChannel = null;
      activeTransport = null;
      activeTransportRequestId = null;
      activeTransportInFlight = false;
      activeSession = null;
      if (channelToCancel !== null && !channelToCancel.isCancelled) {
        channelToCancel.cancel();
      }

      if (prevIdentity !== null) {
        setRequestDispatchState(prevIdentity.requestId, 'terminal');
        recordRequestTerminal(prevIdentity, 'cancelled', reason, null, lastSeq, true);
        updateCancelLifecycle(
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
        notifyAiLifecycleListeners();
      }

      finalizeCb?.('cancelled', reason, null);

      if (prevIdentity !== null && cancelCb !== null) {
        void cancelCb(prevIdentity, reason);
      }
    } else if (wasTransportInFlight && prevIdentity !== null) {
      // 末帧竞争保护：若本地已标终态但底层仍在途且此前未发起过底层取消，则发起一次清理；
      // 若此前取消已失败/在途/确认，严禁隐式自动重发，仅允许显式 retryFailed / retryCancelAiGeneration 重试。
      if (trackedSession !== null) {
        clearSessionTerminalGraceTimer(trackedSession);
        trackedSession.discardPreview = true;
        trackedSession.cancelReason = reason;
      }
      if (!shouldSkipImplicitBackendCancel(prevIdentity.requestId)) {
        void requestBackendCancel(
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
      activeChannel = null;
      activeTransport = null;
      activeTransportRequestId = null;
      activeTransportInFlight = false;
      activeSession = null;
      if (channelToCancel !== null && !channelToCancel.isCancelled) {
        channelToCancel.cancel();
      }
    }
  }

  /** 将已存在的 AI 预览标记为失效（禁止后续采纳，不修改用户草稿） */
  function invalidateExistingPreview(reason: AiStreamCancelReason): void {
    if (streamPhase === 'streaming') {
      terminateActiveStream(reason);
      return;
    }
    if (activeStream !== null || streamPhase !== 'idle' || streamBuffer.length > 0) {
      const tracked =
        activeStream !== null ? (trackedSessions.get(activeStream.requestId) ?? null) : null;
      if (tracked !== null && tracked.dispatchState === 'in_flight') {
        clearSessionTerminalGraceTimer(tracked);
        tracked.discardPreview = true;
        tracked.cancelReason = reason;
        if (!shouldSkipImplicitBackendCancel(activeStream!.requestId)) {
          void requestBackendCancel(activeStream!.requestId, tracked.transport, {
            operationId: activeStream!.operationId,
            repoId: activeStream!.repoId,
            windowId: activeStreamWindowId,
            reason,
            onCancelError: onCancelErrorStream ?? tracked.onCancelError,
          });
        }
      } else if (activeTransportInFlight && activeStream !== null) {
        if (!shouldSkipImplicitBackendCancel(activeStream.requestId)) {
          void requestBackendCancel(activeStream.requestId, activeTransport, {
            operationId: activeStream.operationId,
            repoId: activeStream.repoId,
            windowId: activeStreamWindowId,
            reason,
            onCancelError: onCancelErrorStream,
          });
        }
        activeTransportInFlight = false;
        activeTransport = null;
        activeTransportRequestId = null;
      }
      if (activeChannel !== null && !activeChannel.isDisposed) {
        const keepOpenForTracked =
          tracked !== null &&
          tracked.dispatchState === 'in_flight' &&
          tracked.channel === activeChannel;
        if (!keepOpenForTracked) {
          activeChannel.dispose();
        }
        activeChannel = null;
      }
      terminalSeen = true;
      activeStreamSessionGen = 0;
      previewInvalidated = true;
      previewInvalidReason = reason;
      streamProgressMessage = null;
      onCancelStream = null;
      onCancelErrorStream = null;
      activeFinalizeCallback = null;
    }
  }

  /** 清空全部 AI 流式预览状态（不触碰用户草稿；不提前关闭仍在等待后端真实终态帧的 in_flight 取消 Channel） */
  function clearPreviewState(): void {
    if (activeChannel !== null && !activeChannel.isDisposed) {
      const keepOpenForTracked =
        activeStream !== null &&
        trackedSessions.get(activeStream.requestId)?.dispatchState === 'in_flight' &&
        trackedSessions.get(activeStream.requestId)?.channel === activeChannel;
      if (!keepOpenForTracked) {
        activeChannel.dispose();
      }
    }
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
    activeStreamAmend = amend;
    activeStreamCommitMode = amend ? 'amend' : 'normal';
    activeStreamBaseOid = null;
    activeStreamHasBaseOid = false;
    activeStreamHeadOid = null;
    activeStreamHasHeadOid = false;
    activeStreamWindowId = windowId;
    preGenerationDraft = null;
    manuallyEditedFields = { subject: false, body: false };
    directAppliedFields = { subject: false, body: false };
    activeApplyMode = 'preview';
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

  /** 更新提交标题（完整保留原文绝不截断，递增草稿修订号；按字段独立记录 Amend 标题修改，R1-P1-02） */
  function setSubject(value: string): void {
    subject = value;
    draftRevision += 1;
    if (amend) {
      amendDraftModifiedFields = { ...amendDraftModifiedFields, subject: true };
    }
    manuallyEditedFields = { ...manuallyEditedFields, subject: true };
    if (streamPhase === 'streaming') {
      terminateActiveStream('manual_edit');
    } else {
      preGenerationDraft = null;
      directAppliedFields = { subject: false, body: false };
      if (activeStream !== null || streamPhase === 'completed') {
        invalidateExistingPreview('manual_edit');
      }
    }
    persistCurrentSlot();
  }

  /** 更新提交正文（完整保留原文绝不截断，递增草稿修订号；按字段独立记录 Amend 正文修改，R1-P1-02） */
  function setBody(value: string): void {
    body = value;
    draftRevision += 1;
    if (amend) {
      amendDraftModifiedFields = { ...amendDraftModifiedFields, body: true };
    }
    manuallyEditedFields = { ...manuallyEditedFields, body: true };
    if (streamPhase === 'streaming') {
      terminateActiveStream('manual_edit');
    } else {
      preGenerationDraft = null;
      directAppliedFields = { subject: false, body: false };
      if (activeStream !== null || streamPhase === 'completed') {
        invalidateExistingPreview('manual_edit');
      }
    }
    persistCurrentSlot();
  }

  /** 原子更新标题与/或正文（绝不截断，按字段记录手改并在单字段编辑时保留另一未手改字段原稿，R1-P1-02） */
  function updateDraft(patch: DraftUpdatePatch): void {
    if (patch.subject === undefined && patch.body === undefined) {
      return;
    }
    const nextEdited: AiManuallyEditedFields = { ...manuallyEditedFields };
    if (patch.subject !== undefined) {
      subject = patch.subject;
      nextEdited.subject = true;
    }
    if (patch.body !== undefined) {
      body = patch.body;
      nextEdited.body = true;
    }
    manuallyEditedFields = nextEdited;
    draftRevision += 1;
    if (amend) {
      amendDraftModifiedFields = {
        subject: amendDraftModifiedFields.subject || patch.subject !== undefined,
        body: amendDraftModifiedFields.body || patch.body !== undefined,
      };
    }
    if (streamPhase === 'streaming') {
      terminateActiveStream('manual_edit');
    } else {
      preGenerationDraft = null;
      directAppliedFields = { subject: false, body: false };
      if (activeStream !== null || streamPhase === 'completed') {
        invalidateExistingPreview('manual_edit');
      }
    }
    persistCurrentSlot();
  }

  /** 切换 `--no-verify` 跳过客户端可跳过钩子标志（按仓库槽独立隔离） */
  function setNoVerify(value: boolean): void {
    noVerify = value;
    persistCurrentSlot();
  }

  /** 解析当前可用的 Amend 基准加载器（未注入且非 Tauri/IPC 适配器环境时返回 null，保持既有无头单测零回归） */
  function resolveAmendBaselineLoader(
    override?: AmendBaselineLoader,
  ): AmendBaselineLoader | null {
    return (
      override ??
      defaultAmendBaselineLoader ??
      (isTauriRuntime() || getIpcTransportAdapter() !== null
        ? invokeRepoGetAmendBaseline
        : null)
    );
  }

  /** 清除最近一次 Amend 基准加载错误提示 */
  function clearAmendBaselineError(): void {
    amendBaselineError = null;
    persistCurrentSlot();
  }

  /** 从普通原稿备份恢复草稿并退出 Amend 模式（加载失败回滚时保留用户在加载期间的新编辑，R1-P1-02） */
  function restorePreAmendDraftAndResetFields(options?: {
    preserveBaseline?: AmendBaselineState | null;
    preserveError?: AppError | null;
    preserveEditedDuringLoad?: boolean;
  }): void {
    const backup = preAmendDraft;
    const prevModified: AmendDraftModifiedFields = { ...amendDraftModifiedFields };
    amend = false;
    amendBaselineLoading = false;
    amendBaselineApplied = false;
    amendDraftModifiedFields = { subject: false, body: false };
    amendTargetConfirmationRequired = false;
    amendDriftedFromHeadOid = null;
    preAmendDraft = null;
    amendBaseline = options?.preserveBaseline ?? null;
    amendBaselineError = options?.preserveError ?? null;

    if (backup !== null) {
      const nextSubject =
        options?.preserveEditedDuringLoad === true && prevModified.subject
          ? subject
          : backup.subject;
      const nextBody =
        options?.preserveEditedDuringLoad === true && prevModified.body
          ? body
          : backup.body;
      const changed = subject !== nextSubject || body !== nextBody;
      subject = nextSubject;
      body = nextBody;
      if (changed) {
        draftRevision += 1;
      }
    }
    persistCurrentSlot();
  }

  /** 将前端已知的自定义跟踪引用映射已推送判定合并到后端返回的 AmendBaselineState（R1-P2-05） */
  function reconcileBaselineWithKnownRefs(
    derived: AmendBaselineState,
    targetRepoId: string,
  ): AmendBaselineState {
    if (latestRepoRefs === null || latestRepoRefs.repoId !== targetRepoId) {
      return derived;
    }
    const refsEval = evaluateAmendPushedRiskFromRefs(
      latestRepoRefs,
      derived.headOid,
    );
    if (refsEval.determined && refsEval.usedCustomTrackingRef) {
      return applyPushedRiskToAmendBaseline(
        derived,
        refsEval.isPushedToUpstream,
        refsEval.upstreamRef,
      );
    }
    return derived;
  }

  /**
   * 异步拉取当前仓库的 Amend 基准信息（带单调请求序号、切仓代际及 `(repoId, headOid)` 三重竞态保护）：
   * - 迟到响应在取消 Amend、切换仓库、HEAD 漂移或被更新请求取代后一律静默丢弃（`stale: true`）；
   * - 成功且 `hasHead && canAmend` 时，按字段独立判断（R1-P1-02）：仅对加载期间未被用户手改的字段执行回填，杜绝单字段编辑时把旧普通草稿的另一字段混入 Amend；
   * - 若处于 HEAD 漂移后的目标重新加载（`preserveUserDraft: true`），保留用户已有编辑且保持 `amendTargetConfirmationRequired = true` 直至用户显式确认目标（R1-P1-01）；
   * - 遇到 Unborn HEAD、`!canAmend` 或 IPC 失败时，退出 Amend 并保留用户在加载期间的新编辑，同时保留脱敏错误供 UI 提示。
   */
  async function fetchAndApplyAmendBaseline(
    loader: AmendBaselineLoader,
    targetRepoId: string,
    revertOnFailure: boolean,
    fetchOptions?: {
      preserveUserDraft?: boolean;
      keepConfirmationRequired?: boolean;
    },
  ): Promise<AmendToggleResult> {
    const capturedReqSeq = (amendBaselineRequestSeq += 1);
    amendRiskReverifySeq += 1;
    const capturedRepoGen = repoSwitchGeneration;
    const capturedHasHeadOid = hasKnownHeadOid;
    const capturedHeadOid = knownHeadOid;

    amendBaselineAttempted = true;
    lastAmendBaselineLoaders.set(targetRepoId, loader);
    amendBaselineLoading = true;
    amendBaselineError = null;
    persistCurrentSlot();

    try {
      const response = await loader({ repoId: targetRepoId });

      // 三重竞态护栏：序号、切仓/仓库归属、仍处于 Amend 模式，以及响应归属与 HEAD OID 一致性
      if (
        disposed ||
        capturedReqSeq !== amendBaselineRequestSeq ||
        capturedRepoGen !== repoSwitchGeneration ||
        repoId !== targetRepoId ||
        !amend
      ) {
        return {
          ok: false,
          amend,
          stale: true,
          baseline: null,
          error: null,
        };
      }

      const normalizedRespHead = normalizeOid(response.headOid);
      if (
        response.repoId !== targetRepoId ||
        (capturedHasHeadOid &&
          capturedHeadOid !== null &&
          normalizedRespHead !== capturedHeadOid) ||
        (hasKnownHeadOid &&
          knownHeadOid !== null &&
          normalizedRespHead !== knownHeadOid)
      ) {
        amendBaselineLoading = false;
        return {
          ok: false,
          amend,
          stale: true,
          baseline: null,
          error: null,
        };
      }

      const derived = reconcileBaselineWithKnownRefs(
        deriveAmendBaselineState(response),
        targetRepoId,
      );
      amendBaselineLoading = false;

      // 同步基线中确认的 HEAD OID 与暂存版本（仅在当前尚未记录或版本前进时更新）
      if (normalizedRespHead !== null && !hasKnownHeadOid) {
        knownHeadOid = normalizedRespHead;
        hasKnownHeadOid = true;
      }
      if (knownHeadKind === null && derived.hasHead) {
        knownHeadKind = 'Normal';
      }

      if (!derived.hasHead || !derived.canAmend) {
        const unavailableReason =
          getAmendUnavailableReason({
            hasRepo: true,
            headKind: knownHeadKind,
            operationKind: knownOperationKind,
            conflictCount: knownConflictCount,
            baseline: derived,
          }) ?? '当前仓库状态不允许执行 Amend';
        const unavailableErr: AppError = {
          code: knownConflictCount > 0 ? 'RepoConflict' : 'InvalidInput',
          message: unavailableReason,
          retryable: false,
          details: {
            reason: 'amend_not_allowed',
            headOid: derived.headOid,
            canAmendMessageOnly: derived.canAmendMessageOnly,
          },
        };
        if (revertOnFailure) {
          restorePreAmendDraftAndResetFields({
            preserveBaseline: derived,
            preserveError: unavailableErr,
            preserveEditedDuringLoad: true,
          });
        } else {
          amendBaseline = derived;
          amendBaselineError = unavailableErr;
          persistCurrentSlot();
        }
        return {
          ok: false,
          amend,
          stale: false,
          baseline: derived,
          error: unavailableErr,
        };
      }

      amendBaseline = derived;
      amendBaselineError = null;

      // 仅在非漂移保稿重载时执行按字段独立回填，杜绝单字段编辑导致旧普通草稿另一字段混入 Amend（R1-P1-02）
      if (fetchOptions?.preserveUserDraft !== true) {
        const nextSubject = amendDraftModifiedFields.subject
          ? subject
          : derived.headSubject;
        const nextBody = amendDraftModifiedFields.body
          ? body
          : derived.headBody;
        const changed = subject !== nextSubject || body !== nextBody;
        subject = nextSubject;
        body = nextBody;
        amendBaselineApplied = true;
        if (changed) {
          draftRevision += 1;
        }
      }

      if (fetchOptions?.keepConfirmationRequired === true) {
        amendTargetConfirmationRequired = true;
      }

      persistCurrentSlot();
      return {
        ok: true,
        amend: true,
        stale: false,
        baseline: derived,
        error: null,
      };
    } catch (err) {
      if (
        disposed ||
        capturedReqSeq !== amendBaselineRequestSeq ||
        capturedRepoGen !== repoSwitchGeneration ||
        repoId !== targetRepoId ||
        !amend
      ) {
        return {
          ok: false,
          amend,
          stale: true,
          baseline: null,
          error: null,
        };
      }

      const normalizedErr = normalizeAndSanitizeError(err);
      amendBaselineLoading = false;

      // 识别后端返回的 Unborn HEAD 不可 Amend 错误，同步标记 knownHeadKind 以便 UI 持久禁用并展示原因
      if (
        normalizedErr.code === 'InvalidInput' &&
        /unborn/i.test(normalizedErr.message)
      ) {
        knownHeadKind = 'Unborn';
      }

      if (revertOnFailure) {
        restorePreAmendDraftAndResetFields({
          preserveBaseline: null,
          preserveError: normalizedErr,
          preserveEditedDuringLoad: true,
        });
      } else {
        amendBaselineError = normalizedErr;
        persistCurrentSlot();
      }

      return {
        ok: false,
        amend,
        stale: false,
        baseline: null,
        error: normalizedErr,
      };
    }
  }

  /**
   * 仅重新核实当前 Amend 基准的远端已推送风险与可 Amend 状态（R1-P2-05）：
   * - 不触碰用户草稿、不改变 `amendTargetConfirmationRequired`、不闪烁 `amendBaselineLoading`；
   * - 仅在 HEAD OID 仍与预期完全一致时增量更新风险字段，并在存在自定义跟踪引用映射时保留前端精确判定。
   */
  async function reverifyAmendBaselineRiskInBackground(
    loader: AmendBaselineLoader,
    targetRepoId: string,
    expectedHeadOid: string,
  ): Promise<AmendToggleResult | null> {
    const capturedRiskSeq = (amendRiskReverifySeq += 1);
    const capturedRepoGen = repoSwitchGeneration;
    lastAmendBaselineLoaders.set(targetRepoId, loader);

    try {
      const response = await loader({ repoId: targetRepoId });
      if (
        disposed ||
        capturedRiskSeq !== amendRiskReverifySeq ||
        capturedRepoGen !== repoSwitchGeneration ||
        repoId !== targetRepoId ||
        !amend ||
        amendBaseline === null
      ) {
        return {
          ok: false,
          amend,
          stale: true,
          baseline: null,
          error: null,
        };
      }

      const normalizedRespHead = normalizeOid(response.headOid);
      if (
        response.repoId !== targetRepoId ||
        normalizedRespHead !== expectedHeadOid ||
        amendBaseline.headOid !== expectedHeadOid ||
        (hasKnownHeadOid && knownHeadOid !== null && knownHeadOid !== expectedHeadOid)
      ) {
        return {
          ok: false,
          amend,
          stale: true,
          baseline: null,
          error: null,
        };
      }

      const derived = reconcileBaselineWithKnownRefs(
        deriveAmendBaselineState(response),
        targetRepoId,
      );
      amendBaseline = {
        ...amendBaseline,
        stateVersion: derived.stateVersion,
        indexVersion: derived.indexVersion,
        canAmend: derived.canAmend,
        canAmendMessageOnly: derived.canAmendMessageOnly,
        allowMessageOnlyAmend: derived.allowMessageOnlyAmend,
        isPushedToUpstream: derived.isPushedToUpstream,
        upstreamRef: derived.upstreamRef,
        warningMessage: derived.warningMessage,
      };
      persistCurrentSlot();
      return {
        ok: true,
        amend: true,
        stale: false,
        baseline: amendBaseline,
        error: null,
      };
    } catch {
      return null;
    }
  }

  /**
   * 统一处理当前仓库 HEAD 发生漂移时的 Amend 基准失效、保稿、目标确认门控与自动重载（R1-P1-01）：
   * - 立即作废一切旧 HEAD 的在途基准请求与风险核实请求；
   * - 保留用户已编辑草稿与 `preAmendDraft`，但置位 `amendTargetConfirmationRequired = true` 阻断提交与 AI 生成；
   * - 如有可用基准加载器，自动后台拉取新 HEAD 基准供用户确认（不覆写用户手改内容）。
   */
  function handleAmendHeadDrift(
    prevHeadOid: string | null,
    nextHeadOid: string | null,
  ): void {
    amendBaselineRequestSeq += 1;
    amendRiskReverifySeq += 1;
    amendBaselineLoading = false;

    if (nextHeadOid === null && knownHeadKind === 'Unborn' && amend) {
      restorePreAmendDraftAndResetFields({
        preserveBaseline: null,
        preserveError: null,
      });
      return;
    }

    if (amend) {
      if (amendDriftedFromHeadOid === null) {
        amendDriftedFromHeadOid = amendBaseline?.headOid ?? prevHeadOid;
      }
      amendBaseline = null;
      amendBaselineApplied = false;
      amendBaselineError = null;
      amendTargetConfirmationRequired = true;
      persistCurrentSlot();

      if (nextHeadOid !== null && repoId !== null && repoId.trim().length > 0) {
        const reloadLoader =
          lastAmendBaselineLoaders.get(repoId) ?? resolveAmendBaselineLoader();
        if (reloadLoader !== null) {
          void fetchAndApplyAmendBaseline(reloadLoader, repoId, false, {
            preserveUserDraft: true,
            keepConfirmationRequired: true,
          });
        }
      }
      return;
    }

    if (amendBaseline !== null && amendBaseline.headOid !== nextHeadOid) {
      amendBaseline = null;
      amendBaselineApplied = false;
    }
  }

  /**
   * 用户在 HEAD 发生漂移并重新加载新 HEAD 基准后显式确认以新 HEAD 作为 Amend 目标（R1-P1-01）：
   * - 仅当新 HEAD 基准已加载完成且与当前仓库、当前 HEAD OID 完全匹配且允许 Amend 时返回 `true`；
   * - 默认保留用户已编辑草稿，传 `applyBaselineMessage: true` 时改用新 HEAD 的原始提交说明。
   */
  function confirmAmendTarget(options?: ConfirmAmendTargetOptions): boolean {
    if (
      disposed ||
      !amend ||
      amendBaselineLoading ||
      amendBaseline === null ||
      repoId === null ||
      amendBaseline.repoId !== repoId ||
      !amendBaseline.hasHead ||
      !amendBaseline.canAmend
    ) {
      return false;
    }
    if (
      hasKnownHeadOid &&
      (knownHeadOid === null || amendBaseline.headOid !== knownHeadOid)
    ) {
      return false;
    }

    if (options?.applyBaselineMessage === true) {
      const changed =
        subject !== amendBaseline.headSubject || body !== amendBaseline.headBody;
      subject = amendBaseline.headSubject;
      body = amendBaseline.headBody;
      amendDraftModifiedFields = { subject: false, body: false };
      amendBaselineApplied = true;
      if (changed) {
        draftRevision += 1;
      }
    }

    amendTargetConfirmationRequired = false;
    amendDriftedFromHeadOid = null;
    amendBaselineError = null;
    persistCurrentSlot();
    return true;
  }

  /**
   * 切换 `--amend` 提交模式（按仓库槽独立隔离，支持可逆原稿恢复、AI 竞态中止与异步加载 AmendBaseline）：
   * - 勾选 Amend（`true`）：
   *   1) 若已知仓库不可 Amend（如 Unborn HEAD / 冲突 / 进行中操作），拒绝开启并记录明确原因；
   *   2) 立即中止在途 AI 流并作废旧预览（`reason: 'amend_toggled'`），确保 direct 模式下先还原出真实用户原稿；
   *   3) 将普通模式原稿保存到当前仓库槽的可逆备份 `preAmendDraft`；
   *   4) 在有可用 `baselineLoader` 时异步调用 `repoGetAmendBaseline({ repoId })` 并按字段独立回填 `headSubject`/`headBody` 与 `amendBaseline`。
   * - 取消勾选 Amend（`false`）：
   *   1) 递增请求序号作废一切在途 `AmendBaseline` 响应；
   *   2) 立即中止在途 AI 流并作废旧预览（`reason: 'amend_toggled'`）；
   *   3) 从 `preAmendDraft` 无损恢复勾选 Amend 前保存的普通原稿，清空 Amend 基准与漂移确认提示。
   */
  function setAmend(
    value: boolean,
    options?: SetAmendOptions,
  ): Promise<AmendToggleResult> {
    if (disposed) {
      return Promise.resolve({
        ok: false,
        amend,
        stale: false,
        baseline: amendBaseline,
        error: {
          code: 'InvalidInput',
          message: '当前草稿状态库已销毁，无法切换 Amend 模式。',
          retryable: false,
          details: null,
        },
      });
    }

    if (value) {
      // 同步前置门控：已知未开仓、Unborn HEAD、存在未解决冲突或进行中操作时直接拒绝开启并提示原因
      const preReason = getAmendUnavailableReason({
        hasRepo: repoId !== null,
        headKind: knownHeadKind,
        operationKind: knownOperationKind,
        conflictCount: knownConflictCount,
      });
      if (preReason !== null) {
        const blockedErr: AppError = {
          code: knownConflictCount > 0 ? 'RepoConflict' : 'InvalidInput',
          message: preReason,
          retryable: false,
          details: {
            reason: 'amend_unavailable',
            headKind: knownHeadKind,
            operationKind: knownOperationKind,
            conflictCount: knownConflictCount,
          },
        };
        amendBaselineError = blockedErr;
        persistCurrentSlot();
        return Promise.resolve({
          ok: false,
          amend: false,
          stale: false,
          baseline: amendBaseline,
          error: blockedErr,
        });
      }

      if (amend) {
        if (options?.forceReload === true) {
          return loadAmendBaseline(options.baselineLoader);
        }
        return Promise.resolve({
          ok: true,
          amend: true,
          stale: false,
          baseline: amendBaseline,
          error: amendBaselineError,
        });
      }

      // 先中止在途 AI 生成（direct 模式下会先恢复真实普通原稿），再捕获干净原稿备份并切换模式
      invalidateExistingPreview('amend_toggled');
      preAmendDraft = {
        subject,
        body,
      };
      amend = true;
      amendBaseline = null;
      amendBaselineError = null;
      amendBaselineApplied = false;
      amendDraftModifiedFields = { subject: false, body: false };
      amendTargetConfirmationRequired = false;
      amendDriftedFromHeadOid = null;
      persistCurrentSlot();

      const effectiveLoader = resolveAmendBaselineLoader(options?.baselineLoader);
      if (effectiveLoader === null || repoId === null || repoId.trim().length === 0) {
        return Promise.resolve({
          ok: true,
          amend: true,
          stale: false,
          baseline: amendBaseline,
          error: null,
        });
      }

      return fetchAndApplyAmendBaseline(effectiveLoader, repoId, true);
    }

    // 取消勾选 Amend：无论此前处于加载中还是已就绪，均立即作废在途基准请求与 AI 流并无损恢复原稿
    amendBaselineRequestSeq += 1;
    amendRiskReverifySeq += 1;
    if (
      !amend &&
      !amendBaselineLoading &&
      amendBaseline === null &&
      amendBaselineError === null &&
      !amendTargetConfirmationRequired
    ) {
      return Promise.resolve({
        ok: true,
        amend: false,
        stale: false,
        baseline: null,
        error: null,
      });
    }

    const wasAmend = amend;
    amend = false;
    amendBaselineLoading = false;
    if (wasAmend) {
      invalidateExistingPreview('amend_toggled');
    }
    restorePreAmendDraftAndResetFields({
      preserveBaseline: null,
      preserveError: null,
      preserveEditedDuringLoad: false,
    });

    return Promise.resolve({
      ok: true,
      amend: false,
      stale: false,
      baseline: null,
      error: null,
    });
  }

  /** 切换 Amend 勾选状态（等价于 `setAmend(!amend, options)`） */
  function toggleAmend(options?: SetAmendOptions): Promise<AmendToggleResult> {
    return setAmend(!amend, options);
  }

  /** 在已勾选 Amend 状态下显式加载或刷新 Amend 基准信息（漂移待确认期间保留用户已编辑草稿并继续要求确认） */
  function loadAmendBaseline(
    loaderOverride?: AmendBaselineLoader,
  ): Promise<AmendToggleResult> {
    if (disposed || !amend || repoId === null || repoId.trim().length === 0) {
      return Promise.resolve({
        ok: false,
        amend,
        stale: false,
        baseline: amendBaseline,
        error: null,
      });
    }
    const effectiveLoader = resolveAmendBaselineLoader(
      loaderOverride ?? lastAmendBaselineLoaders.get(repoId),
    );
    if (effectiveLoader === null) {
      return Promise.resolve({
        ok: false,
        amend: true,
        stale: false,
        baseline: amendBaseline,
        error: null,
      });
    }
    return fetchAndApplyAmendBaseline(effectiveLoader, repoId, false, {
      preserveUserDraft: amendTargetConfirmationRequired,
      keepConfirmationRequired: amendTargetConfirmationRequired,
    });
  }

  /**
   * 同步仓库引用树快照（R1-P2-05）：
   * - 若检测到 HEAD OID 漂移，立即走 `onHeadOidChanged` 触发 Amend 目标漂移保护；
   * - 若 HEAD OID 未变但远端引用、跟踪引用或领先/落后状态变化，即时依据 `refs`（含自定义跟踪引用映射）重新核实 `isPushedToUpstream` / `upstreamRef` / `warningMessage`，并在有可用加载器时后台重验。
   */
  function syncRepoRefs(
    refs: RefTreeSnapshot | null,
    options?: SyncRepoRefsOptions,
  ): Promise<AmendToggleResult | null> {
    if (disposed || refs === null || repoId === null || refs.repoId !== repoId) {
      return Promise.resolve(null);
    }

    const nextRefsHead = normalizeOid(refs.headOid);
    if (hasKnownHeadOid && nextRefsHead !== knownHeadOid) {
      latestRepoRefs = refs;
      lastSyncedRefsFingerprint = computeRepoRefsFingerprint(refs);
      onHeadOidChanged(nextRefsHead);
      return Promise.resolve(null);
    }

    const nextFingerprint = computeRepoRefsFingerprint(refs);
    const refsChanged = nextFingerprint !== lastSyncedRefsFingerprint;
    latestRepoRefs = refs;
    lastSyncedRefsFingerprint = nextFingerprint;

    if (!refsChanged && options?.forceReverify !== true) {
      persistCurrentSlot();
      return Promise.resolve(null);
    }

    if (!amend || amendBaseline === null || amendBaseline.repoId !== repoId) {
      persistCurrentSlot();
      return Promise.resolve(null);
    }

    const riskEval = evaluateAmendPushedRiskFromRefs(refs, amendBaseline.headOid);
    if (riskEval.determined) {
      amendBaseline = applyPushedRiskToAmendBaseline(
        amendBaseline,
        riskEval.isPushedToUpstream,
        riskEval.upstreamRef,
      );
      persistCurrentSlot();
      // 自定义跟踪引用映射（非 refs/remotes/）由前端 refs 权威判定，避免被仅认 refs/remotes/ 的后端覆盖回 false
      if (riskEval.usedCustomTrackingRef) {
        return Promise.resolve({
          ok: true,
          amend: true,
          stale: false,
          baseline: amendBaseline,
          error: null,
        });
      }
    } else {
      persistCurrentSlot();
    }

    const effectiveLoader = resolveAmendBaselineLoader(
      options?.baselineLoader ?? lastAmendBaselineLoaders.get(repoId),
    );
    if (effectiveLoader === null) {
      return Promise.resolve({
        ok: true,
        amend: true,
        stale: false,
        baseline: amendBaseline,
        error: null,
      });
    }

    return reverifyAmendBaselineRiskInBackground(
      effectiveLoader,
      repoId,
      amendBaseline.headOid,
    );
  }

  /** 显式重新核实当前 Amend 基准的远端已推送风险（HEAD OID 不变但外部发生 Push/Fetch/Upstream 变化时调用，R1-P2-05） */
  function reverifyAmendPushedRisk(
    options?: SyncRepoRefsOptions,
  ): Promise<AmendToggleResult | null> {
    if (
      disposed ||
      !amend ||
      amendBaseline === null ||
      repoId === null ||
      amendBaseline.repoId !== repoId
    ) {
      return Promise.resolve(null);
    }
    const effectiveLoader = resolveAmendBaselineLoader(
      options?.baselineLoader ?? lastAmendBaselineLoaders.get(repoId),
    );
    if (effectiveLoader === null) {
      return Promise.resolve({
        ok: true,
        amend: true,
        stale: false,
        baseline: amendBaseline,
        error: null,
      });
    }
    return reverifyAmendBaselineRiskInBackground(
      effectiveLoader,
      repoId,
      amendBaseline.headOid,
    );
  }

  /** 同步仓库快照的 HEAD 类型、进行中操作与冲突数（不触发切仓，供 Composer 与 syncRepoSnapshot 共用） */
  function syncRepoMetadata(snapshot: RepoSnapshot | null): void {
    if (snapshot === null || repoId !== snapshot.repoId) {
      return;
    }
    const prevHeadKind = knownHeadKind;
    const prevOpKind = knownOperationKind;
    const prevConflicts = knownConflictCount;

    knownHeadKind = snapshot.headKind;
    knownOperationKind = snapshot.operationKind;
    knownConflictCount = snapshot.conflictCount;

    // 若仓库变为 Unborn HEAD（无历史提交可修正），立即安全退出 Amend 并恢复原稿
    if (snapshot.headKind === 'Unborn' && amend) {
      amendBaselineRequestSeq += 1;
      invalidateExistingPreview('head_changed');
      restorePreAmendDraftAndResetFields({
        preserveBaseline: null,
        preserveError: null,
      });
      return;
    }

    // 若之前因 Unborn、冲突或进行中操作留下了不可 Amend 基准/错误，在阻断条件全部解除后自动清理以便重新勾选
    const isNowCleanForAmend =
      knownHeadKind !== 'Unborn' &&
      knownOperationKind === 'None' &&
      knownConflictCount === 0;
    const metadataChanged =
      prevHeadKind !== knownHeadKind ||
      prevOpKind !== knownOperationKind ||
      prevConflicts !== knownConflictCount;

    if (metadataChanged && !amend && isNowCleanForAmend) {
      if (amendBaseline !== null && !amendBaseline.canAmend) {
        amendBaseline = null;
      }
      if (amendBaselineError !== null) {
        amendBaselineError = null;
      }
    }

    if (metadataChanged) {
      persistCurrentSlot();
    }
  }

  /** 更新当前 Store 所属窗口标识；窗口归属变化时立即中止或作废在途 AI 请求（P1-16） */
  function setWindowId(nextWindowId: string): void {
    const trimmed = nextWindowId.trim();
    if (trimmed.length === 0 || trimmed === windowId) {
      return;
    }
    if (streamPhase === 'streaming') {
      terminateActiveStream('repo_switch');
    } else if (activeStream !== null || streamPhase !== 'idle') {
      invalidateExistingPreview('repo_switch');
    }
    windowId = trimmed;
  }

  /** 开启新的 AI 流式预览会话（不清空用户原草稿；递增本地会话代际并拒绝复用历史 requestId） */
  function beginAiStream(
    identity: AiStreamIdentity,
    onCancel?: AiStreamCancelCallback,
  ): boolean {
    if (
      disposed ||
      identity.requestId.trim().length === 0 ||
      identity.operationId.trim().length === 0 ||
      identity.repoId.trim().length === 0 ||
      !isFiniteNumber(identity.indexVersion) ||
      !isFiniteNumber(identity.draftRevision)
    ) {
      return false;
    }

    // 防止已注销/已取消的 requestId 被复用导致旧流迟到帧污染新会话
    if (seenRequestIds.has(identity.requestId)) {
      return false;
    }

    if (repoId !== null && repoId !== identity.repoId) {
      return false;
    }
    if (
      identity.windowId !== undefined &&
      identity.windowId.trim().length > 0 &&
      identity.windowId.trim() !== windowId
    ) {
      return false;
    }
    if (knownIndexVersion !== null && identity.indexVersion < knownIndexVersion) {
      return false;
    }
    if (identity.draftRevision !== draftRevision) {
      return false;
    }
    const currentMode: AiCommitMode = amend ? 'amend' : 'normal';
    if (identity.commitMode !== undefined && identity.commitMode !== currentMode) {
      return false;
    }

    const normalizedIdentityBaseOid =
      identity.baseOid !== undefined ? normalizeOid(identity.baseOid) : undefined;
    if (
      normalizedIdentityBaseOid !== undefined &&
      !isBaseOidMatchingCurrentContext(normalizedIdentityBaseOid)
    ) {
      return false;
    }

    if (streamPhase === 'streaming') {
      terminateActiveStream('superseded');
    }

    if (repoId === null) {
      repoId = identity.repoId;
    }
    knownIndexVersion = identity.indexVersion;
    persistCurrentSlot();

    streamSessionGeneration += 1;
    activeStreamSessionGen = streamSessionGeneration;
    addBoundedSetEntry(
      seenRequestIds,
      identity.requestId,
      maxSeenRequestIds,
      identity.requestId,
    );

    // 精确保持 10D.2 identity 字段形状，仅当调用方传入可选字段时附带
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
      hasKnownHeadOid ||
      (amend && amendBaseline !== null && amendBaseline.hasHead);
    const resolvedBaseOid =
      normalizedIdentityBaseOid !== undefined
        ? normalizedIdentityBaseOid
        : resolveAiBaseOid();

    activeStream = boundIdentity;
    activeStreamAmend = amend;
    activeStreamCommitMode = identity.commitMode ?? currentMode;
    activeStreamBaseOid = resolvedBaseOid;
    activeStreamHasBaseOid = resolvedHasBaseOid;
    activeStreamHeadOid = hasKnownHeadOid ? knownHeadOid : null;
    activeStreamHasHeadOid = hasKnownHeadOid;
    activeStreamWindowId =
      identity.windowId && identity.windowId.trim().length > 0
        ? identity.windowId.trim()
        : windowId;
    activeRequest = {
      repoId: identity.repoId,
      requestId: identity.requestId,
      operationId: identity.operationId,
      indexVersion: identity.indexVersion,
      commitMode: activeStreamCommitMode,
      baseOid: identity.baseOid ?? null,
      draftRevision: identity.draftRevision,
    };
    preGenerationDraft = {
      subject,
      body,
      draftRevision,
    };
    manuallyEditedFields = { subject: false, body: false };
    directAppliedFields = { subject: false, body: false };
    activeApplyMode = 'preview';
    streamPhase = 'streaming';
    streamBuffer = '';
    previewSubject = '';
    previewBody = '';
    lastSeq = 0;
    terminalSeen = false;
    discardPreview = false;
    activeSession = null;
    setRequestDispatchState(identity.requestId, 'uninvoked');
    streamError = null;
    streamProgressMessage = null;
    cancelledByManualEdit = false;
    previewInvalidated = false;
    previewInvalidReason = null;
    onCancelStream = onCancel ?? null;
    onCancelErrorStream = defaultOnCancelError;
    return true;
  }

  /** 为当前活跃流式会话绑定永久附带本地会话代际的帧接收闭包；会话中止或切换后该闭包永久失效 */
  function createSessionFrameHandler(): (
    frame: IpcStreamFrame,
    context?: Omit<AiStreamFrameContext, 'sessionGeneration'>,
  ) => boolean {
    const boundGeneration = activeStreamSessionGen;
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

  /** 喂入单帧后端 `IpcStreamFrame`；严格校验本地会话代际、双 ID、仓库/暂存/草稿/模式上下文、严格递增 seq 与唯一终态 */
  function applyStreamFrame(
    frame: IpcStreamFrame,
    context?: AiStreamFrameContext,
  ): boolean {
    // 10I P0-09：若该帧归属处于 in_flight 且已开启 discardPreview 的取消竞态请求，丢弃增量并仅收口真实终态帧
    if (isIpcStreamFrame(frame)) {
      const candidateReqId =
        frame.kind === 'progress' ? (frame.requestId ?? null) : frame.requestId;
      if (candidateReqId !== null) {
        const discardedSession = trackedSessions.get(candidateReqId);
        if (
          discardedSession !== undefined &&
          discardedSession.discardPreview &&
          discardedSession.dispatchState === 'in_flight'
        ) {
          return handleDiscardedInFlightFrame(discardedSession, frame);
        }
      }
    }

    if (
      activeStream === null ||
      streamPhase !== 'streaming' ||
      terminalSeen ||
      activeStreamSessionGen <= 0 ||
      requestTerminals.has(activeStream.requestId)
    ) {
      return false;
    }

    if (
      context?.sessionGeneration !== undefined &&
      context.sessionGeneration !== activeStreamSessionGen
    ) {
      return false;
    }

    if (!isIpcStreamFrame(frame)) {
      return false;
    }

    const frameRequestId =
      frame.kind === 'progress' ? (frame.requestId ?? null) : frame.requestId;
    if (
      frameRequestId !== activeStream.requestId ||
      frame.operationId !== activeStream.operationId
    ) {
      return false;
    }

    if (repoId !== null && activeStream.repoId !== repoId) {
      return false;
    }
    if (activeStreamWindowId !== windowId) {
      return false;
    }
    if (
      context?.currentRepoId !== undefined &&
      context.currentRepoId !== activeStream.repoId
    ) {
      return false;
    }
    if (
      context?.currentWindowId !== undefined &&
      context.currentWindowId.trim() !== activeStreamWindowId
    ) {
      return false;
    }
    if (knownIndexVersion !== null && activeStream.indexVersion !== knownIndexVersion) {
      return false;
    }
    if (
      context?.currentIndexVersion !== undefined &&
      context.currentIndexVersion !== activeStream.indexVersion
    ) {
      return false;
    }
    if (
      activeStreamHasHeadOid &&
      hasKnownHeadOid &&
      activeStreamHeadOid !== knownHeadOid
    ) {
      return false;
    }
    if (
      activeStreamHasBaseOid &&
      !isBaseOidMatchingCurrentContext(activeStreamBaseOid)
    ) {
      return false;
    }
    if (context?.currentHeadOid !== undefined && activeStreamHasHeadOid) {
      if (normalizeOid(context.currentHeadOid) !== activeStreamHeadOid) {
        return false;
      }
    }
    if (context?.currentBaseOid !== undefined && activeStreamHasBaseOid) {
      if (normalizeOid(context.currentBaseOid) !== activeStreamBaseOid) {
        return false;
      }
    }
    if (activeStream.draftRevision !== draftRevision) {
      return false;
    }
    if (
      context?.currentDraftRevision !== undefined &&
      context.currentDraftRevision !== activeStream.draftRevision
    ) {
      return false;
    }
    if (activeStreamAmend !== amend) {
      return false;
    }
    if (
      context?.currentCommitMode !== undefined &&
      context.currentCommitMode !== activeStreamCommitMode
    ) {
      return false;
    }

    if (frame.seq <= lastSeq) {
      return false;
    }

    lastSeq = frame.seq;
    if (activeSession !== null && activeSession.identity.requestId === activeStream.requestId) {
      activeSession.lastSeq = frame.seq;
    }

    switch (frame.kind) {
      case 'progress':
        streamProgressMessage = sanitizeAiErrorMessage(frame.message ?? frame.phase);
        return true;

      case 'delta': {
        streamBuffer += frame.chunk;
        const parsed = parseCommitMessagePreview(streamBuffer);
        previewSubject = parsed.subject;
        previewBody = parsed.body;
        if (activeApplyMode === 'direct') {
          let changed = false;
          // P0-07：分离生成缓冲与用户原稿，仅在对应字段有非空生成内容且未被手改时更新展示，绝不用空正文清空原稿
          if (!manuallyEditedFields.subject && parsed.subject.length > 0) {
            if (subject !== parsed.subject) {
              subject = parsed.subject;
              changed = true;
            }
            if (!directAppliedFields.subject) {
              directAppliedFields = { ...directAppliedFields, subject: true };
            }
          }
          if (!manuallyEditedFields.body && parsed.body.length > 0) {
            if (body !== parsed.body) {
              body = parsed.body;
              changed = true;
            }
            if (!directAppliedFields.body) {
              directAppliedFields = { ...directAppliedFields, body: true };
            }
          }
          if (changed) {
            persistCurrentSlot();
          }
        }
        return true;
      }

      case 'completed': {
        const finalizedIdentity = activeStream;
        const finalizeCb = activeFinalizeCallback;
        const channelToDispose = activeChannel;
        terminalSeen = true;
        streamPhase = 'completed';
        streamProgressMessage = null;
        activeStreamSessionGen = 0;
        onCancelStream = null;
        onCancelErrorStream = null;
        activeFinalizeCallback = null;
        activeChannel = null;
        activeTransport = null;
        activeTransportRequestId = null;
        activeTransportInFlight = false;
        preGenerationDraft = null;
        directAppliedFields = { subject: false, body: false };
        if (activeApplyMode === 'direct') {
          persistCurrentSlot();
        }
        releaseTrackedSession(finalizedIdentity.requestId, true);
        if (channelToDispose !== null && !channelToDispose.isDisposed) {
          channelToDispose.dispose();
        }
        recordRequestTerminal(finalizedIdentity, 'completed', null, null);
        finalizeCb?.('completed', null, null);
        return true;
      }

      case 'failed': {
        const finalizedIdentity = activeStream;
        const finalizeCb = activeFinalizeCallback;
        const channelToDispose = activeChannel;
        const normalizedErr = normalizeAndSanitizeError(frame.error);
        restorePreGenerationDraftFields();
        terminalSeen = true;
        streamPhase = 'failed';
        streamError = normalizedErr;
        streamProgressMessage = null;
        previewInvalidated = true;
        previewInvalidReason = null;
        activeStreamSessionGen = 0;
        onCancelStream = null;
        onCancelErrorStream = null;
        activeFinalizeCallback = null;
        activeChannel = null;
        activeTransport = null;
        activeTransportRequestId = null;
        activeTransportInFlight = false;
        releaseTrackedSession(finalizedIdentity.requestId, true);
        if (channelToDispose !== null && !channelToDispose.isDisposed) {
          channelToDispose.dispose();
        }
        recordRequestTerminal(finalizedIdentity, 'failed', null, normalizedErr);
        finalizeCb?.('failed', null, normalizedErr);
        return true;
      }

      case 'cancelled': {
        const finalizedIdentity = activeStream;
        const finalizeCb = activeFinalizeCallback;
        const channelToDispose = activeChannel;
        const finalizedWindowId = activeStreamWindowId;
        restorePreGenerationDraftFields();
        terminalSeen = true;
        streamPhase = 'cancelled';
        streamProgressMessage = null;
        previewInvalidated = true;
        previewInvalidReason = 'user_cancel';
        activeStreamSessionGen = 0;
        onCancelStream = null;
        onCancelErrorStream = null;
        activeFinalizeCallback = null;
        activeChannel = null;
        activeTransport = null;
        activeTransportRequestId = null;
        activeTransportInFlight = false;
        releaseTrackedSession(finalizedIdentity.requestId, true);
        if (channelToDispose !== null && !channelToDispose.isDisposed) {
          channelToDispose.dispose();
        }
        addBoundedSetEntry(
          succeededCancelRequestIds,
          finalizedIdentity.requestId,
          maxRequestHistory,
          null,
        );
        failedCancelTransports.delete(finalizedIdentity.requestId);
        recordRequestTerminal(finalizedIdentity, 'cancelled', 'user_cancel', null, lastSeq, true);
        updateCancelLifecycle(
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
            attempts: cancelStatuses.get(finalizedIdentity.requestId)?.attempts ?? 0,
            error: null,
          },
          true,
        );
        refreshRemainingCancelError(finalizedIdentity.requestId);
        notifyAiLifecycleListeners();
        finalizeCb?.('cancelled', 'user_cancel', null);
        return true;
      }
    }
  }

  /** 处理底层传输层 invoke / createChannel 失败：统一脱敏入库、仅当尚未进入终态时落盘唯一终态并恢复原稿 */
  function handleTransportFailure(
    boundGeneration: number,
    expectedIdentity: AiStreamIdentity,
    err: unknown,
  ): void {
    const tracked = trackedSessions.get(expectedIdentity.requestId) ?? null;
    if (
      tracked !== null &&
      tracked.discardPreview &&
      tracked.dispatchState === 'in_flight' &&
      !requestTerminals.has(expectedIdentity.requestId)
    ) {
      const normalizedErr = normalizeAndSanitizeError(err);
      if (normalizedErr.code === 'Cancelled') {
        settleDiscardedInFlightSession(
          tracked,
          'cancelled',
          tracked.cancelReason ?? 'user_cancel',
          null,
        );
      } else {
        settleDiscardedInFlightSession(tracked, 'failed', null, normalizedErr);
      }
      return;
    }

    if (
      activeStreamSessionGen !== boundGeneration ||
      activeStream === null ||
      activeStream.requestId !== expectedIdentity.requestId ||
      streamPhase !== 'streaming' ||
      terminalSeen ||
      requestTerminals.has(expectedIdentity.requestId)
    ) {
      return;
    }

    const normalizedErr = normalizeAndSanitizeError(err);
    const finalizeCb = activeFinalizeCallback;
    const channelToDispose = activeChannel;

    restorePreGenerationDraftFields();
    terminalSeen = true;
    streamProgressMessage = null;
    previewInvalidated = true;
    activeStreamSessionGen = 0;
    onCancelStream = null;
    onCancelErrorStream = null;
    activeFinalizeCallback = null;
    activeChannel = null;
    activeTransport = null;
    activeTransportRequestId = null;
    activeTransportInFlight = false;
    releaseTrackedSession(expectedIdentity.requestId, true);

    if (channelToDispose !== null && !channelToDispose.isDisposed) {
      channelToDispose.dispose();
    }

    if (normalizedErr.code === 'Cancelled') {
      streamPhase = 'cancelled';
      previewInvalidReason = 'user_cancel';
      addBoundedSetEntry(
        succeededCancelRequestIds,
        expectedIdentity.requestId,
        maxRequestHistory,
        null,
      );
      failedCancelTransports.delete(expectedIdentity.requestId);
      recordRequestTerminal(expectedIdentity, 'cancelled', 'user_cancel', null, lastSeq, true);
      updateCancelLifecycle(
        {
          requestId: expectedIdentity.requestId,
          operationId: expectedIdentity.operationId,
          repoId: expectedIdentity.repoId,
          windowId: expectedIdentity.windowId ?? activeStreamWindowId,
          phase: 'cancelled',
          reason: 'user_cancel',
          localDiscarded: true,
          backendConfirmed: true,
          cancelledBeforeInvoke: false,
          dispatchState: 'terminal',
          attempts: cancelStatuses.get(expectedIdentity.requestId)?.attempts ?? 0,
          error: null,
        },
        true,
      );
      refreshRemainingCancelError(expectedIdentity.requestId);
      notifyAiLifecycleListeners();
      finalizeCb?.('cancelled', 'user_cancel', null);
    } else {
      streamPhase = 'failed';
      streamError = normalizedErr;
      previewInvalidReason = null;
      recordRequestTerminal(expectedIdentity, 'failed', null, normalizedErr);
      finalizeCb?.('failed', null, normalizedErr);
    }
  }

  /** 处理 P1-15：底层 invoke 已正常结束但流式通道未收到任何终态事件时的明确收口，彻底避免会话永久悬空在 streaming */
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

    const tracked = trackedSessions.get(expectedIdentity.requestId) ?? null;
    clearSessionTerminalGraceTimer(tracked);
    if (isPendingOrFailedBackendCancel(expectedIdentity.requestId)) {
      // R2-NEW-P1-02 / 10E-P0-05：后端取消正在进行或已失败（cancel_failed）时，
      // 绝不覆写 cancel_failed 记录、不清除 lastCancelError，也不提前关闭等待真实终态帧的 Channel。
      return;
    }
    if (
      tracked !== null &&
      tracked.discardPreview &&
      tracked.dispatchState === 'in_flight' &&
      !requestTerminals.has(expectedIdentity.requestId)
    ) {
      settleDiscardedInFlightSession(tracked, 'failed', null, missingTerminalErr);
      return;
    }

    if (
      activeStreamSessionGen !== boundGeneration ||
      activeStream === null ||
      activeStream.requestId !== expectedIdentity.requestId ||
      streamPhase !== 'streaming' ||
      terminalSeen ||
      requestTerminals.has(expectedIdentity.requestId)
    ) {
      if (
        tracked !== null &&
        tracked.dispatchState === 'in_flight' &&
        !tracked.discardPreview &&
        !isPendingOrFailedBackendCancel(expectedIdentity.requestId) &&
        !requestTerminals.has(expectedIdentity.requestId)
      ) {
        releaseTrackedSession(expectedIdentity.requestId, true);
      }
      return;
    }

    const finalizeCb = activeFinalizeCallback;
    const channelToDispose = activeChannel;

    restorePreGenerationDraftFields();
    terminalSeen = true;
    streamPhase = 'failed';
    streamError = missingTerminalErr;
    streamProgressMessage = null;
    previewInvalidated = true;
    previewInvalidReason = null;
    activeStreamSessionGen = 0;
    onCancelStream = null;
    onCancelErrorStream = null;
    activeFinalizeCallback = null;
    activeChannel = null;
    activeTransport = null;
    activeTransportRequestId = null;
    activeTransportInFlight = false;
    releaseTrackedSession(expectedIdentity.requestId, true);

    if (channelToDispose !== null && !channelToDispose.isDisposed) {
      channelToDispose.dispose();
    }

    recordRequestTerminal(expectedIdentity, 'failed', null, missingTerminalErr);
    finalizeCb?.('failed', null, missingTerminalErr);
  }

  /**
   * 通过可注入传输层（默认冻结 IPC `ai_generate_commit_message` / `ai_cancel_generation`）发起完整 AI 流式生成：
   * - 绑定全局唯一 requestId/operationId、repoId、windowId、indexVersion、HEAD/baseOid 与 draftRevision；
   * - 在实际 invoke 前再次复核全部会话/代数/归属/终态条件，杜绝微任务窗口下的 cancel -> generate 乱序；
   * - 生成期间不阻塞暂存/取消暂存等工作区操作；
   * - invoke 结束但未收到终态事件时提供明确收口，绝不永久停留在 streaming。
   */
  function startAiGeneration(
    params: StartAiGenerationParams,
    options?: StartAiGenerationOptions,
  ): AiGenerationHandle {
    const makeRejected = (skipReason: AiGenerationSkipReason): AiGenerationHandle => ({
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
        subject,
        body,
      }),
    });

    if (disposed) {
      return makeRejected('disposed');
    }

    const targetRepoId = params.repoId ?? repoId;
    if (
      targetRepoId === null ||
      targetRepoId.trim().length === 0 ||
      !isFiniteNumber(params.indexVersion)
    ) {
      return makeRejected('invalid_params');
    }

    if (repoId !== null && repoId !== targetRepoId) {
      return makeRejected('repo_mismatch');
    }
    const targetWindowId =
      params.windowId && params.windowId.trim().length > 0
        ? params.windowId.trim()
        : windowId;
    if (targetWindowId !== windowId) {
      return makeRejected('window_mismatch');
    }
    if (knownIndexVersion !== null && params.indexVersion < knownIndexVersion) {
      return makeRejected('stale_index_version');
    }
    if (
      params.baseOid !== undefined &&
      !isBaseOidMatchingCurrentContext(normalizeOid(params.baseOid))
    ) {
      return makeRejected('stale_base_oid');
    }

    const expectedMode: AiCommitMode = amend ? 'amend' : 'normal';
    if (params.commitMode !== undefined && params.commitMode !== expectedMode) {
      return makeRejected('commit_mode_mismatch');
    }
    if (amend && !evaluateAmendAiReadiness().allowed) {
      return makeRejected('amend_baseline_not_ready');
    }

    // P0-07：解析并校验 AI 配置绑定字段（优先显式 params，缺省自动读取 store 已确认绑定）
    const resolvedConfigVersion =
      params.configVersion !== undefined
        ? params.configVersion
        : confirmedAiConfigBinding?.configVersion;
    const resolvedExpectedBaseUrl =
      params.expectedBaseUrl !== undefined
        ? params.expectedBaseUrl.trim()
        : confirmedAiConfigBinding?.expectedBaseUrl;
    const resolvedExpectedModel =
      params.expectedModel !== undefined
        ? params.expectedModel.trim()
        : confirmedAiConfigBinding?.expectedModel;

    if (
      resolvedConfigVersion !== undefined &&
      (typeof resolvedConfigVersion !== 'number' ||
        !Number.isSafeInteger(resolvedConfigVersion) ||
        resolvedConfigVersion < 1)
    ) {
      return makeRejected('invalid_params');
    }
    if (
      resolvedExpectedBaseUrl !== undefined &&
      resolvedExpectedBaseUrl.length === 0
    ) {
      return makeRejected('invalid_params');
    }
    if (
      resolvedExpectedModel !== undefined &&
      resolvedExpectedModel.length === 0
    ) {
      return makeRejected('invalid_params');
    }

    // 已有进行中请求：若非显式重新生成（replaceActive），阻止重复触发
    if (streamPhase === 'streaming' && !terminalSeen) {
      if (options?.replaceActive !== true) {
        return makeRejected('already_streaming');
      }
      terminateActiveStream('superseded');
    }

    const resolvedBaseOidParam =
      params.baseOid !== undefined
        ? params.baseOid
        : hasKnownHeadOid || (amend && amendBaseline !== null && amendBaseline.hasHead)
          ? resolveAiBaseOid()
          : undefined;

    const baseIdentity = issueAiStreamIdentity({
      repoId: targetRepoId,
      indexVersion: params.indexVersion,
      draftRevision,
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

    if (seenRequestIds.has(identity.requestId)) {
      return makeRejected('duplicate_request_id');
    }

    if (!beginAiStream(identity, options?.onCancel)) {
      return makeRejected('invalid_params');
    }

    const effectiveTransport = options?.transport ?? defaultAiTransport;
    const effectiveTerminalGraceMs = resolveTerminalFrameGraceMs(
      options?.terminalFrameGraceMs,
      defaultTerminalFrameGraceMs,
    );
    const request: AiGenerateCommitRequest = {
      repoId: identity.repoId,
      requestId: identity.requestId,
      operationId: identity.operationId,
      indexVersion: identity.indexVersion,
      commitMode: expectedMode,
      baseOid: params.baseOid !== undefined ? params.baseOid : resolveAiBaseOid(),
      draftRevision: identity.draftRevision,
      ...(resolvedConfigVersion !== undefined
        ? { configVersion: resolvedConfigVersion }
        : {}),
      ...(resolvedExpectedBaseUrl !== undefined
        ? { expectedBaseUrl: resolvedExpectedBaseUrl }
        : {}),
      ...(resolvedExpectedModel !== undefined
        ? { expectedModel: resolvedExpectedModel }
        : {}),
    };

    activeApplyMode = params.applyMode ?? 'preview';
    activeRequest = request;
    activeStreamCommitMode = expectedMode;
    if (params.baseOid !== undefined) {
      activeStreamBaseOid = normalizeOid(params.baseOid);
      activeStreamHasBaseOid = true;
    }
    activeStreamWindowId = targetWindowId;
    activeTransport = effectiveTransport;
    activeTransportRequestId = request.requestId;
    activeTransportInFlight = false;
    onCancelErrorStream = options?.onCancelError ?? defaultOnCancelError;

    const boundGeneration = activeStreamSessionGen;
    const boundRepoGeneration = repoSwitchGeneration;
    const boundWindowId = targetWindowId;
    const sessionFrameHandler = createSessionFrameHandler();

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
        subject: previewSubject,
        body: previewBody,
      });
    };

    activeFinalizeCallback = finalizeSession;

    // 10I P0-09：创建独立按请求追踪的传输会话，初始状态严格为 uninvoked
    const session: TrackedAiRequestSession = {
      identity,
      windowId: targetWindowId,
      transport: effectiveTransport,
      onCancelError: onCancelErrorStream,
      dispatchState: 'uninvoked',
      discardPreview: false,
      cancelReason: null,
      channel: null,
      terminalGraceTimer: null,
      lastSeq: 0,
      finalizeDone: finalizeSession,
    };
    trackedSessions.set(identity.requestId, session);
    activeSession = session;
    setRequestDispatchState(identity.requestId, 'uninvoked');

    const createChannelFn =
      effectiveTransport.createChannel ??
      ((onMsg, binding) => createIpcChannel<IpcStreamFrame>(onMsg, binding));

    const canDispatchToTransport = (channel: IpcChannelLike<IpcStreamFrame>): boolean => {
      if (
        disposed ||
        sessionFinalized ||
        session.dispatchState !== 'uninvoked' ||
        session.discardPreview ||
        activeStreamSessionGen !== boundGeneration ||
        activeStream === null ||
        activeStream.requestId !== identity.requestId ||
        activeStream.operationId !== identity.operationId ||
        streamPhase !== 'streaming' ||
        terminalSeen ||
        requestTerminals.has(identity.requestId) ||
        repoId !== identity.repoId ||
        repoSwitchGeneration !== boundRepoGeneration ||
        windowId !== boundWindowId ||
        (knownIndexVersion !== null && knownIndexVersion !== identity.indexVersion) ||
        (activeStreamHasHeadOid &&
          hasKnownHeadOid &&
          activeStreamHeadOid !== knownHeadOid) ||
        (activeStreamHasBaseOid &&
          !isBaseOidMatchingCurrentContext(activeStreamBaseOid)) ||
        draftRevision !== identity.draftRevision ||
        activeStreamAmend !== amend ||
        channel.isCancelled ||
        channel.isDisposed
      ) {
        return false;
      }
      return true;
    };

    const startTransportWithChannel = (channel: IpcChannelLike<IpcStreamFrame>): void => {
      if (!canDispatchToTransport(channel)) {
        if (!channel.isCancelled) {
          channel.cancel();
        }
        return;
      }

      session.channel = channel;
      activeChannel = channel;

      let dispatchedToBackend = false;

      void Promise.resolve()
        .then(() => {
          // P0-05 / P0-09：实际 invoke 前再次校验会话、uninvoked 态、代数、仓库/窗口归属、HEAD/Index 与终态，彻底杜绝 cancel -> generate 乱序
          if (!canDispatchToTransport(channel)) {
            if (!channel.isCancelled) {
              channel.cancel();
            }
            return;
          }
          dispatchedToBackend = true;
          session.dispatchState = 'in_flight';
          setRequestDispatchState(identity.requestId, 'in_flight');
          if (activeSession === session) {
            activeTransportInFlight = true;
          }
          return effectiveTransport.generateCommitMessage(request, channel);
        })
        .then(() => {
          // P1-15 / P0-09 / R2-NEW-P1-02：底层 invoke 已 resolve 但大帧或终态 Channel 帧可能仍在跨边界传递；
          // 启用可取消的定时宽限窗口（setTimeout），期间保持 Channel 开放，终态帧一到达立即正常结单并 clearTimeout；
          // 仅在超过宽限仍未收到终态帧时才判定 missing_terminal_frame 并清理 Channel。
          if (
            !dispatchedToBackend ||
            disposed ||
            sessionFinalized ||
            session.dispatchState === 'terminal' ||
            session.discardPreview ||
            isPendingOrFailedBackendCancel(identity.requestId) ||
            requestTerminals.has(identity.requestId)
          ) {
            clearSessionTerminalGraceTimer(session);
            return;
          }
          clearSessionTerminalGraceTimer(session);
          session.terminalGraceTimer = setTimeout(() => {
            session.terminalGraceTimer = null;
            if (
              disposed ||
              sessionFinalized ||
              session.dispatchState === 'terminal' ||
              session.discardPreview ||
              isPendingOrFailedBackendCancel(identity.requestId) ||
              requestTerminals.has(identity.requestId)
            ) {
              return;
            }
            handleMissingTerminal(boundGeneration, identity);
          }, effectiveTerminalGraceMs);
        })
        .catch((err) => {
          clearSessionTerminalGraceTimer(session);
          handleTransportFailure(boundGeneration, identity, err);
        })
        .finally(() => {
          if (
            activeTransportRequestId === request.requestId &&
            (!dispatchedToBackend ||
              session.dispatchState === 'terminal' ||
              sessionFinalized)
          ) {
            activeTransportInFlight = false;
            activeTransport = null;
            activeTransportRequestId = null;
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
            handleDiscardedInFlightFrame(session, frame);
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

  /** 主动中止进行中的 AI 流式预览（保留用户草稿与已收预览文本，同时禁止采纳该已取消预览） */
  function cancelAiStream(reason: AiStreamCancelReason = 'user_cancel'): void {
    terminateActiveStream(reason);
  }

  /** 重试先前失败的底层取消请求：无参时优先精准绑定 lastCancelErrorRequestId（10E P0-05） */
  function retryCancelAiGeneration(
    requestId?: string,
    transportOverride?: AiGenerationTransport,
  ): Promise<AiCancelRetryResult> {
    const targetId =
      requestId && requestId.trim().length > 0
        ? requestId.trim()
        : (lastCancelErrorRequestId ??
            lastCancelRecord?.requestId ??
            activeStream?.requestId ??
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
    const prevRecord = cancelStatuses.get(targetId);
    const prevLifecycle = cancelLifecycles.get(targetId);
    const boundOperationId =
      prevRecord?.operationId ??
      prevLifecycle?.operationId ??
      (activeStream?.requestId === targetId ? activeStream.operationId : null);

    if (succeededCancelRequestIds.has(targetId)) {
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
    const existingTerminal = requestTerminals.get(targetId);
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
    const existingInFlight = inFlightBackendCancelPromises.get(targetId);
    if (existingInFlight !== undefined) {
      return existingInFlight;
    }
    const transport =
      transportOverride ??
      failedCancelTransports.get(targetId) ??
      trackedSessions.get(targetId)?.transport ??
      (activeTransportRequestId === targetId ? activeTransport : null) ??
      defaultAiTransport;
    return requestBackendCancel(targetId, transport, {
      operationId: boundOperationId,
      repoId: prevRecord?.repoId ?? prevLifecycle?.repoId ?? repoId,
      windowId: prevRecord?.windowId ?? prevLifecycle?.windowId ?? windowId,
      reason: prevLifecycle?.reason ?? 'user_cancel',
    });
  }

  /** 将 AiCancelRetryResult 转为停止操作对外暴露的统一结构化取消结果 */
  function toStopGenerationResult(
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
          ? requestDispatchStates.get(fallbackRequestId)
          : undefined),
    };
  }

  /** 停止当前进行中的 AI 生成并返回结构化取消结果（调用方据此更新 UI 与 Activity 真实状态，10E P0-05 / P0-06 / 10I P0-09） */
  async function stopAiGeneration(
    reason: AiStreamCancelReason = 'user_cancel',
    options?: StopAiGenerationOptions,
  ): Promise<AiStopGenerationResult> {
    const prevRequestId = activeStream?.requestId ?? null;
    const prevOperationId = activeStream?.operationId ?? null;
    const wasStreaming = streamPhase === 'streaming' && !terminalSeen;
    const prevTrackedSession =
      prevRequestId !== null ? (trackedSessions.get(prevRequestId) ?? null) : null;
    const dispatchStateBeforeCancel =
      prevTrackedSession?.dispatchState ??
      (prevRequestId !== null ? (requestDispatchStates.get(prevRequestId) ?? null) : null);
    const hadBoundTransport =
      prevTrackedSession !== null ||
      (activeTransport !== null &&
        (activeTransportRequestId === prevRequestId || activeTransportInFlight));

    terminateActiveStream(reason);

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

    const inFlight = inFlightBackendCancelPromises.get(prevRequestId);
    if (inFlight !== undefined) {
      const settled = await inFlight;
      return toStopGenerationResult(settled, prevRequestId, prevOperationId, true);
    }

    if (succeededCancelRequestIds.has(prevRequestId)) {
      const existing = cancelStatuses.get(prevRequestId);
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

    const prevStatus = cancelStatuses.get(prevRequestId);
    if (prevStatus?.status === 'failed') {
      if (options?.retryFailed === true) {
        const retried = await retryCancelAiGeneration(prevRequestId);
        return toStopGenerationResult(retried, prevRequestId, prevOperationId, true);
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
        dispatchState: requestDispatchStates.get(prevRequestId) ?? 'in_flight',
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

    const lifecycle = cancelLifecycles.get(prevRequestId);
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
        lifecycle?.dispatchState ?? requestDispatchStates.get(prevRequestId),
    };
  }

  /** 查询指定 requestId 的底层派发阶段（uninvoked / in_flight / terminal，10I P0-09） */
  function getRequestDispatchState(requestId: string): AiRequestDispatchState | null {
    return (
      trackedSessions.get(requestId)?.dispatchState ??
      requestDispatchStates.get(requestId) ??
      null
    );
  }

  /** 查询指定或当前请求是否已开启 discardPreview（10I P0-09） */
  function isPreviewDiscarded(requestId?: string): boolean {
    if (requestId !== undefined) {
      const tracked = trackedSessions.get(requestId);
      if (tracked !== undefined) {
        return tracked.discardPreview;
      }
      return cancelLifecycles.get(requestId)?.localDiscarded ?? false;
    }
    return discardPreview;
  }

  /** 查询指定 requestId 的唯一终态记录（未终结、不存在或已超出有界保留上限返回 null） */
  function getRequestTerminal(requestId: string): AiStreamTerminalRecord | null {
    return requestTerminals.get(requestId) ?? null;
  }

  /** 查询指定 requestId 的底层取消调用状态与失败详情（可观测，P0-05） */
  function getCancelStatus(requestId: string): AiCancelStatusRecord | null {
    return cancelStatuses.get(requestId) ?? null;
  }

  /** 查询指定 requestId 的取消确认生命周期状态（区分本地废弃 / 取消请求中 / 底层已确认 / 取消失败，10E P0-06） */
  function getCancelLifecycle(requestId: string): AiCancelLifecycleEvent | null {
    return cancelLifecycles.get(requestId) ?? null;
  }

  /** 显式将有效 AI 预览内容采纳回用户草稿，递增 draftRevision 并清理预览区；已失效/取消/失败预览一律拒绝 */
  function adoptAiPreview(): boolean {
    if (!canAdoptPreview) {
      return false;
    }

    const parsed =
      previewSubject.length > 0 || previewBody.length > 0
        ? { subject: previewSubject, body: previewBody }
        : parseCommitMessagePreview(streamBuffer);

    if (parsed.subject.length === 0 && parsed.body.length === 0) {
      return false;
    }

    preGenerationDraft = null;
    if (streamPhase === 'streaming') {
      terminateActiveStream('adopted');
    }

    subject = parsed.subject;
    body = parsed.body;
    draftRevision += 1;
    clearPreviewState();
    persistCurrentSlot();
    return true;
  }

  /** 放弃当前 AI 预览并重置预览区（完整保留用户原草稿） */
  function dismissAiPreview(): void {
    if (streamPhase === 'streaming') {
      terminateActiveStream('dismissed');
    }
    clearPreviewState();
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

    return replayStreamFrames(parsed, context);
  }

  /** 处理来自后端 `repo_commit` 事件通道的实时脱敏 Hook 输出行 */
  function applyCommitHookOutputEvent(
    event: unknown,
    expectedRepoId: string,
    expectedOperationId: string,
    expectedGeneration: number,
  ): boolean {
    if (!isCommitHookOutputEvent(event)) {
      return false;
    }
    if (
      expectedGeneration !== repoSwitchGeneration ||
      repoId !== expectedRepoId ||
      activeCommitOperationId !== expectedOperationId ||
      event.repoId !== expectedRepoId ||
      event.operationId !== expectedOperationId
    ) {
      return false;
    }
    if (event.seq <= lastHookEventSeq) {
      return false;
    }
    lastHookEventSeq = event.seq;
    hookLogs = [...hookLogs, sanitizeAiErrorMessage(event.line)];
    persistCurrentSlot();
    return true;
  }

  /** 向当前仓库槽的 Hook 活动日志追加实时脱敏输出行 */
  function appendHookLog(line: string): void {
    hookLogs = [...hookLogs, sanitizeAiErrorMessage(line)];
    persistCurrentSlot();
  }

  /** 清空当前仓库槽的 Hook 输出日志 */
  function clearHookLogs(): void {
    hookLogs = [];
    persistCurrentSlot();
  }

  /** 清除最近一次提交错误与 stderr 面板 */
  function clearError(): void {
    lastError = null;
    lastErrorStderr = null;
    persistCurrentSlot();
  }

  /** 将已拉取的最新快照同步应用到当前仓库槽，并判定是否满足待确认版本门槛 */
  function applyRefreshedSnapshot(nextSnapshot: RepoSnapshot): boolean {
    if (repoId === null || nextSnapshot.repoId !== repoId) {
      return false;
    }

    refreshedSnapshot = nextSnapshot;
    if (
      minRequiredStateVersion === null ||
      nextSnapshot.stateVersion > minRequiredStateVersion
    ) {
      minRequiredStateVersion = nextSnapshot.stateVersion;
    }
    if (
      minRequiredIndexVersion === null ||
      nextSnapshot.indexVersion > minRequiredIndexVersion
    ) {
      minRequiredIndexVersion = nextSnapshot.indexVersion;
    }

    if (knownIndexVersion !== nextSnapshot.indexVersion) {
      onIndexVersionChanged(nextSnapshot.indexVersion);
    }
    syncRepoMetadata(nextSnapshot);
    onHeadOidChanged(nextSnapshot.headOid);

    if (requiresRefreshReview) {
      const targetState = pendingLatestVersions?.stateVersion ?? null;
      const targetIndex = pendingLatestVersions?.indexVersion ?? null;
      const meetsState =
        targetState === null || nextSnapshot.stateVersion >= targetState;
      const meetsIndex =
        targetIndex === null || nextSnapshot.indexVersion >= targetIndex;
      if (meetsState && meetsIndex) {
        snapshotAppliedForReview = true;
        pendingLatestVersions = {
          stateVersion: nextSnapshot.stateVersion,
          indexVersion: nextSnapshot.indexVersion,
        };
      }
    }

    persistCurrentSlot();
    return true;
  }

  /** 用户已审阅最新刷新后的仓库/暂存快照，允许使用最新版本重试提交（尚未应用最新快照时返回 false） */
  function acknowledgeSnapshotRefresh(): boolean {
    if (!requiresRefreshReview) {
      return true;
    }
    if (!snapshotAppliedForReview) {
      return false;
    }
    requiresRefreshReview = false;
    pendingLatestVersions = null;
    snapshotAppliedForReview = false;
    persistCurrentSlot();
    return true;
  }

  /** 主动拉取并应用当前仓库的最新快照（用于 Hook 拒绝或 StaleState 后的用户手动重试刷新） */
  async function refreshLatestSnapshot(
    refresher?: SnapshotRefresher,
    onApplied?: SnapshotApplier,
  ): Promise<RepoSnapshot | null> {
    if (repoId === null) {
      return null;
    }
    const effectiveRefresher =
      refresher ??
      defaultRefreshSnapshot ??
      (isTauriRuntime() || getIpcTransportAdapter() !== null
        ? invokeRepoGetSnapshot
        : null);
    if (effectiveRefresher === null) {
      return null;
    }

    const capturedRepoId = repoId;
    const capturedGeneration = repoSwitchGeneration;
    refreshInFlight = true;
    try {
      const latestSnap = await effectiveRefresher(capturedRepoId);
      if (
        capturedGeneration !== repoSwitchGeneration ||
        repoId !== capturedRepoId ||
        latestSnap.repoId !== capturedRepoId
      ) {
        return null;
      }
      applyRefreshedSnapshot(latestSnap);
      const applier = onApplied ?? defaultOnSnapshotRefreshed;
      applier?.(latestSnap);
      return latestSnap;
    } catch {
      return null;
    } finally {
      if (capturedGeneration === repoSwitchGeneration && repoId === capturedRepoId) {
        refreshInFlight = false;
      }
    }
  }

  /** 执行 Git 提交：强校验仓库归属与最新版本确认门槛，在途切仓明确返回 stale，失败与 Hook 拒绝完整保稿并刷新快照 */
  async function commit(
    params: DraftCommitParams,
    executor: CommitExecutor = invokeRepoCommit,
    options?: DraftCommitOptions,
  ): Promise<DraftCommitResult> {
    if (submitting) {
      const busyError: AppError = {
        code: 'InvalidInput',
        message: '提交操作正在进行中，请稍候完成。',
        retryable: false,
        details: null,
      };
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: busyError,
        request: null,
      };
    }

    if (params.repoId.trim().length === 0) {
      const missingRepoErr: AppError = {
        code: 'InvalidInput',
        message: '未选择有效仓库，无法执行提交。',
        retryable: false,
        details: null,
      };
      lastError = missingRepoErr;
      lastErrorStderr = null;
      persistCurrentSlot();
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: missingRepoErr,
        request: null,
      };
    }

    // P1-11：强制校验目标仓库与当前激活草稿槽完全一致，杜绝跨仓借稿或串仓提交
    if (repoId === null || params.repoId !== repoId) {
      const repoMismatchErr: AppError = {
        code: 'InvalidInput',
        message: `提交目标仓库 (${params.repoId}) 与当前草稿绑定仓库 (${repoId ?? '未绑定'}) 不一致，已拒绝提交以防止跨仓误提交。`,
        retryable: false,
        details: {
          requestedRepoId: params.repoId,
          activeRepoId: repoId,
        },
      };
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: repoMismatchErr,
        request: null,
      };
    }

    // P1-14：Hook 拒绝或 StaleState 变更后，未应用并确认最新快照前禁止盲目重试
    if (requiresRefreshReview) {
      const reviewErr: AppError = {
        code: 'StaleState',
        message: snapshotAppliedForReview
          ? '最新仓库快照已刷新，请先确认暂存变更后再重试提交。'
          : '仓库或暂存区已在外部或 Hook 执行中变化，请先刷新并确认最新快照后再重试提交。',
        retryable: true,
        details: {
          requiresRefreshReview: true,
          snapshotAppliedForReview,
          pendingLatestVersions,
        },
        latestStateVersion: pendingLatestVersions?.stateVersion ?? undefined,
        latestIndexVersion: pendingLatestVersions?.indexVersion ?? undefined,
      };
      lastError = reviewErr;
      persistCurrentSlot();
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: reviewErr,
        request: null,
      };
    }

    // 即使确认后，也绝不允许继续使用落后于已知最新版本的旧版本盲目提交
    if (
      (minRequiredStateVersion !== null &&
        params.stateVersion < minRequiredStateVersion) ||
      (minRequiredIndexVersion !== null &&
        params.indexVersion < minRequiredIndexVersion)
    ) {
      const outdatedErr: AppError = {
        code: 'StaleState',
        message: '提交使用的仓库快照版本已落后于最新已知版本，请使用最新快照重试提交。',
        retryable: true,
        details: {
          requestedStateVersion: params.stateVersion,
          requestedIndexVersion: params.indexVersion,
          minRequiredStateVersion,
          minRequiredIndexVersion,
        },
        latestStateVersion: minRequiredStateVersion ?? undefined,
        latestIndexVersion: minRequiredIndexVersion ?? undefined,
      };
      lastError = outdatedErr;
      persistCurrentSlot();
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: outdatedErr,
        request: null,
      };
    }

    if (amend) {
      if (params.expectedHeadOid !== undefined) {
        const normalizedExpectedHead = normalizeOid(params.expectedHeadOid);
        if (
          (hasKnownHeadOid && normalizedExpectedHead !== knownHeadOid) ||
          (!hasKnownHeadOid &&
            amendBaseline !== null &&
            normalizedExpectedHead !== amendBaseline.headOid)
        ) {
          onHeadOidChanged(normalizedExpectedHead);
        }
      }

      const readiness = evaluateAmendReadiness();
      if (!readiness.ready) {
        const isDriftOrMismatch =
          amendTargetConfirmationRequired ||
          (amendBaseline !== null &&
            (amendBaseline.repoId !== repoId ||
              (hasKnownHeadOid &&
                (knownHeadOid === null || amendBaseline.headOid !== knownHeadOid))));
        const amendNotReadyErr: AppError = {
          code: isDriftOrMismatch
            ? 'StaleState'
            : knownConflictCount > 0
              ? 'RepoConflict'
              : 'InvalidInput',
          message:
            readiness.reason ??
            'Amend 基准尚未就绪或 HEAD 已发生变化，请先重新加载并确认 Amend 目标后再提交。',
          retryable: amendBaselineLoading || isDriftOrMismatch,
          details: {
            reason: amendBaselineLoading
              ? 'amend_baseline_loading'
              : amendTargetConfirmationRequired
                ? 'amend_target_confirmation_required'
                : amendBaseline === null
                  ? 'amend_baseline_missing'
                  : 'amend_not_allowed',
            headKind: knownHeadKind,
            operationKind: knownOperationKind,
            conflictCount: knownConflictCount,
            driftedFromHeadOid: amendDriftedFromHeadOid,
            knownHeadOid,
            baselineHeadOid: amendBaseline?.headOid ?? null,
          },
        };
        lastError = amendNotReadyErr;
        lastErrorStderr = null;
        persistCurrentSlot();
        return {
          ok: false,
          stale: false,
          snapshot: null,
          error: amendNotReadyErr,
          request: null,
        };
      }
    }

    if (subject.trim().length === 0) {
      const emptySubjectErr: AppError = {
        code: 'InvalidInput',
        message: '提交标题（Subject）不能为空。',
        retryable: false,
        details: null,
      };
      lastError = emptySubjectErr;
      lastErrorStderr = null;
      persistCurrentSlot();
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: emptySubjectErr,
        request: null,
      };
    }

    const operationId =
      params.operationId && params.operationId.trim().length > 0
        ? params.operationId.trim()
        : createCommitOperationId(params.repoId);

    // 原文透传 subject / body，绝不按 50/72 截断
    const request: CommitRequest = {
      repoId: params.repoId,
      subject,
      body,
      amend,
      noVerify,
      operationId,
      expectedStateVersion: params.stateVersion,
      expectedIndexVersion: params.indexVersion,
    };

    const capturedRepoId = repoId;
    const capturedGeneration = repoSwitchGeneration;
    submitting = true;
    lastError = null;
    lastErrorStderr = null;
    hookLogs = [];
    activeCommitOperationId = operationId;
    lastHookEventSeq = 0;
    persistCurrentSlot();

    try {
      options?.onCommitStart?.({
        repoId: capturedRepoId,
        operationId,
        request,
      });
    } catch {
      // 隔离外部观测回调异常，避免阻断提交执行
    }

    // 订阅后端实时脱敏 Hook 输出事件（非阻塞启动，确保 executor 同步触发且 finally 必然释放监听）
    let unlistenHook: UnlistenFn | null = null;
    let hookSubscriptionDisposed = false;
    void listenIpcEvent<CommitHookOutputEvent>(
      REPO_COMMIT_HOOK_OUTPUT_EVENT,
      (envelope) => {
        if (hookSubscriptionDisposed) {
          return;
        }
        applyCommitHookOutputEvent(
          envelope.payload,
          capturedRepoId,
          operationId,
          capturedGeneration,
        );
      },
    )
      .then((unlisten) => {
        if (hookSubscriptionDisposed) {
          unlisten();
        } else {
          unlistenHook = unlisten;
        }
      })
      .catch(() => {
        // 降级环境无法订阅事件时不影响提交主流程
      });

    let settledResult: DraftCommitResult | null = null;

    try {
      const nextSnapshot = await executor(request);

      // P1-12：在途提交期间若发生切仓、重置或返回错仓快照，明确返回 stale=true 且绝不携带旧仓成功结果
      if (
        capturedGeneration !== repoSwitchGeneration ||
        repoId !== capturedRepoId ||
        nextSnapshot.repoId !== capturedRepoId
      ) {
        settledResult = {
          ok: false,
          stale: true,
          snapshot: null,
          error: null,
          request,
        };
        return settledResult;
      }

      // P1-15：提交成功清空草稿前，无论 indexVersion 是否改变，均主动终止并取消在途 AI 会话
      preGenerationDraft = null;
      directAppliedFields = { subject: false, body: false };
      if (streamPhase === 'streaming') {
        terminateActiveStream('committed');
      } else if (activeStream !== null || streamPhase !== 'idle') {
        invalidateExistingPreview('committed');
      }

      submitting = false;
      subject = '';
      body = '';
      amend = false;
      preAmendDraft = null;
      amendBaseline = null;
      amendBaselineError = null;
      amendBaselineLoading = false;
      amendBaselineApplied = false;
      amendDraftModifiedFields = { subject: false, body: false };
      amendTargetConfirmationRequired = false;
      amendDriftedFromHeadOid = null;
      amendBaselineAttempted = false;
      amendBaselineRequestSeq += 1;
      amendRiskReverifySeq += 1;
      noVerify = false;
      lastError = null;
      lastErrorStderr = null;
      requiresRefreshReview = false;
      pendingLatestVersions = null;
      snapshotAppliedForReview = false;
      refreshedSnapshot = nextSnapshot;
      knownHeadKind = nextSnapshot.headKind;
      knownOperationKind = nextSnapshot.operationKind;
      knownConflictCount = nextSnapshot.conflictCount;
      if (
        minRequiredStateVersion === null ||
        nextSnapshot.stateVersion > minRequiredStateVersion
      ) {
        minRequiredStateVersion = nextSnapshot.stateVersion;
      }
      if (
        minRequiredIndexVersion === null ||
        nextSnapshot.indexVersion > minRequiredIndexVersion
      ) {
        minRequiredIndexVersion = nextSnapshot.indexVersion;
      }
      draftRevision += 1;
      onHeadOidChanged(nextSnapshot.headOid);
      onIndexVersionChanged(nextSnapshot.indexVersion);
      persistCurrentSlot();

      settledResult = {
        ok: true,
        stale: false,
        snapshot: nextSnapshot,
        error: null,
        request,
      };
      return settledResult;
    } catch (err) {
      const normalized = normalizeAndSanitizeError(err);

      // P1-12：在途失败若已切换仓库或代际变化，明确标记 stale=true，绝不污染当前激活仓库
      if (capturedGeneration !== repoSwitchGeneration || repoId !== capturedRepoId) {
        settledResult = {
          ok: false,
          stale: true,
          snapshot: null,
          error: null,
          request,
        };
        return settledResult;
      }

      lastError = normalized;

      const stderrRaw = extractErrorStderr(normalized);
      const stderrText = stderrRaw !== null ? sanitizeAiErrorMessage(stderrRaw) : null;
      lastErrorStderr = stderrText;
      const stderrLines = extractHookLogLines(stderrText);
      if (stderrLines.length > 0) {
        if (hookLogs.length === 0) {
          hookLogs = stderrLines;
        } else {
          const existing = new Set(hookLogs);
          const extra = stderrLines.filter((line) => !existing.has(line));
          if (extra.length > 0) {
            hookLogs = [...hookLogs, ...extra];
          }
        }
      }

      const latestState = isFiniteNumber(normalized.latestStateVersion)
        ? normalized.latestStateVersion
        : null;
      const latestIndex = isFiniteNumber(normalized.latestIndexVersion)
        ? normalized.latestIndexVersion
        : null;

      if (latestIndex !== null) {
        onIndexVersionChanged(latestIndex);
      }

      if (
        latestState !== null &&
        (minRequiredStateVersion === null || latestState > minRequiredStateVersion)
      ) {
        minRequiredStateVersion = latestState;
      }
      if (
        latestIndex !== null &&
        (minRequiredIndexVersion === null || latestIndex > minRequiredIndexVersion)
      ) {
        minRequiredIndexVersion = latestIndex;
      }

      const isStaleError = normalized.code === 'StaleState';
      const isHookError = normalized.code === 'HookFailed';
      const isCancelledError = normalized.code === 'Cancelled';
      const hasHigherErrorVersion =
        (latestState !== null && latestState > params.stateVersion) ||
        (latestIndex !== null && latestIndex > params.indexVersion);

      if (isStaleError || hasHigherErrorVersion) {
        requiresRefreshReview = true;
        snapshotAppliedForReview = false;
        pendingLatestVersions = {
          stateVersion: latestState,
          indexVersion: latestIndex,
        };
      }

      let refreshedSnap: RepoSnapshot | null = null;
      if (isStaleError || isHookError || isCancelledError) {
        const refresher =
          options?.refreshSnapshot ??
          defaultRefreshSnapshot ??
          (isTauriRuntime() || getIpcTransportAdapter() !== null
            ? invokeRepoGetSnapshot
            : null);

        if (refresher !== null) {
          refreshInFlight = true;
          try {
            const fetched = await refresher(capturedRepoId);
            if (
              capturedGeneration !== repoSwitchGeneration ||
              repoId !== capturedRepoId
            ) {
              settledResult = {
                ok: false,
                stale: true,
                snapshot: null,
                error: null,
                request,
                refreshedSnapshot: null,
              };
              return settledResult;
            }

            if (fetched.repoId === capturedRepoId) {
              refreshedSnap = fetched;
              const snapAdvanced =
                fetched.stateVersion > params.stateVersion ||
                fetched.indexVersion > params.indexVersion;

              if (
                minRequiredStateVersion === null ||
                fetched.stateVersion > minRequiredStateVersion
              ) {
                minRequiredStateVersion = fetched.stateVersion;
              }
              if (
                minRequiredIndexVersion === null ||
                fetched.indexVersion > minRequiredIndexVersion
              ) {
                minRequiredIndexVersion = fetched.indexVersion;
              }
              syncRepoMetadata(fetched);
              onHeadOidChanged(fetched.headOid);
              onIndexVersionChanged(fetched.indexVersion);
              refreshedSnapshot = fetched;

              if (isStaleError || hasHigherErrorVersion || snapAdvanced) {
                requiresRefreshReview = true;
                const resolvedState =
                  latestState !== null
                    ? Math.max(fetched.stateVersion, latestState)
                    : fetched.stateVersion;
                const resolvedIndex =
                  latestIndex !== null
                    ? Math.max(fetched.indexVersion, latestIndex)
                    : fetched.indexVersion;
                pendingLatestVersions = {
                  stateVersion: resolvedState,
                  indexVersion: resolvedIndex,
                };
                snapshotAppliedForReview =
                  fetched.stateVersion >= resolvedState &&
                  fetched.indexVersion >= resolvedIndex;
              }

              const applier =
                options?.onSnapshotRefreshed ?? defaultOnSnapshotRefreshed;
              applier?.(fetched);
            }
          } catch {
            if (
              capturedGeneration !== repoSwitchGeneration ||
              repoId !== capturedRepoId
            ) {
              settledResult = {
                ok: false,
                stale: true,
                snapshot: null,
                error: null,
                request,
                refreshedSnapshot: null,
              };
              return settledResult;
            }
            if (isStaleError || hasHigherErrorVersion) {
              requiresRefreshReview = true;
              snapshotAppliedForReview = false;
            }
          } finally {
            if (
              capturedGeneration === repoSwitchGeneration &&
              repoId === capturedRepoId
            ) {
              refreshInFlight = false;
            }
          }
        }
      }

      submitting = false;
      persistCurrentSlot();

      // 失败与 Hook 拒绝时绝不清空 subject / body，供用户确认最新暂存内容与修复后重试
      settledResult = {
        ok: false,
        stale: false,
        snapshot: null,
        error: normalized,
        request,
        refreshedSnapshot: refreshedSnap,
      };
      return settledResult;
    } finally {
      hookSubscriptionDisposed = true;
      // 监听句柄在异步回调中赋值，这里经局部变量读取以避免控制流窄化为 never
      const hookUnlistenRef: { current: UnlistenFn | null } = { current: unlistenHook };
      if (hookUnlistenRef.current !== null) {
        hookUnlistenRef.current();
        unlistenHook = null;
      }
      if (capturedGeneration === repoSwitchGeneration && repoId === capturedRepoId) {
        activeCommitOperationId = null;
        submitting = false;
        refreshInFlight = false;
      }
      if (settledResult !== null) {
        try {
          options?.onCommitSettled?.({
            repoId: capturedRepoId,
            operationId,
            result: settledResult,
          });
        } catch {
          // 隔离外部观测回调异常
        }
      }
    }
  }

  /** 请求取消当前在途 Git 提交（P0-06：走真实后端取消令牌链路，绝不本地伪造已取消） */
  async function cancelActiveCommit(
    canceller: CommitOperationCanceller = invokeCancelOperation,
  ): Promise<boolean> {
    if (!submitting || activeCommitOperationId === null || repoId === null) {
      return false;
    }
    const targetOpId = activeCommitOperationId;
    const targetRepoId = repoId;
    await canceller(targetOpId, targetRepoId);
    return true;
  }

  /** 切换仓库时封存原仓独立草稿槽并恢复目标仓草稿槽，同时立即作废进行中的流式预览与旧仓在途提交 */
  function resetForRepoSwitch(
    newRepoId: string | null,
    nextIndexVersion?: number | null,
    nextHeadOid?: string | null,
  ): void {
    if (newRepoId === repoId) {
      if (isFiniteNumber(nextIndexVersion)) {
        if (knownIndexVersion === null) {
          knownIndexVersion = nextIndexVersion;
          persistCurrentSlot();
        } else if (knownIndexVersion !== nextIndexVersion) {
          onIndexVersionChanged(nextIndexVersion);
        }
      }
      if (nextHeadOid !== undefined) {
        onHeadOidChanged(nextHeadOid);
      }
      return;
    }

    // 先中止进行中的 AI 流（direct 模式下先恢复原仓原稿，并立即取消底层请求），再封存原仓草稿槽，确保 A->B->A 零丢稿且绝不串仓
    if (streamPhase === 'streaming') {
      terminateActiveStream('repo_switch');
    } else if (activeStream !== null || streamPhase !== 'idle') {
      invalidateExistingPreview('repo_switch');
    }
    persistCurrentSlot();

    repoSwitchGeneration += 1;
    amendBaselineRequestSeq += 1;
    amendRiskReverifySeq += 1;
    amendBaselineLoading = false;
    clearPreviewState();

    submitting = false;
    refreshInFlight = false;
    activeCommitOperationId = null;
    lastHookEventSeq = 0;
    repoId = newRepoId;

    if (newRepoId === null) {
      loadSlotIntoState(createEmptyRepoSlot());
      return;
    }

    const normalizedNextHeadOid =
      nextHeadOid !== undefined ? normalizeOid(nextHeadOid) : null;
    const nextHasHeadOid = nextHeadOid !== undefined;

    let targetSlot = repoSlots.get(newRepoId);
    if (targetSlot === undefined) {
      targetSlot = createEmptyRepoSlot({
        knownIndexVersion: isFiniteNumber(nextIndexVersion) ? nextIndexVersion : null,
        knownHeadOid: normalizedNextHeadOid,
        hasKnownHeadOid: nextHasHeadOid,
      });
      repoSlots.set(newRepoId, targetSlot);
    }

    loadSlotIntoState(targetSlot);
    let slotUpdated = false;
    if (isFiniteNumber(nextIndexVersion)) {
      knownIndexVersion = nextIndexVersion;
      slotUpdated = true;
    }
    if (nextHasHeadOid) {
      // 切仓回切原仓时检测离开期间 HEAD 是否已经发生外部漂移（R1-P1-01）
      const prevSlotHeadOid = knownHeadOid;
      const headChangedWhileAway =
        (hasKnownHeadOid && prevSlotHeadOid !== normalizedNextHeadOid) ||
        (amendBaseline !== null && amendBaseline.headOid !== normalizedNextHeadOid);
      knownHeadOid = normalizedNextHeadOid;
      hasKnownHeadOid = true;
      slotUpdated = true;
      if (headChangedWhileAway) {
        handleAmendHeadDrift(prevSlotHeadOid, normalizedNextHeadOid);
        return;
      }
    }
    if (slotUpdated) {
      persistCurrentSlot();
    }
  }

  /** 暂存区 indexVersion 变化时立即使旧版 AI 流式预览失效并取消进行中的底层请求（不阻塞暂存，不触碰用户草稿） */
  function onIndexVersionChanged(newIndexVersion: number): void {
    if (!isFiniteNumber(newIndexVersion)) {
      return;
    }
    knownIndexVersion = newIndexVersion;

    if (activeStream !== null && activeStream.indexVersion !== newIndexVersion) {
      invalidateExistingPreview('index_changed');
    }
    persistCurrentSlot();
  }

  /** HEAD/base OID 漂移时立即中止旧 AI 流并作废旧预览，并在 Amend 模式下失效旧基准、保留用户编辑并要求显式确认新目标（P1-14 / R1-P1-01） */
  function onHeadOidChanged(newHeadOid: string | null): void {
    const normalizedNext = normalizeOid(newHeadOid);
    const prevKnown = knownHeadOid;
    const wasKnown = hasKnownHeadOid;
    const headActuallyChanged =
      (wasKnown && prevKnown !== normalizedNext) ||
      (amendBaseline !== null && amendBaseline.headOid !== normalizedNext);
    knownHeadOid = normalizedNext;
    hasKnownHeadOid = true;

    if (headActuallyChanged) {
      handleAmendHeadDrift(prevKnown, normalizedNext);
    }

    if (activeStream !== null) {
      if (activeStreamHasHeadOid && activeStreamHeadOid !== normalizedNext) {
        invalidateExistingPreview('head_changed');
      } else if (
        activeStreamHasBaseOid &&
        !isBaseOidMatchingCurrentContext(activeStreamBaseOid)
      ) {
        invalidateExistingPreview('head_changed');
      } else if (!activeStreamHasBaseOid && headActuallyChanged) {
        invalidateExistingPreview('head_changed');
      }
    }
    persistCurrentSlot();
  }

  /** 按外部 RepoSnapshot 同步仓库归属、indexVersion、HEAD OID 与操作/冲突元数据（触发切仓、暂存变更或 HEAD 漂移取消保护） */
  function syncRepoSnapshot(nextSnapshot: RepoSnapshot | null): void {
    if (nextSnapshot === null) {
      resetForRepoSwitch(null);
      return;
    }
    if (repoId !== nextSnapshot.repoId) {
      resetForRepoSwitch(
        nextSnapshot.repoId,
        nextSnapshot.indexVersion,
        nextSnapshot.headOid,
      );
      syncRepoMetadata(nextSnapshot);
      return;
    }
    if (knownIndexVersion === null) {
      knownIndexVersion = nextSnapshot.indexVersion;
      persistCurrentSlot();
    } else if (knownIndexVersion !== nextSnapshot.indexVersion) {
      onIndexVersionChanged(nextSnapshot.indexVersion);
    }
    syncRepoMetadata(nextSnapshot);
    onHeadOidChanged(nextSnapshot.headOid);
  }

  /** 关闭指定仓库或当前仓库：主动中止并取消所属在途 AI 请求并释放通道（P1-16） */
  async function closeRepo(targetRepoId?: string | null): Promise<void> {
    const closingRepoId = targetRepoId ?? repoId;
    if (closingRepoId === null || closingRepoId.trim().length === 0) {
      return;
    }
    if (repoId === closingRepoId) {
      const pendingRequestId = activeStream?.requestId ?? null;
      resetForRepoSwitch(null);
      if (pendingRequestId !== null) {
        const inFlight = inFlightBackendCancelPromises.get(pendingRequestId);
        if (inFlight !== undefined) {
          await inFlight;
        }
      }
    }
  }

  /** 组件销毁或 Store 退场清理：主动取消并释放所有在途 AI 请求、宽限定时器与 Channel（P1-16 / 10I P0-09 / R2-NEW-P1-02） */
  async function dispose(): Promise<void> {
    if (disposed) {
      return;
    }
    disposed = true;
    amendBaselineRequestSeq += 1;
    amendRiskReverifySeq += 1;
    amendBaselineLoading = false;
    for (const session of trackedSessions.values()) {
      clearSessionTerminalGraceTimer(session);
    }
    const pendingRequestId = activeStream?.requestId ?? null;
    if (streamPhase === 'streaming') {
      terminateActiveStream('disposed');
    } else if (activeStream !== null || streamPhase !== 'idle') {
      invalidateExistingPreview('disposed');
    }
    clearPreviewState();
    if (pendingRequestId !== null) {
      const inFlight = inFlightBackendCancelPromises.get(pendingRequestId);
      if (inFlight !== undefined) {
        await inFlight;
      }
    }
    for (const [reqId] of [...trackedSessions.entries()]) {
      releaseTrackedSession(reqId, true);
    }
    trackedSessions.clear();
  }

  /** 完整重置全部仓库草稿槽、请求历史、宽限定时器与流式预览状态 */
  function reset(): void {
    disposed = false;
    repoSwitchGeneration += 1;
    streamSessionGeneration += 1;
    amendBaselineRequestSeq += 1;
    amendRiskReverifySeq += 1;
    amendBaselineLoading = false;
    lastAmendBaselineLoaders.clear();
    for (const session of trackedSessions.values()) {
      clearSessionTerminalGraceTimer(session);
    }
    if (streamPhase === 'streaming') {
      terminateActiveStream('reset');
    }
    for (const [reqId] of [...trackedSessions.entries()]) {
      releaseTrackedSession(reqId, true);
    }
    trackedSessions.clear();
    clearPreviewState();
    confirmedAiConfigBinding = null;
    repoSlots.clear();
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
    discardPreview = false;
    activeDispatchState = null;
    repoId = null;
    submitting = false;
    refreshInFlight = false;
    activeCommitOperationId = null;
    lastHookEventSeq = 0;
    loadSlotIntoState(createEmptyRepoSlot());
  }

  return {
    get repoId() {
      return repoId;
    },
    get activeRepoId() {
      return repoId;
    },
    get windowId() {
      return windowId;
    },
    get repoGeneration() {
      return repoSwitchGeneration;
    },
    get subject() {
      return subject;
    },
    get body() {
      return body;
    },
    get draftRevision() {
      return draftRevision;
    },
    get noVerify() {
      return noVerify;
    },
    get amend() {
      return amend;
    },
    get amendBaseline(): AmendBaselineState | null {
      return amendBaseline;
    },
    get amendBaselineLoading() {
      return amendBaselineLoading;
    },
    get amendBaselineError() {
      return amendBaselineError;
    },
    get amendDraftModifiedFields(): Readonly<AmendDraftModifiedFields> {
      return { ...amendDraftModifiedFields };
    },
    get amendTargetConfirmationRequired() {
      return amendTargetConfirmationRequired;
    },
    get amendDriftedFromHeadOid() {
      return amendDriftedFromHeadOid;
    },
    get isAmendBaselineReady() {
      return isAmendBaselineReady;
    },
    get amendNotReadyReason() {
      return amendNotReadyReason;
    },
    get canAmendMessageOnlyNow() {
      return canAmendMessageOnlyNow;
    },
    get preAmendDraft(): Readonly<PreAmendDraftBackup> | null {
      return preAmendDraft === null ? null : { ...preAmendDraft };
    },
    get canAmendCurrentRepo() {
      return canAmendCurrentRepo;
    },
    get amendDisabledReason() {
      return amendDisabledReason;
    },
    get effectiveAiBaseOid() {
      return effectiveAiBaseOid;
    },
    get commitMode() {
      return commitMode;
    },
    get submitting() {
      return submitting;
    },
    get activeCommitOperationId() {
      return activeCommitOperationId;
    },
    get refreshInFlight() {
      return refreshInFlight;
    },
    get hookLogs(): readonly string[] {
      return hookLogs;
    },
    get lastError() {
      return lastError;
    },
    get lastCommitError() {
      return lastError;
    },
    get lastErrorStderr() {
      return lastErrorStderr;
    },
    get knownHeadOid() {
      return knownHeadOid;
    },
    get requiresRefreshReview() {
      return requiresRefreshReview;
    },
    get pendingLatestVersions() {
      return pendingLatestVersions;
    },
    get refreshedSnapshot() {
      return refreshedSnapshot;
    },
    get snapshotAppliedForReview() {
      return snapshotAppliedForReview;
    },
    get minRequiredStateVersion() {
      return minRequiredStateVersion;
    },
    get minRequiredIndexVersion() {
      return minRequiredIndexVersion;
    },
    get subjectLength() {
      return subjectLength;
    },
    get subjectOverLimit() {
      return subjectOverLimit;
    },
    get bodyMaxLineLength() {
      return bodyMaxLineLength;
    },
    get bodyOverLimit() {
      return bodyOverLimit;
    },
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
      return preGenerationDraft;
    },
    get manuallyEditedFields(): Readonly<AiManuallyEditedFields> {
      return manuallyEditedFields;
    },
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
    get discardPreview() {
      return discardPreview;
    },
    get activeDispatchState() {
      return activeDispatchState;
    },
    get requestTerminalHistorySize() {
      return requestTerminals.size;
    },
    get pendingBackendCancelCount() {
      return inFlightBackendCancelPromises.size;
    },
    get pendingTerminalGraceTimerCount() {
      let count = 0;
      for (const session of trackedSessions.values()) {
        if (session.terminalGraceTimer !== null) {
          count += 1;
        }
      }
      return count;
    },
    get confirmedAiConfigBinding(): Readonly<AiConfirmedConfigBinding> | null {
      return confirmedAiConfigBinding === null
        ? null
        : { ...confirmedAiConfigBinding };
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
    setSubject,
    setBody,
    updateDraft,
    setNoVerify,
    setAmend,
    toggleAmend,
    loadAmendBaseline,
    confirmAmendTarget,
    isAmendBaselineReadyFor,
    evaluateAmendAiReadiness,
    syncRepoRefs,
    reverifyAmendPushedRisk,
    clearAmendBaselineError,
    resolveAiBaseOid,
    syncRepoMetadata,
    setWindowId,
    setConfirmedAiConfigBinding,
    issueAiStreamIdentity,
    beginAiStream,
    startAiGeneration,
    regenerateAiCommitMessage,
    createSessionFrameHandler,
    applyStreamFrame,
    cancelAiStream,
    stopAiGeneration,
    retryCancelAiGeneration,
    getRequestTerminal,
    getRequestDispatchState,
    isPreviewDiscarded,
    getCancelStatus,
    getCancelLifecycle,
    subscribeAiLifecycle,
    adoptAiPreview,
    acceptPreview: adoptAiPreview,
    dismissAiPreview,
    replayStreamFrames,
    replayStreamFramesJson,
    appendHookLog,
    clearHookLogs,
    clearError,
    applyRefreshedSnapshot,
    acknowledgeSnapshotRefresh,
    confirmSnapshotRefresh: acknowledgeSnapshotRefresh,
    refreshLatestSnapshot,
    commit,
    cancelActiveCommit,
    switchRepo: resetForRepoSwitch,
    resetForRepoSwitch,
    onIndexVersionChanged,
    onHeadOidChanged,
    syncRepoSnapshot,
    closeRepo,
    dispose,
    reset,
  };
}

export type DraftStore = ReturnType<typeof createDraftStore>;

/** 全局默认提交草稿与流式预览 Store 单例 */
export const draftStore: DraftStore = createDraftStore();

/** AiControls 控制器输入源（通过 getter 兼容 Svelte 5 响应式 props 与独立单测） */
export interface AiControlsControllerSource {
  getStore: () => DraftStore;
  getActions?: () => ActionsStore | null | undefined;
  getSnapshot?: () => RepoSnapshot | null | undefined;
  getAiConfigured?: () => boolean;
  getAiUnconfiguredReason?: () => string | null | undefined;
  getAllowAmendWithoutStaged?: () => boolean;
  getIsBusy?: () => boolean;
  getPlatform?: () => AiShortcutPlatform | undefined;
  getTransport?: () => AiGenerationTransport | undefined;
  getApplyMode?: () => AiStreamApplyMode;
  getWindowId?: () => string | undefined;
  /** 可选提供当前已确认的 AI 配置绑定（缺省自动读取 DraftStore.confirmedAiConfigBinding，P0-07） */
  getAiConfigBinding?: () => AiConfirmedConfigBinding | null | undefined;
  onGenerateStart?: (request: AiGenerateCommitRequest) => void;
  onGenerateCancel?: (reason: AiStreamCancelReason) => void;
  onCancelError?: AiCancelErrorCallback;
}

/** AiControls 键盘快捷键裁决与分发结果 */
export interface AiControlsShortcutResult {
  handled: boolean;
  triggered: boolean;
  reason:
    | 'dispatched_via_actions'
    | 'triggered_directly'
    | 'already_handled'
    | 'unmatched'
    | 'ignored_repeat'
    | 'scope_mismatch'
    | 'already_streaming'
    | 'disabled';
  disabledReason?: string | null;
  handle?: AiGenerationHandle;
}

/** 记录已被处理的键盘事件对象，避免局部监听与全局动作分发对同一事件双触发 */
const handledAiShortcutEvents = new WeakSet<object>();

/** 创建 AiControls 组件与单测共用的按钮状态机、动作表注册及 Cmd/Ctrl+Shift+G 防双触发控制器 */
export function createAiControlsController(source: AiControlsControllerSource) {
  const lastActionHandleRef: { current: AiGenerationHandle | null } = { current: null };
  let lastSyncedStore: DraftStore | undefined = undefined;
  let lastSyncedIndexVersion: number | undefined = undefined;
  let lastSyncedHeadOid: string | null | undefined = undefined;
  let activeUnregisterAction: (() => void) | null = null;

  function resolveStore(): DraftStore {
    return source.getStore();
  }

  function resolveActions(): ActionsStore | null {
    const provided = source.getActions?.();
    return provided === undefined ? actionsStore : provided;
  }

  function resolveSnapshot(): RepoSnapshot | null | undefined {
    return source.getSnapshot?.();
  }

  function resolvePlatform(): AiShortcutPlatform {
    return source.getPlatform?.() ?? detectAiShortcutPlatform();
  }

  // P0-04：默认未配置（false），必须由真实设置与凭据就绪态显式开启，绝不静默回退默认外部服务
  function resolveAiConfigured(): boolean {
    return source.getAiConfigured?.() ?? false;
  }

  function resolveAllowAmendWithoutStaged(): boolean {
    return source.getAllowAmendWithoutStaged?.() ?? true;
  }

  function resolveIsBusy(): boolean {
    return source.getIsBusy?.() ?? false;
  }

  function resolveApplyMode(): AiStreamApplyMode {
    return source.getApplyMode?.() ?? 'preview';
  }

  function computeIsRepoMismatch(): boolean {
    const snap = resolveSnapshot();
    if (snap === undefined) {
      return false;
    }
    const snapRepoId = snap?.repoId ?? null;
    return resolveStore().repoId !== snapRepoId;
  }

  function computeHasStagedChanges(): boolean {
    const snap = resolveSnapshot();
    if (snap === undefined) {
      return true;
    }
    return snap?.allowedActions.hasStagedChanges ?? false;
  }

  function computeCanGenerateForMode(): boolean {
    const snap = resolveSnapshot();
    if (snap === undefined) {
      return true;
    }
    if (snap === null) {
      return false;
    }
    const store = resolveStore();
    if (store.amend && !store.evaluateAmendAiReadiness(snap).allowed) {
      return false;
    }
    if (snap.allowedActions.hasStagedChanges) {
      return true;
    }
    return (
      resolveAllowAmendWithoutStaged() &&
      store.amend &&
      snap.headKind !== 'Unborn' &&
      snap.conflictCount === 0 &&
      snap.operationKind === 'None' &&
      store.evaluateAmendAiReadiness(snap).allowed &&
      (store.amendBaseline === null || store.amendBaseline.canAmend)
    );
  }

  function computeDisabledReason(): string | null {
    const store = resolveStore();
    const snap = resolveSnapshot();

    if (store.submitting) {
      return '正在执行 Git 提交，请稍候';
    }
    if (store.amend && store.amendBaselineLoading) {
      return '正在加载 Amend 基准信息，请稍候';
    }
    if (resolveIsBusy()) {
      return '仓库正在执行其他写操作，请稍候';
    }
    if (computeIsRepoMismatch()) {
      return '正在同步当前仓库草稿绑定，请稍候';
    }
    if (snap === null || (snap === undefined && store.repoId === null)) {
      return '请先打开本地仓库后再使用 AI 生成';
    }
    if (!resolveAiConfigured()) {
      const custom = source.getAiUnconfiguredReason?.();
      return custom && custom.trim().length > 0
        ? custom.trim()
        : '尚未配置 AI 接口或 API Key，请先在设置中完成配置';
    }
    if (store.amend) {
      const amendAiReadiness = store.evaluateAmendAiReadiness(snap);
      if (!amendAiReadiness.allowed) {
        return (
          amendAiReadiness.reason ??
          'Amend 基准信息尚未就绪，请先重新加载并确认 Amend 目标后再使用 AI 生成'
        );
      }
    }
    if (snap !== undefined && snap !== null && !computeCanGenerateForMode()) {
      return '当前暂存区没有可生成的变更，请先暂存文件';
    }
    return null;
  }

  function buildActionContext(
    override?: Partial<ActionRuntimeContext>,
    eventTarget?: EventTarget | DomFocusElementLike | null,
  ): ActionRuntimeContext {
    const actions = resolveActions();
    const snap = resolveSnapshot();
    const store = resolveStore();
    const hasRepo =
      snap !== undefined
        ? snap !== null && store.repoId === snap.repoId
        : store.repoId !== null;
    const hasStaged = computeCanGenerateForMode();
    const hasUnstaged = snap
      ? snap.files.some((file) => file.worktreeStatus !== 'Unmodified')
      : false;

    // P1-17：仅在明确未传入焦点覆盖时，优先按真实 DOM 焦点或 actionsStore 焦点计算，绝不硬编码误判为 composer
    let resolvedScope: FocusScope;
    let resolvedTextInput: boolean;
    if (
      override?.focusScope !== undefined &&
      override?.isTextInputFocused !== undefined
    ) {
      resolvedScope = override.focusScope;
      resolvedTextInput = override.isTextInputFocused;
    } else {
      const hasDomFocus =
        eventTarget !== undefined ||
        (typeof document !== 'undefined' &&
          document.activeElement !== null &&
          document.activeElement.tagName !== 'BODY');
      if (hasDomFocus) {
        const domFocus = resolveDomFocusContext(
          eventTarget ?? null,
          actions?.activeFocusScope ?? 'global',
        );
        resolvedScope = override?.focusScope ?? domFocus.focusScope;
        resolvedTextInput =
          override?.isTextInputFocused ?? domFocus.isTextInputFocused;
      } else {
        resolvedScope = override?.focusScope ?? actions?.activeFocusScope ?? 'global';
        resolvedTextInput =
          override?.isTextInputFocused ?? actions?.isTextInputFocused ?? false;
      }
    }

    return {
      focusScope: resolvedScope,
      isTextInputFocused: resolvedTextInput,
      hasRepo: override?.hasRepo ?? hasRepo,
      hasSelection: override?.hasSelection ?? false,
      hasStagedChanges: override?.hasStagedChanges ?? hasStaged,
      hasUnstagedChanges: override?.hasUnstagedChanges ?? hasUnstaged,
      hasActiveOperation:
        override?.hasActiveOperation ??
        (snap !== null && snap !== undefined && snap.operationKind !== 'None'),
      hasUpstream: override?.hasUpstream ?? false,
      isBusy: override?.isBusy ?? (resolveIsBusy() || store.submitting),
    };
  }

  /** 释放旧 Store 绑定或组件销毁时，主动取消并清理所属在途 AI 请求（P1-16） */
  function releaseStoreBinding(
    targetStore: DraftStore | undefined = lastSyncedStore ?? resolveStore(),
    reason: AiStreamCancelReason = 'disposed',
  ): Promise<void> {
    if (targetStore === undefined) {
      return Promise.resolve();
    }
    if (targetStore.isGenerating) {
      return targetStore.stopAiGeneration(reason).then(() => undefined);
    }
    return Promise.resolve();
  }

  function syncSnapshot(snapshot: RepoSnapshot | null | undefined): void {
    const store = resolveStore();
    if (lastSyncedStore !== store) {
      // P1-16：换绑到新的 DraftStore 时，立即中止并清理旧 Store 残留的在途 AI 请求
      if (lastSyncedStore !== undefined && lastSyncedStore.isGenerating) {
        void lastSyncedStore.stopAiGeneration('repo_switch');
      }
      lastSyncedStore = store;
      lastSyncedIndexVersion = undefined;
      lastSyncedHeadOid = undefined;
    }

    const customWindowId = source.getWindowId?.();
    if (customWindowId && customWindowId.trim().length > 0) {
      store.setWindowId(customWindowId);
    }

    if (snapshot === undefined) {
      return;
    }
    const nextRepoId = snapshot?.repoId ?? null;
    const nextIndexVersion = snapshot?.indexVersion;
    const nextHeadOid = snapshot?.headOid ?? null;

    if (store.repoId !== nextRepoId) {
      store.resetForRepoSwitch(nextRepoId, nextIndexVersion ?? null, nextHeadOid);
      if (snapshot !== null) {
        store.syncRepoMetadata(snapshot);
      }
    } else if (snapshot !== null) {
      if (
        nextIndexVersion !== undefined &&
        lastSyncedIndexVersion !== undefined &&
        nextIndexVersion !== lastSyncedIndexVersion
      ) {
        store.onIndexVersionChanged(nextIndexVersion);
      } else if (nextIndexVersion !== undefined && lastSyncedIndexVersion === undefined) {
        store.syncRepoSnapshot(snapshot);
      }
      store.syncRepoMetadata(snapshot);
      // P1-14：即使 indexVersion 未变，只要 HEAD OID 变化也立即中止旧流并作废旧预览
      if (lastSyncedHeadOid === undefined || normalizeOid(nextHeadOid) !== normalizeOid(lastSyncedHeadOid)) {
        store.onHeadOidChanged(nextHeadOid);
      }
    }

    lastSyncedIndexVersion = nextIndexVersion;
    lastSyncedHeadOid = snapshot === null ? undefined : nextHeadOid;
  }

  function invokeGeneration(replaceActive: boolean): AiGenerationHandle {
    const store = resolveStore();
    const disabledReason = computeDisabledReason();
    if (disabledReason !== null) {
      return {
        started: false,
        skipReason: 'invalid_params',
        request: null,
        identity: null,
        done: Promise.resolve({
          requestId: null,
          operationId: null,
          terminal: 'rejected',
          reason: null,
          error: null,
          subject: store.subject,
          body: store.body,
        }),
      };
    }

    const snap = resolveSnapshot();
    const targetRepoId = snap?.repoId ?? store.repoId ?? '';
    const targetIndexVersion = snap?.indexVersion ?? 1;
    const targetBaseOid = store.resolveAiBaseOid(snap?.headOid ?? null);
    const targetWindowId = source.getWindowId?.();
    const activeBinding =
      source.getAiConfigBinding?.() ?? store.confirmedAiConfigBinding;

    const handle = store.startAiGeneration(
      {
        repoId: targetRepoId,
        indexVersion: targetIndexVersion,
        baseOid: targetBaseOid,
        commitMode: store.commitMode,
        applyMode: resolveApplyMode(),
        ...(targetWindowId !== undefined ? { windowId: targetWindowId } : {}),
        ...(activeBinding !== null && activeBinding !== undefined
          ? {
              configVersion: activeBinding.configVersion,
              expectedBaseUrl: activeBinding.expectedBaseUrl,
              expectedModel: activeBinding.expectedModel,
            }
          : {}),
      },
      {
        transport: source.getTransport?.(),
        replaceActive,
        onCancel: (_identity, reason) => {
          source.onGenerateCancel?.(reason);
        },
        onCancelError: source.onCancelError,
      },
    );

    if (handle.started && handle.request !== null) {
      source.onGenerateStart?.(handle.request);
    }

    return handle;
  }

  /** 启动一次新的 AI 生成（若当前已在流式生成中则忽略重复触发） */
  function startGenerate(): AiGenerationHandle {
    return invokeGeneration(false);
  }

  /** 重新生成：若当前正在流式生成中，先取消底层旧请求再以全新 requestId 启动新生成 */
  function regenerate(): AiGenerationHandle {
    return invokeGeneration(true);
  }

  /** 停止当前进行中的 AI 生成并返回结构化取消结果（10E P0-05 / P0-06） */
  function stop(
    reason: AiStreamCancelReason = 'user_cancel',
    options?: StopAiGenerationOptions,
  ): Promise<AiStopGenerationResult> {
    return resolveStore().stopAiGeneration(reason, options);
  }

  /** 显式重试指定或最近失败的底层取消请求（10E P0-05） */
  function retryCancel(requestId?: string): Promise<AiCancelRetryResult> {
    const store = resolveStore();
    const explicitId =
      requestId && requestId.trim().length > 0
        ? requestId.trim()
        : (store.lastCancelErrorRequestId ?? undefined);
    return store.retryCancelAiGeneration(explicitId);
  }

  /** 在 actionsStore 注册 `composer.ai_generate` 统一动作处理器，返回清理函数 */
  function mountActionHandler(): () => void {
    activeUnregisterAction?.();
    activeUnregisterAction = null;
    const actions = resolveActions();
    if (actions === null) {
      return () => {};
    }
    const unregister = actions.registerHandler(AI_GENERATE_ACTION_ID, () => {
      lastActionHandleRef.current = startGenerate();
    });
    activeUnregisterAction = unregister;
    return () => {
      if (activeUnregisterAction === unregister) {
        activeUnregisterAction = null;
      }
      unregister();
    };
  }

  /** 销毁控制器：注销动作处理器并主动取消所属在途 AI 请求（P1-16） */
  function dispose(): Promise<void> {
    activeUnregisterAction?.();
    activeUnregisterAction = null;
    const bound = lastSyncedStore ?? resolveStore();
    lastSyncedStore = undefined;
    lastSyncedIndexVersion = undefined;
    lastSyncedHeadOid = undefined;
    return releaseStoreBinding(bound, 'disposed');
  }

  /** 优先经由 actionsStore 统一分发生成动作，在动作波次尚未开放时回退至同一处理器执行 */
  async function triggerGenerate(
    ctxOverride?: Partial<ActionRuntimeContext>,
  ): Promise<AiGenerationHandle> {
    const store = resolveStore();
    if (store.isGenerating) {
      return startGenerate();
    }
    const disabledReason = computeDisabledReason();
    if (disabledReason !== null) {
      return startGenerate();
    }

    const actions = resolveActions();
    const ctx = buildActionContext(ctxOverride);
    if (actions !== null && actions.canExecute(AI_GENERATE_ACTION_ID, ctx)) {
      lastActionHandleRef.current = null;
      const result = await actions.dispatchAction(AI_GENERATE_ACTION_ID, ctx);
      if (result.executed && lastActionHandleRef.current !== null) {
        return lastActionHandleRef.current;
      }
    }

    return startGenerate();
  }

  /** 处理键盘快捷键 Cmd/Ctrl+Shift+G：依据真实 DOM 焦点与动作表作用域裁决，严防局部与全局双触发（P1-17） */
  async function handleKeyDown(
    event: AiKeyboardEventLike,
    ctxOverride?: Partial<ActionRuntimeContext>,
  ): Promise<AiControlsShortcutResult> {
    if (event.defaultPrevented === true || handledAiShortcutEvents.has(event)) {
      return {
        handled: false,
        triggered: false,
        reason: 'already_handled',
      };
    }

    const platform = resolvePlatform();
    if (!matchesAiGenerateShortcut(event, platform)) {
      return {
        handled: false,
        triggered: false,
        reason: 'unmatched',
      };
    }

    const actionDef = getActionById(AI_GENERATE_ACTION_ID);
    const ctx = buildActionContext(ctxOverride, event.target);
    if (actionDef !== undefined && !shouldInterceptShortcut(actionDef, ctx)) {
      return {
        handled: false,
        triggered: false,
        reason: 'scope_mismatch',
      };
    }

    if (event.repeat === true) {
      handledAiShortcutEvents.add(event);
      event.preventDefault?.();
      event.stopPropagation?.();
      return {
        handled: true,
        triggered: false,
        reason: 'ignored_repeat',
      };
    }

    const store = resolveStore();
    if (store.isGenerating) {
      handledAiShortcutEvents.add(event);
      event.preventDefault?.();
      event.stopPropagation?.();
      return {
        handled: true,
        triggered: false,
        reason: 'already_streaming',
      };
    }

    const disabledReason = computeDisabledReason();
    if (disabledReason !== null) {
      return {
        handled: false,
        triggered: false,
        reason: 'disabled',
        disabledReason,
      };
    }

    handledAiShortcutEvents.add(event);
    event.preventDefault?.();
    event.stopPropagation?.();

    const actions = resolveActions();
    if (actions !== null && actions.canExecute(AI_GENERATE_ACTION_ID, ctx)) {
      lastActionHandleRef.current = null;
      const dispatchRes = await actions.dispatchAction(AI_GENERATE_ACTION_ID, ctx);
      if (dispatchRes.executed) {
        const currentHandle = lastActionHandleRef.current as AiGenerationHandle | null;
        const dispatchedHandle = currentHandle ?? undefined;
        return {
          handled: true,
          triggered: dispatchedHandle?.started ?? true,
          reason: 'dispatched_via_actions',
          handle: dispatchedHandle,
        };
      }
    }

    const handle = startGenerate();
    return {
      handled: true,
      triggered: handle.started,
      reason: handle.started ? 'triggered_directly' : 'already_streaming',
      handle,
    };
  }

  return {
    get uiState(): AiControlsUiState {
      return resolveStore().aiUiState;
    },
    get isGenerating(): boolean {
      return resolveStore().isGenerating;
    },
    get shortcutLabel(): string {
      return getAiGenerateShortcutLabel(resolvePlatform());
    },
    get isRepoBindingMismatch(): boolean {
      return computeIsRepoMismatch();
    },
    get hasStagedChanges(): boolean {
      return computeHasStagedChanges();
    },
    get aiConfigured(): boolean {
      return resolveAiConfigured();
    },
    get generateDisabledReason(): string | null {
      return computeDisabledReason();
    },
    get canStartGenerate(): boolean {
      return !resolveStore().isGenerating && computeDisabledReason() === null;
    },
    get canRegenerate(): boolean {
      return computeDisabledReason() === null;
    },
    get canStop(): boolean {
      return resolveStore().isGenerating;
    },
    get sanitizedError(): AppError | null {
      return sanitizeAiError(resolveStore().streamError);
    },
    get errorGuidance(): string | null {
      return getAiErrorGuidance(sanitizeAiError(resolveStore().streamError));
    },
    get lastCancelError(): AppError | null {
      return sanitizeAiError(resolveStore().lastCancelError);
    },
    get lastCancelErrorRequestId(): string | null {
      return resolveStore().lastCancelErrorRequestId;
    },
    get activeCancelLifecycle(): AiCancelLifecycleEvent | null {
      const store = resolveStore();
      void store.cancelLifecycleVersion;
      const reqId = store.activeStream?.requestId ?? null;
      return reqId !== null ? store.getCancelLifecycle(reqId) : store.lastCancelLifecycle;
    },
    get statusText(): string {
      const store = resolveStore();
      void store.cancelLifecycleVersion;
      switch (store.aiUiState) {
        case 'generating':
          return store.streamProgressMessage
            ? `AI 生成中 · ${sanitizeAiErrorMessage(store.streamProgressMessage)}`
            : 'AI 流式生成中...';
        case 'completed':
          return store.previewInvalidated
            ? 'AI 预览已失效（请重新生成）'
            : 'AI 提交信息已生成';
        case 'cancelled': {
          const reqId = store.activeStream?.requestId ?? null;
          const lifecycle =
            reqId !== null ? store.getCancelLifecycle(reqId) : null;
          if (lifecycle?.phase === 'cancelling') {
            return '正在请求底层取消（已丢弃本地旧帧并保留原稿）...';
          }
          if (lifecycle?.phase === 'cancel_failed') {
            return '底层取消失败，请点击重试取消（本地已停止接收旧帧）';
          }
          return store.cancelledByManualEdit
            ? '已因手动编辑中止（保留当前手改内容）'
            : '已停止生成（已保留原提交草稿）';
        }
        case 'error':
          return 'AI 生成失败（已保留原提交草稿）';
        case 'idle':
          return '就绪';
      }
    },
    syncSnapshot,
    releaseStoreBinding,
    dispose,
    buildActionContext,
    startGenerate,
    regenerate,
    stop,
    retryCancel,
    mountActionHandler,
    triggerGenerate,
    handleKeyDown,
  };
}

export type AiControlsController = ReturnType<typeof createAiControlsController>;
