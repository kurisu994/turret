// 基于 Svelte 5 Runes 的提交编辑器状态库：按仓库隔离草稿与提交选项、严格分离用户草稿与 AI 流式预览、支持 50/72 软提示、Hook 实时输出与防串仓/乱序保护

import {
  IPC_COMMANDS,
  getIpcTransportAdapter,
  invokeCommand,
  isCommandError,
  isTauriRuntime,
  listenIpcEvent,
  normalizeCommandError,
  type CommandError,
  type CommitRequest,
  type IpcStreamFrame,
  type RepoSnapshot,
  type UnlistenFn,
} from '$lib/ipc';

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
}

/** AI 流式预览生命周期状态 */
export type AiStreamPhase = 'idle' | 'streaming' | 'completed' | 'failed' | 'cancelled';

/** AI 流式生成中止或预览失效原因 */
export type AiStreamCancelReason =
  | 'manual_edit'
  | 'user_cancel'
  | 'repo_switch'
  | 'index_changed'
  | 'amend_toggled'
  | 'adopted'
  | 'dismissed'
  | 'superseded'
  | 'reset';

/** 冻结单次 AI 流式请求的完整身份三元组与草稿修订号 */
export interface AiStreamIdentity {
  requestId: string;
  operationId: string;
  repoId: string;
  indexVersion: number;
  draftRevision: number;
}

/** 喂入流式帧时可选传入的当前外部仓库/暂存/会话代际上下文 */
export interface AiStreamFrameContext {
  currentRepoId?: string | null;
  currentIndexVersion?: number;
  currentDraftRevision?: number;
  sessionGeneration?: number;
}

/** 流式取消回调签名 */
export type AiStreamCancelCallback = (
  identity: AiStreamIdentity,
  reason: AiStreamCancelReason,
) => void | Promise<void>;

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

/** 提交调用可选扩展项 */
export interface DraftCommitOptions {
  refreshSnapshot?: SnapshotRefresher;
  onSnapshotRefreshed?: SnapshotApplier;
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

/** createDraftStore 初始化选项 */
export interface CreateDraftStoreOptions {
  repoId?: string | null;
  indexVersion?: number | null;
  initialSubject?: string;
  initialBody?: string;
  initialDraftRevision?: number;
  refreshSnapshot?: SnapshotRefresher;
  onSnapshotRefreshed?: SnapshotApplier;
}

/** 单个仓库的隔离草稿与提交状态槽 */
interface RepoDraftSlot {
  subject: string;
  body: string;
  draftRevision: number;
  noVerify: boolean;
  amend: boolean;
  hookLogs: string[];
  lastError: AppError | null;
  lastErrorStderr: string | null;
  knownIndexVersion: number | null;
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
    hookLogs: [],
    lastError: null,
    lastErrorStderr: null,
    knownIndexVersion: null,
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

  // 按 repoId 独立维护各仓库草稿槽与提交诊断状态，切仓 A->B->A 绝不串仓也绝不丢稿
  const repoSlots = new Map<string, RepoDraftSlot>();

  // ── 当前激活仓库的用户草稿与提交状态（与 AI 流式预览严格隔离） ──
  let repoId = $state<string | null>(initialRepoId);
  let subject = $state<string>(initialSubject);
  let body = $state<string>(initialBody);
  let draftRevision = $state<number>(initialDraftRevision);
  let noVerify = $state<boolean>(false);
  let amend = $state<boolean>(false);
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
  let streamBuffer = $state<string>('');
  let previewSubject = $state<string>('');
  let previewBody = $state<string>('');
  let lastSeq = $state<number>(0);
  let terminalSeen = $state<boolean>(false);
  let streamError = $state<AppError | null>(null);
  let cancelledByManualEdit = $state<boolean>(false);
  let previewInvalidated = $state<boolean>(false);
  let previewInvalidReason = $state<AiStreamCancelReason | null>(null);
  let activeStreamAmend = $state<boolean>(false);
  let streamSessionGeneration = $state<number>(0);

  // 内部代际、已消费请求集合与取消句柄（隔离跨仓在途提交、旧快照刷新与旧 AI 会话帧）
  let knownIndexVersion = $state<number | null>(initialIndexVersion);
  let onCancelStream: AiStreamCancelCallback | null = null;
  let repoSwitchGeneration = $state<number>(1);
  let activeStreamSessionGen = 0;
  let commitOpCounter = 0;
  let aiIdentityCounter = 0;
  let activeCommitOperationId: string | null = null;
  let lastHookEventSeq = 0;
  const seenRequestIds = new Set<string>();

  if (initialRepoId !== null) {
    repoSlots.set(
      initialRepoId,
      createEmptyRepoSlot({
        subject: initialSubject,
        body: initialBody,
        draftRevision: initialDraftRevision,
        knownIndexVersion: initialIndexVersion,
      }),
    );
  }

  // ── 50/72 软提示派生值（仅提示，绝不截断） ──
  const subjectLength = $derived<number>(countCodePoints(subject));
  const subjectOverLimit = $derived<boolean>(subjectLength > SUBJECT_SOFT_LIMIT);
  const bodyMaxLineLength = $derived<number>(computeBodyMaxLineLength(body));
  const bodyOverLimit = $derived<boolean>(bodyMaxLineLength > BODY_LINE_SOFT_LIMIT);

  // ── AI 预览是否处于可安全采纳的有效态（取消、失败、手改、indexVersion/mode 漂移或换仓均禁止采纳） ──
  const hasPreviewText = $derived<boolean>(
    previewSubject.trim().length > 0 ||
      previewBody.trim().length > 0 ||
      streamBuffer.trim().length > 0,
  );
  const canAdoptPreview = $derived<boolean>(
    !previewInvalidated &&
      activeStream !== null &&
      (streamPhase === 'completed' || streamPhase === 'streaming') &&
      hasPreviewText &&
      (repoId === null || activeStream.repoId === repoId) &&
      (knownIndexVersion === null || activeStream.indexVersion === knownIndexVersion) &&
      activeStream.draftRevision === draftRevision &&
      activeStreamAmend === amend,
  );

  /** 将当前激活仓库的草稿与提交选项状态写回对应槽位 */
  function persistCurrentSlot(): void {
    if (repoId === null) {
      return;
    }
    repoSlots.set(repoId, {
      subject,
      body,
      draftRevision,
      noVerify,
      amend,
      hookLogs: [...hookLogs],
      lastError,
      lastErrorStderr,
      knownIndexVersion,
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
    hookLogs = [...slot.hookLogs];
    lastError = slot.lastError;
    lastErrorStderr = slot.lastErrorStderr;
    knownIndexVersion = slot.knownIndexVersion;
    requiresRefreshReview = slot.requiresRefreshReview;
    pendingLatestVersions =
      slot.pendingLatestVersions === null ? null : { ...slot.pendingLatestVersions };
    refreshedSnapshot = slot.refreshedSnapshot;
    snapshotAppliedForReview = slot.snapshotAppliedForReview;
    minRequiredStateVersion = slot.minRequiredStateVersion;
    minRequiredIndexVersion = slot.minRequiredIndexVersion;
  }

  function createCommitOperationId(targetRepoId: string): string {
    commitOpCounter += 1;
    return `op-commit-${targetRepoId}-${repoSwitchGeneration}-${commitOpCounter}`;
  }

  /** 签发全新的全局唯一 AI 流式请求身份（杜绝重复使用旧 requestId / operationId） */
  function issueAiStreamIdentity(params: {
    repoId?: string;
    indexVersion: number;
    draftRevision?: number;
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
    aiIdentityCounter += 1;
    const suffix = `${targetRepoId}-${repoSwitchGeneration}-${streamSessionGeneration + 1}-${aiIdentityCounter}`;
    return {
      requestId: `ai-req-${suffix}`,
      operationId: `op-ai-${suffix}`,
      repoId: targetRepoId,
      indexVersion: params.indexVersion,
      draftRevision: targetRevision,
    };
  }

  /** 立即中止当前进行中的 AI 流、使当前本地会话代际失效并触发外部取消回调 */
  function terminateActiveStream(reason: AiStreamCancelReason): void {
    const prevIdentity = activeStream;
    const cancelCb = onCancelStream;
    const wasStreaming = streamPhase === 'streaming' && !terminalSeen;

    onCancelStream = null;
    activeStreamSessionGen = 0;

    if (wasStreaming) {
      streamPhase = 'cancelled';
      terminalSeen = true;
      previewInvalidated = true;
      previewInvalidReason = reason;
      if (reason === 'manual_edit') {
        cancelledByManualEdit = true;
      }
      if (prevIdentity !== null && cancelCb !== null) {
        void cancelCb(prevIdentity, reason);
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
      terminalSeen = true;
      activeStreamSessionGen = 0;
      previewInvalidated = true;
      previewInvalidReason = reason;
      onCancelStream = null;
    }
  }

  /** 清空全部 AI 流式预览状态（不触碰用户草稿） */
  function clearPreviewState(): void {
    streamPhase = 'idle';
    activeStream = null;
    streamBuffer = '';
    previewSubject = '';
    previewBody = '';
    lastSeq = 0;
    terminalSeen = false;
    streamError = null;
    cancelledByManualEdit = false;
    previewInvalidated = false;
    previewInvalidReason = null;
    activeStreamAmend = amend;
    activeStreamSessionGen = 0;
    onCancelStream = null;
  }

  /** 更新提交标题（完整保留原文绝不截断，递增草稿修订号；触发手动编辑优先中止/失效当前 AI 预览） */
  function setSubject(value: string): void {
    subject = value;
    draftRevision += 1;
    if (streamPhase === 'streaming') {
      terminateActiveStream('manual_edit');
    } else if (activeStream !== null || streamPhase === 'completed') {
      invalidateExistingPreview('manual_edit');
    }
    persistCurrentSlot();
  }

  /** 更新提交正文（完整保留原文绝不截断，递增草稿修订号；触发手动编辑优先中止/失效当前 AI 预览） */
  function setBody(value: string): void {
    body = value;
    draftRevision += 1;
    if (streamPhase === 'streaming') {
      terminateActiveStream('manual_edit');
    } else if (activeStream !== null || streamPhase === 'completed') {
      invalidateExistingPreview('manual_edit');
    }
    persistCurrentSlot();
  }

  /** 原子更新标题与/或正文（绝不截断，触发手动编辑优先策略） */
  function updateDraft(patch: DraftUpdatePatch): void {
    if (patch.subject === undefined && patch.body === undefined) {
      return;
    }
    if (patch.subject !== undefined) {
      subject = patch.subject;
    }
    if (patch.body !== undefined) {
      body = patch.body;
    }
    draftRevision += 1;
    if (streamPhase === 'streaming') {
      terminateActiveStream('manual_edit');
    } else if (activeStream !== null || streamPhase === 'completed') {
      invalidateExistingPreview('manual_edit');
    }
    persistCurrentSlot();
  }

  /** 切换 `--no-verify` 跳过客户端可跳过钩子标志（按仓库槽独立隔离） */
  function setNoVerify(value: boolean): void {
    noVerify = value;
    persistCurrentSlot();
  }

  /** 切换 `--amend` 标志（按仓库槽独立隔离）；切换时立即中止或作废 AI 预览防止模式错配 */
  function setAmend(value: boolean): void {
    if (amend === value) {
      return;
    }
    amend = value;
    invalidateExistingPreview('amend_toggled');
    persistCurrentSlot();
  }

  /** 开启新的 AI 流式预览会话（不清空用户原草稿；递增本地会话代际并拒绝复用历史 requestId） */
  function beginAiStream(
    identity: AiStreamIdentity,
    onCancel?: AiStreamCancelCallback,
  ): boolean {
    if (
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
    if (knownIndexVersion !== null && identity.indexVersion < knownIndexVersion) {
      return false;
    }
    if (identity.draftRevision !== draftRevision) {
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
    seenRequestIds.add(identity.requestId);

    activeStream = {
      requestId: identity.requestId,
      operationId: identity.operationId,
      repoId: identity.repoId,
      indexVersion: identity.indexVersion,
      draftRevision: identity.draftRevision,
    };
    activeStreamAmend = amend;
    streamPhase = 'streaming';
    streamBuffer = '';
    previewSubject = '';
    previewBody = '';
    lastSeq = 0;
    terminalSeen = false;
    streamError = null;
    cancelledByManualEdit = false;
    previewInvalidated = false;
    previewInvalidReason = null;
    onCancelStream = onCancel ?? null;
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
    if (
      activeStream === null ||
      streamPhase !== 'streaming' ||
      terminalSeen ||
      activeStreamSessionGen <= 0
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
    if (
      context?.currentRepoId !== undefined &&
      context.currentRepoId !== activeStream.repoId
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

    if (frame.seq <= lastSeq) {
      return false;
    }

    lastSeq = frame.seq;

    switch (frame.kind) {
      case 'progress':
        return true;

      case 'delta': {
        streamBuffer += frame.chunk;
        const parsed = parseCommitMessagePreview(streamBuffer);
        previewSubject = parsed.subject;
        previewBody = parsed.body;
        return true;
      }

      case 'completed':
        terminalSeen = true;
        streamPhase = 'completed';
        activeStreamSessionGen = 0;
        onCancelStream = null;
        return true;

      case 'failed':
        terminalSeen = true;
        streamPhase = 'failed';
        streamError = normalizeCommandError(frame.error);
        previewInvalidated = true;
        previewInvalidReason = null;
        activeStreamSessionGen = 0;
        onCancelStream = null;
        return true;

      case 'cancelled':
        terminalSeen = true;
        streamPhase = 'cancelled';
        previewInvalidated = true;
        previewInvalidReason = 'user_cancel';
        activeStreamSessionGen = 0;
        onCancelStream = null;
        return true;
    }
  }

  /** 主动中止进行中的 AI 流式预览（保留用户草稿与已收预览文本，同时禁止采纳该已取消预览） */
  function cancelAiStream(reason: AiStreamCancelReason = 'user_cancel'): void {
    terminateActiveStream(reason);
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
    hookLogs = [...hookLogs, event.line];
    persistCurrentSlot();
    return true;
  }

  /** 向当前仓库槽的 Hook 活动日志追加实时输出行 */
  function appendHookLog(line: string): void {
    hookLogs = [...hookLogs, line];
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

    try {
      const nextSnapshot = await executor(request);

      // P1-12：在途提交期间若发生切仓、重置或返回错仓快照，明确返回 stale=true 且绝不携带旧仓成功结果
      if (
        capturedGeneration !== repoSwitchGeneration ||
        repoId !== capturedRepoId ||
        nextSnapshot.repoId !== capturedRepoId
      ) {
        return {
          ok: false,
          stale: true,
          snapshot: null,
          error: null,
          request,
        };
      }

      submitting = false;
      subject = '';
      body = '';
      amend = false;
      noVerify = false;
      lastError = null;
      lastErrorStderr = null;
      requiresRefreshReview = false;
      pendingLatestVersions = null;
      snapshotAppliedForReview = false;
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
      draftRevision += 1;
      onIndexVersionChanged(nextSnapshot.indexVersion);
      persistCurrentSlot();

      return {
        ok: true,
        stale: false,
        snapshot: nextSnapshot,
        error: null,
        request,
      };
    } catch (err) {
      const normalized = normalizeCommandError(err);

      // P1-12：在途失败若已切换仓库或代际变化，明确标记 stale=true，绝不污染当前激活仓库
      if (capturedGeneration !== repoSwitchGeneration || repoId !== capturedRepoId) {
        return {
          ok: false,
          stale: true,
          snapshot: null,
          error: null,
          request,
        };
      }

      lastError = normalized;

      const stderrText = extractErrorStderr(normalized);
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
      if (isStaleError || isHookError) {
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
              return {
                ok: false,
                stale: true,
                snapshot: null,
                error: null,
                request,
                refreshedSnapshot: null,
              };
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
              return {
                ok: false,
                stale: true,
                snapshot: null,
                error: null,
                request,
                refreshedSnapshot: null,
              };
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
      return {
        ok: false,
        stale: false,
        snapshot: null,
        error: normalized,
        request,
        refreshedSnapshot: refreshedSnap,
      };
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
    }
  }

  /** 切换仓库时封存原仓独立草稿槽并恢复目标仓草稿槽，同时立即作废进行中的流式预览与旧仓在途提交 */
  function resetForRepoSwitch(
    newRepoId: string | null,
    nextIndexVersion?: number | null,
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
      return;
    }

    // 先保存当前激活仓库的完整草稿与提交选项，确保 A->B->A 零丢稿且绝不串仓
    persistCurrentSlot();

    repoSwitchGeneration += 1;
    if (streamPhase === 'streaming') {
      terminateActiveStream('repo_switch');
    } else if (activeStream !== null || streamPhase !== 'idle') {
      invalidateExistingPreview('repo_switch');
    }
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

    let targetSlot = repoSlots.get(newRepoId);
    if (targetSlot === undefined) {
      targetSlot = createEmptyRepoSlot({
        knownIndexVersion: isFiniteNumber(nextIndexVersion) ? nextIndexVersion : null,
      });
      repoSlots.set(newRepoId, targetSlot);
    }

    loadSlotIntoState(targetSlot);
    if (isFiniteNumber(nextIndexVersion)) {
      knownIndexVersion = nextIndexVersion;
      persistCurrentSlot();
    }
  }

  /** 暂存区 indexVersion 变化时立即使旧版 AI 流式预览失效（不可再采纳，不触碰用户草稿） */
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

  /** 完整重置全部仓库草稿槽、请求历史与流式预览状态 */
  function reset(): void {
    repoSwitchGeneration += 1;
    streamSessionGeneration += 1;
    if (streamPhase === 'streaming') {
      terminateActiveStream('reset');
    }
    clearPreviewState();
    repoSlots.clear();
    seenRequestIds.clear();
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
    get submitting() {
      return submitting;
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
    get activeStream() {
      return activeStream;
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
    issueAiStreamIdentity,
    beginAiStream,
    createSessionFrameHandler,
    applyStreamFrame,
    cancelAiStream,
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
    switchRepo: resetForRepoSwitch,
    resetForRepoSwitch,
    onIndexVersionChanged,
    reset,
  };
}

export type DraftStore = ReturnType<typeof createDraftStore>;

/** 全局默认提交草稿与流式预览 Store 单例 */
export const draftStore: DraftStore = createDraftStore();
