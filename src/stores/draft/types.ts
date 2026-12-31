// 提交草稿 Store 的公共常量、通用错误与提交/Amend 契约类型

import type {
  CommandError,
  CommitRequest,
  HeadKind,
  RepoSnapshot,
} from '$lib/ipc';
import type {
  AmendBaselineRequest,
  AmendBaselineResponse,
} from '$lib/ipc_m11';
import type { AiCancelErrorCallback, AiGenerationTransport } from './ai-types';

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

/** 结构化快照刷新结果：允许主壳重扫控制器显式回报接纳裁决，防止未获接纳或已由控制器处理的快照被重复应用（R5-P1-02） */
export interface SnapshotRefreshOutcome {
  readonly snapshot: RepoSnapshot;
  /** 本次重扫快照是否已获主壳接纳（false 表示已拒收，绝不作为已刷新快照回传上层） */
  readonly applied: boolean;
  /** 本次重扫是否属于过期会话 */
  readonly staleSession?: boolean;
  /** 快照是否已由重扫控制器直接完成主壳应用（为 true 时不再重复触发 onSnapshotRefreshed） */
  readonly alreadyHandledByController?: boolean;
}

/** 可注入的最新仓库快照拉取器（默认直连后端 `repo_get_snapshot`，亦支持返回结构化裁决结果） */
export type SnapshotRefresher = (
  repoId: string,
) => Promise<RepoSnapshot | SnapshotRefreshOutcome | null>;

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
