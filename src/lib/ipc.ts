// 跨边界 IPC 类型契约、命令注册表、安全 Channel 封装与双环境适配器

import type {
  AmendBaselineRequest,
  AmendBaselineResponse,
  BookmarkMutationRequest,
  BookmarkStoreSnapshot,
  BranchCreateRequest,
  BranchDeleteRequest,
  BranchOperationResponse,
  BranchRenameRequest,
  CheckoutRefRequest,
  CloneCancelRequest,
  CloneCancelResponse,
  CloneRepoRequest,
  CloneRepoResponse,
  CommitDetailRequest,
  CommitDetailResponse,
  CommitHistoryPage,
  CommitHistoryRequest,
  FetchRequest,
  InitRepoRequest,
  InitRepoResponse,
  ListRefsRequest,
  MergeBranchRequest,
  PullRequest,
  PushRequest,
  RebaseBranchRequest,
  RefTreeSnapshot,
  RepoIdentityRequest,
  RepoIdentitySnapshot,
  RepoIdentityUpdateRequest,
  RepoIdentityUpdateResponse,
  SyncOperationResponse,
  WindowFocusRequest,
  WindowFocusResponse,
} from './ipc_m11';

/** 目标操作系统标识 */
export type PlatformTarget = 'windows' | 'macos' | 'linux';

/** 后端细分结构化错误码 */
export type CommandErrorCode =
  | 'NotImplemented'
  | 'ExternalLock'
  | 'StaleState'
  | 'RepoConflict'
  | 'AuthFailed'
  | 'HookFailed'
  | 'GitCliFailed'
  | 'Cancelled'
  | 'InvalidInput'
  | 'IoError'
  | 'SerializationError'
  | 'Internal';

const COMMAND_ERROR_CODES: ReadonlySet<CommandErrorCode> = new Set<CommandErrorCode>([
  'NotImplemented',
  'ExternalLock',
  'StaleState',
  'RepoConflict',
  'AuthFailed',
  'HookFailed',
  'GitCliFailed',
  'Cancelled',
  'InvalidInput',
  'IoError',
  'SerializationError',
  'Internal',
]);

/** 前后端统一的 IPC 结构化错误 */
export interface CommandError {
  code: CommandErrorCode;
  message: string;
  retryable: boolean;
  details: unknown | null;
  operationId?: string;
  latestStateVersion?: number;
  latestIndexVersion?: number;
}

/** 判定未知异常是否为冻结的 CommandError 结构 */
export function isCommandError(err: unknown): err is CommandError {
  if (err === null || typeof err !== 'object') {
    return false;
  }

  const candidate = err as Record<string, unknown>;
  if (
    typeof candidate.code !== 'string' ||
    !COMMAND_ERROR_CODES.has(candidate.code as CommandErrorCode)
  ) {
    return false;
  }

  if (typeof candidate.message !== 'string') {
    return false;
  }

  if (typeof candidate.retryable !== 'boolean') {
    return false;
  }

  if (!('details' in candidate)) {
    return false;
  }

  if (
    candidate.operationId !== undefined &&
    typeof candidate.operationId !== 'string'
  ) {
    return false;
  }

  if (
    candidate.latestStateVersion !== undefined &&
    typeof candidate.latestStateVersion !== 'number'
  ) {
    return false;
  }

  if (
    candidate.latestIndexVersion !== undefined &&
    typeof candidate.latestIndexVersion !== 'number'
  ) {
    return false;
  }

  return true;
}

/** 将任意拒绝值（对象、JSON 字符串、Error、未知值）归一化为 CommandError */
export function normalizeCommandError(err: unknown): CommandError {
  if (isCommandError(err)) {
    return err;
  }

  if (typeof err === 'string') {
    try {
      const parsed: unknown = JSON.parse(err);
      if (isCommandError(parsed)) {
        return parsed;
      }
    } catch {
      // 非 JSON 字符串按普通消息兜底
    }

    return {
      code: 'Internal',
      message: err.length > 0 ? err : 'Unknown IPC error',
      retryable: false,
      details: null,
    };
  }

  if (err instanceof Error) {
    try {
      const parsed: unknown = JSON.parse(err.message);
      if (isCommandError(parsed)) {
        return parsed;
      }
    } catch {
      // 非 JSON Error.message 按常规异常处理
    }

    return {
      code: 'Internal',
      message: err.message.length > 0 ? err.message : err.name,
      retryable: false,
      details: { name: err.name },
    };
  }

  return {
    code: 'Internal',
    message: err === undefined || err === null ? 'Unknown IPC error' : String(err),
    retryable: false,
    details: err ?? null,
  };
}

/** 仓库 HEAD 状态类型 */
export type HeadKind = 'Normal' | 'Unborn' | 'Detached';

/** 仓库进行中操作状态类型 */
export type RepoOperationKind =
  | 'None'
  | 'Merging'
  | 'Rebasing'
  | 'CherryPicking'
  | 'Reverting';

/** 单侧文件变更状态 */
export type FileChangeStatus =
  | 'Unmodified'
  | 'Untracked'
  | 'Added'
  | 'Modified'
  | 'Deleted'
  | 'Renamed'
  | 'Copied'
  | 'TypeChanged'
  | 'Conflicted';

/** 独立区分暂存区与工作区状态的文件条目 */
export interface FileStatusEntry {
  repoPath: string;
  displayPath: string;
  indexStatus: FileChangeStatus;
  worktreeStatus: FileChangeStatus;
  oldPath: string | null;
  isConflicted: boolean;
}

/** 当前状态下允许执行的操作能力集合（hasStagedChanges 与 canCommit 显式分离） */
export interface AllowedActions {
  hasStagedChanges: boolean;
  canCommit: boolean;
  canStage: boolean;
  canUnstage: boolean;
  canContinueOperation: boolean;
  canSkipOperation: boolean;
  canAbortOperation: boolean;
  canCreateBranchAtHead: boolean;
}

/** 单调版本化的仓库状态快照 */
export interface RepoSnapshot {
  repoId: string;
  worktreePath: string;
  gitDirPath: string;
  stateVersion: number;
  indexVersion: number;
  headKind: HeadKind;
  headBranch: string | null;
  headOid: string | null;
  operationKind: RepoOperationKind;
  operationStep: number | null;
  operationTotal: number | null;
  conflictCount: number;
  conflictedPaths: string[];
  files: FileStatusEntry[];
  allowedActions: AllowedActions;
}

/** 窗口类型 */
export type WindowKind = 'main' | 'bookmarks';

/** 窗口与三栏/Working Copy 分割布局持久化快照 */
export interface LayoutSnapshot {
  version: number;
  repoId: string | null;
  windowKind: WindowKind;
  displayId: string | null;
  x: number;
  y: number;
  width: number;
  height: number;
  sidebarWidth: number;
  rightPanelWidth: number;
  sidebarRatio: number;
  middleRatio: number;
  rightRatio: number;
  workingCopyComposerRatio: number;
  /** 可选单调递增写入序号，用于后端拒绝乱序旧保存覆盖新保存（默认布局不序列化以保持黄金契约兼容） */
  writeSequence?: number;
  /** 可选写入方窗口或 Store 实例唯一标识（多窗口乐观并发控制；默认布局不序列化以保持黄金契约兼容） */
  writerId?: string;
  /** 可选单调写入代次（跨窗口接管时严格递增；默认布局不序列化以保持黄金契约兼容） */
  writeEpoch?: number;
  /** 可选声明写入前读取/确认的基线写入方标识（P0-10 CAS 基线版本校验；默认布局不序列化） */
  expectedBaseWriterId?: string;
  /** 可选声明写入前读取/确认的基线写入代次（P0-10 CAS 基线版本校验；默认布局不序列化） */
  expectedBaseEpoch?: number;
  /** 可选声明写入前读取/确认的基线写入序号（P0-10 CAS 基线版本校验；默认布局不序列化） */
  expectedBaseSequence?: number;
}

/** 前后端同源冻结的主窗口默认布局常量 */
export const DEFAULT_MAIN_LAYOUT: LayoutSnapshot = {
  version: 1,
  repoId: null,
  windowKind: 'main',
  displayId: null,
  x: 0,
  y: 0,
  width: 1280,
  height: 800,
  sidebarWidth: 240,
  rightPanelWidth: 480,
  sidebarRatio: 0.1875,
  middleRatio: 0.4375,
  rightRatio: 0.375,
  workingCopyComposerRatio: 0.28,
};

/** 窗口与三栏最小宽度及分隔线总宽冻结常量 */
export const MIN_WINDOW_WIDTH = 900;
export const MIN_SIDEBAR_WIDTH = 160;
export const MIN_MIDDLE_WIDTH = 280;
export const MIN_RIGHT_PANEL_WIDTH = 260;
export const SPLITTER_TOTAL_WIDTH = 2;

/** 三栏像素宽度换算结果 */
export interface LayoutColumnWidths {
  sidebarWidth: number;
  middleWidth: number;
  rightWidth: number;
  splitterWidth: number;
}

/** 校验三栏比例和为 1.0 并按视口宽度换算且钳位最小列宽，保证总宽精确对齐 */
export function resolveLayoutColumnWidths(
  layout: LayoutSnapshot,
  viewportWidth: number = layout.width,
): LayoutColumnWidths {
  if (
    typeof viewportWidth !== 'number' ||
    !Number.isFinite(viewportWidth) ||
    viewportWidth < 0
  ) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: `Invalid viewportWidth: ${String(viewportWidth)}`,
      retryable: false,
      details: { viewportWidth },
    };
    throw err;
  }

  const { sidebarRatio, middleRatio, rightRatio } = layout;
  const ratiosValid =
    typeof sidebarRatio === 'number' &&
    typeof middleRatio === 'number' &&
    typeof rightRatio === 'number' &&
    Number.isFinite(sidebarRatio) &&
    Number.isFinite(middleRatio) &&
    Number.isFinite(rightRatio) &&
    sidebarRatio > 0 &&
    middleRatio > 0 &&
    rightRatio > 0 &&
    Math.abs(sidebarRatio + middleRatio + rightRatio - 1.0) <= 1e-6;

  if (!ratiosValid) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: 'Layout ratios must be positive finite numbers summing to 1.0.',
      retryable: false,
      details: { sidebarRatio, middleRatio, rightRatio },
    };
    throw err;
  }

  const minTotalWidth =
    MIN_SIDEBAR_WIDTH +
    MIN_MIDDLE_WIDTH +
    MIN_RIGHT_PANEL_WIDTH +
    SPLITTER_TOTAL_WIDTH;
  const effectiveViewport = Math.max(Math.round(viewportWidth), minTotalWidth);
  const available = effectiveViewport - SPLITTER_TOTAL_WIDTH;

  let sidebarWidth = Math.max(
    MIN_SIDEBAR_WIDTH,
    Math.round(available * sidebarRatio),
  );
  let rightWidth = Math.max(
    MIN_RIGHT_PANEL_WIDTH,
    Math.round(available * rightRatio),
  );
  let middleWidth = Math.max(
    MIN_MIDDLE_WIDTH,
    available - sidebarWidth - rightWidth,
  );

  const excess = sidebarWidth + middleWidth + rightWidth - available;
  if (excess > 0) {
    const sidebarSlack = sidebarWidth - MIN_SIDEBAR_WIDTH;
    const middleSlack = middleWidth - MIN_MIDDLE_WIDTH;
    const rightSlack = rightWidth - MIN_RIGHT_PANEL_WIDTH;
    const totalSlack = sidebarSlack + middleSlack + rightSlack;

    if (totalSlack > 0) {
      sidebarWidth -= Math.min(
        sidebarSlack,
        Math.floor((excess * sidebarSlack) / totalSlack),
      );
      middleWidth -= Math.min(
        middleSlack,
        Math.floor((excess * middleSlack) / totalSlack),
      );
      rightWidth -= Math.min(
        rightSlack,
        Math.floor((excess * rightSlack) / totalSlack),
      );

      let remaining = sidebarWidth + middleWidth + rightWidth - available;
      while (remaining > 0) {
        if (middleWidth > MIN_MIDDLE_WIDTH && remaining > 0) {
          middleWidth -= 1;
          remaining -= 1;
        }
        if (rightWidth > MIN_RIGHT_PANEL_WIDTH && remaining > 0) {
          rightWidth -= 1;
          remaining -= 1;
        }
        if (sidebarWidth > MIN_SIDEBAR_WIDTH && remaining > 0) {
          sidebarWidth -= 1;
          remaining -= 1;
        }
      }
    }
  }

  return {
    sidebarWidth,
    middleWidth,
    rightWidth,
    splitterWidth: SPLITTER_TOTAL_WIDTH,
  };
}

/** Diff 载体类型 */
export type DiffKind = 'Text' | 'Image' | 'ModeOnly' | 'RenameOnly' | 'Binary';

/** Diff 对比基准 */
export type DiffBasis = 'Unstaged' | 'Staged' | 'Commit';

/** Diff 触发摘要模式的维度原因 */
export type DiffTruncatedReason = 'MaxLines' | 'MaxBytes' | 'MaxLineChars';

/** 文本 Diff 行类型 */
export type DiffLineKind = 'Context' | 'Addition' | 'Deletion' | 'NoNewline';

/** 文本 Diff 单行结构（含旧新行号与稳定 hunkId） */
export interface DiffLine {
  kind: DiffLineKind;
  hunkId: string;
  oldLineNumber: number | null;
  newLineNumber: number | null;
  content: string;
}

/** 分块切片定位元信息 */
export interface DiffChunkSlice {
  hunkId: string;
  hunkIndex: number;
  chunkIndex: number;
  totalChunks: number;
  offsetLines: number;
  offsetBytes: number;
  lineCount: number;
  byteSize: number;
}

/** 单侧图片预览元数据 */
export interface ImageSideMetadata {
  fingerprint: string;
  previewHandle: string | null;
  width: number;
  height: number;
  byteSize: number;
  format: string;
}

/** 图片 Diff 两侧对比元数据 */
export interface ImageDiffMetadata {
  oldSide: ImageSideMetadata | null;
  newSide: ImageSideMetadata | null;
}

/** 冻结的 Diff 体积保护阈值配置 */
export interface DiffThresholds {
  maxDiffLines: number;
  maxDiffBytes: number;
  maxDiffLineChars: number;
  diffChunkMaxLines: number;
  diffChunkMaxBytes: number;
}

/** 前后端同源冻结的 Diff 阈值常量 */
export const DEFAULT_DIFF_THRESHOLDS: DiffThresholds = {
  maxDiffLines: 3000,
  maxDiffBytes: 524288,
  maxDiffLineChars: 2000,
  diffChunkMaxLines: 500,
  diffChunkMaxBytes: 131072,
};

/** 请求单个路径 Diff 的入参 */
export interface DiffRequest {
  repoId: string;
  repoPath: string;
  basis: DiffBasis;
  ignoreWhitespace: boolean;
  stateVersion: number;
  indexVersion: number;
  requestId?: string | null;
  hunkIndex?: number | null;
  chunkIndex?: number | null;
  /** `basis === 'Commit'` 时必传的目标提交 OID（M1.1 P1-06） */
  commitOid?: string | null;
  /** `basis === 'Commit'` 时的对比父提交 OID；`null`/`undefined` 表示根提交相对空树语义（M1.1 P1-06） */
  parentOid?: string | null;
}

/** 单个路径 Diff 的响应 DTO */
export interface DiffResponse {
  repoId: string;
  repoPath: string;
  displayPath: string;
  basis: DiffBasis;
  kind: DiffKind;
  stateVersion: number;
  indexVersion: number;
  requestId?: string | null;
  ignoreWhitespace: boolean;
  sourceFingerprint: string;
  totalLines: number;
  totalBytes: number;
  maxLineChars: number;
  summaryOnly: boolean;
  truncatedReasons: DiffTruncatedReason[];
  oldMode: string | null;
  newMode: string | null;
  oldPath: string | null;
  newPath: string | null;
  hunkCount: number;
  chunkIndex: number;
  totalChunks: number;
  offsetLines: number;
  offsetBytes: number;
  lines: DiffLine[];
  chunks: DiffChunkSlice[];
  contentText: string | null;
  imageDiff: ImageDiffMetadata | null;
  /** `basis === 'Commit'` 时回显的目标提交 OID（M1.1 P1-06） */
  commitOid?: string | null;
  /** `basis === 'Commit'` 时回显的对比父提交 OID；根提交相对空树语义为 `null`（M1.1 P1-06） */
  parentOid?: string | null;
}

/** 暂存路径请求 DTO */
export interface StagePathsRequest {
  repoId: string;
  paths: string[];
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

/** 取消暂存路径请求 DTO */
export interface UnstagePathsRequest {
  repoId: string;
  paths: string[];
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

/** 提交请求 DTO */
export interface CommitRequest {
  repoId: string;
  subject: string;
  body: string;
  amend: boolean;
  noVerify: boolean;
  operationId: string;
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

/** AI 提交模式 */
export type AiCommitMode = 'normal' | 'amend';

/** AI 生成 Commit Message 请求 DTO */
export interface AiGenerateCommitRequest {
  repoId: string;
  requestId: string;
  operationId: string;
  indexVersion: number;
  commitMode: AiCommitMode;
  baseOid: string | null;
  draftRevision: number;
  /** 可选绑定的后端已确认 AI 配置版本号（P0-07 跨窗口生成绑定校验） */
  configVersion?: number;
  /** 可选绑定的预期 AI 端点 Base URL（P0-07 / R2-NEW-P0-01 端点一致性校验） */
  expectedBaseUrl?: string;
  /** 可选绑定的预期 AI 模型名称（P0-07 模型一致性校验） */
  expectedModel?: string;
}

/** Ping 探测请求 */
export interface PingRequest {
  nonce: string;
}

/** Ping 探测响应 */
export interface PingResponse {
  pong: string;
  nonce: string;
  serverTimeMs: number;
  platform: PlatformTarget;
}

/** 应用冷启动引导响应 */
export interface AppBootstrapResponse {
  appName: string;
  appVersion: string;
  platform: PlatformTarget;
  arch: string;
  appDataDir: string;
  defaultLayout: LayoutSnapshot;
  diffThresholds: DiffThresholds;
  gitAvailable: boolean;
  gitVersion: string | null;
}

/** Tauri Channel 流式帧（tagged union，Delta 与全部终态同时携带 requestId 与 operationId） */
export type IpcStreamFrame =
  | {
      kind: 'progress';
      operationId: string;
      requestId?: string | null;
      seq: number;
      phase: string;
      percent: number | null;
      message: string | null;
    }
  | {
      kind: 'delta';
      requestId: string;
      operationId: string;
      seq: number;
      chunk: string;
    }
  | {
      kind: 'completed';
      requestId: string;
      operationId: string;
      seq: number;
      stateVersion: number;
    }
  | {
      kind: 'failed';
      requestId: string;
      operationId: string;
      seq: number;
      error: CommandError;
    }
  | {
      kind: 'cancelled';
      requestId: string;
      operationId: string;
      seq: number;
    };

/** 全局 IPC 事件信封 */
export interface IpcEventEnvelope<T = unknown> {
  eventName: string;
  repoId: string | null;
  stateVersion: number | null;
  seq: number;
  payload: T;
}

/** 与 Rust tauri::generate_handler! 严格一一对应的命令注册表 */
export const IPC_COMMANDS = {
  PING: 'ping',
  APP_BOOTSTRAP: 'app_bootstrap',
  REPO_OPEN: 'repo_open',
  REPO_GET_SNAPSHOT: 'repo_get_snapshot',
  REPO_STAGE_PATHS: 'repo_stage_paths',
  REPO_UNSTAGE_PATHS: 'repo_unstage_paths',
  REPO_COMMIT: 'repo_commit',
  REPO_GET_DIFF: 'repo_get_diff',
  AI_GENERATE_COMMIT_MESSAGE: 'ai_generate_commit_message',
  AI_CANCEL_GENERATION: 'ai_cancel_generation',
  LAYOUT_SAVE: 'layout_save',
  LAYOUT_LOAD: 'layout_load',
  ACTION_DISPATCH: 'action_dispatch',
  // M1.1 冻结命令（22 个）
  REPO_CLOSE: 'repo_close',
  BOOKMARKS_LIST: 'bookmarks_list',
  BOOKMARKS_MUTATE: 'bookmarks_mutate',
  WINDOW_FOCUS_OR_OPEN_REPO: 'window_focus_or_open_repo',
  REPO_LIST_REFS: 'repo_list_refs',
  REPO_LIST_HISTORY: 'repo_list_history',
  REPO_GET_COMMIT_DETAIL: 'repo_get_commit_detail',
  REPO_GET_AMEND_BASELINE: 'repo_get_amend_baseline',
  REPO_INIT: 'repo_init',
  REPO_CLONE: 'repo_clone',
  REPO_CLONE_CANCEL: 'repo_clone_cancel',
  REPO_FETCH: 'repo_fetch',
  REPO_PULL: 'repo_pull',
  REPO_PUSH: 'repo_push',
  REPO_BRANCH_CREATE: 'repo_branch_create',
  REPO_BRANCH_RENAME: 'repo_branch_rename',
  REPO_BRANCH_DELETE: 'repo_branch_delete',
  REPO_CHECKOUT_REF: 'repo_checkout_ref',
  REPO_MERGE_BRANCH: 'repo_merge_branch',
  REPO_REBASE_BRANCH: 'repo_rebase_branch',
  REPO_GET_IDENTITY: 'repo_get_identity',
  REPO_SET_IDENTITY: 'repo_set_identity',
} as const;

export type IpcCommandName = (typeof IPC_COMMANDS)[keyof typeof IPC_COMMANDS];

/** 每条 IPC 命令精确的 wire payload 参数键结构 */
export interface IpcCommandArgs {
  ping: { request: PingRequest };
  app_bootstrap: undefined;
  repo_open: { path: string };
  repo_get_snapshot: { repoId: string };
  repo_stage_paths: { request: StagePathsRequest };
  repo_unstage_paths: { request: UnstagePathsRequest };
  repo_commit: { request: CommitRequest };
  repo_get_diff: { request: DiffRequest };
  ai_generate_commit_message: { request: AiGenerateCommitRequest; onEvent: unknown };
  ai_cancel_generation: { requestId: string };
  layout_save: { layout: LayoutSnapshot };
  layout_load: { repoId: string | null; windowKind: WindowKind };
  action_dispatch: { actionId: string; repoId: string | null };
  // M1.1 冻结命令参数（22 个）
  repo_close: { repoId: string };
  bookmarks_list: undefined;
  bookmarks_mutate: { request: BookmarkMutationRequest };
  window_focus_or_open_repo: { request: WindowFocusRequest };
  repo_list_refs: { request: ListRefsRequest };
  repo_list_history: { request: CommitHistoryRequest };
  repo_get_commit_detail: { request: CommitDetailRequest };
  repo_get_amend_baseline: { request: AmendBaselineRequest };
  repo_init: { request: InitRepoRequest };
  repo_clone: { request: CloneRepoRequest; onEvent: unknown };
  repo_clone_cancel: { request: CloneCancelRequest };
  repo_fetch: { request: FetchRequest; onEvent: unknown };
  repo_pull: { request: PullRequest; onEvent: unknown };
  repo_push: { request: PushRequest; onEvent: unknown };
  repo_branch_create: { request: BranchCreateRequest };
  repo_branch_rename: { request: BranchRenameRequest };
  repo_branch_delete: { request: BranchDeleteRequest };
  repo_checkout_ref: { request: CheckoutRefRequest };
  repo_merge_branch: { request: MergeBranchRequest };
  repo_rebase_branch: { request: RebaseBranchRequest };
  repo_get_identity: { request: RepoIdentityRequest };
  repo_set_identity: { request: RepoIdentityUpdateRequest };
}

/** 与 Rust `serde_json::Value` 同构的 JSON 载荷类型 */
export type IpcJsonValue =
  | string
  | number
  | boolean
  | null
  | IpcJsonValue[]
  | { [key: string]: IpcJsonValue };

/** `action_dispatch` 返回值类型（与后端 `Option<serde_json::Value>` 严格对齐，R2-NEW-P2-02） */
export type ActionDispatchReturnValue = IpcJsonValue | null;

/** 每条 IPC 命令的返回类型映射 */
export interface IpcCommandResult {
  ping: PingResponse;
  app_bootstrap: AppBootstrapResponse;
  repo_open: RepoSnapshot;
  repo_get_snapshot: RepoSnapshot;
  repo_stage_paths: RepoSnapshot;
  repo_unstage_paths: RepoSnapshot;
  repo_commit: RepoSnapshot;
  repo_get_diff: DiffResponse;
  ai_generate_commit_message: void;
  ai_cancel_generation: void;
  layout_save: void;
  layout_load: LayoutSnapshot;
  action_dispatch: ActionDispatchReturnValue;
  // M1.1 冻结命令返回值（22 个）
  repo_close: boolean;
  bookmarks_list: BookmarkStoreSnapshot;
  bookmarks_mutate: BookmarkStoreSnapshot;
  window_focus_or_open_repo: WindowFocusResponse;
  repo_list_refs: RefTreeSnapshot;
  repo_list_history: CommitHistoryPage;
  repo_get_commit_detail: CommitDetailResponse;
  repo_get_amend_baseline: AmendBaselineResponse;
  repo_init: InitRepoResponse;
  repo_clone: CloneRepoResponse;
  repo_clone_cancel: CloneCancelResponse;
  repo_fetch: SyncOperationResponse;
  repo_pull: SyncOperationResponse;
  repo_push: SyncOperationResponse;
  repo_branch_create: BranchOperationResponse;
  repo_branch_rename: BranchOperationResponse;
  repo_branch_delete: BranchOperationResponse;
  repo_checkout_ref: BranchOperationResponse;
  repo_merge_branch: BranchOperationResponse;
  repo_rebase_branch: BranchOperationResponse;
  repo_get_identity: RepoIdentitySnapshot;
  repo_set_identity: RepoIdentityUpdateResponse;
}

/** 可替换的 IPC 传输适配器（用于单测或集成桩注入） */
export interface IpcTransportAdapter {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
}

let customTransportAdapter: IpcTransportAdapter | null = null;

/** 注入自定义 IPC 传输适配器，传 null 恢复默认行为 */
export function setIpcTransportAdapter(adapter: IpcTransportAdapter | null): void {
  customTransportAdapter = adapter;
}

/** 获取当前已注入的自定义 IPC 传输适配器 */
export function getIpcTransportAdapter(): IpcTransportAdapter | null {
  return customTransportAdapter;
}

/** 判断当前是否运行于 Tauri WebView 运行时内 */
export function isTauriRuntime(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

/** 执行类型安全的 Tauri IPC 命令调用 */
export async function invokeCommand<K extends IpcCommandName>(
  command: K,
  ...rest: IpcCommandArgs[K] extends undefined ? [args?: undefined] : [args: IpcCommandArgs[K]]
): Promise<IpcCommandResult[K]> {
  const args = rest[0] as Record<string, unknown> | undefined;
  if (customTransportAdapter !== null) {
    try {
      return await customTransportAdapter.invoke<IpcCommandResult[K]>(command, args);
    } catch (err) {
      throw normalizeCommandError(err);
    }
  }

  if (isTauriRuntime()) {
    try {
      const { invoke } = await import('@tauri-apps/api/core');
      return await invoke<IpcCommandResult[K]>(command, args);
    } catch (err) {
      throw normalizeCommandError(err);
    }
  }

  const fallbackError: CommandError = {
    code: 'NotImplemented',
    message: `IPC command "${command}" is unavailable outside Tauri runtime.`,
    retryable: false,
    details: { command, runtime: 'non-tauri' },
  };
  throw fallbackError;
}

/**
 * 构造符合后端 P0-07 版本与 CAS 基线契约的 `ai.config.clear` 动作标识：
 * - 传入正整数 `configVersion` 且省略 `expectedBaseConfigVersion` 时生成 `ai.config.clear:{"configVersion":N}`；
 * - 同时传入非负整数 `expectedBaseConfigVersion` 时生成 `ai.config.clear:{"configVersion":N,"expectedBaseConfigVersion":B}`；
 * - 两者均省略或传 `null` 时生成无版本 `ai.config.clear`（后端仅在水位为 0 且无活跃配置时幂等放行）；
 * - `configVersion` 非正安全整数或 `expectedBaseConfigVersion` 非非负安全整数时立即抛出结构化 `InvalidInput` 错误。
 */
export function buildAiConfigClearActionId(
  configVersion?: number | null,
  expectedBaseConfigVersion?: number | null,
): string {
  const hasBase =
    expectedBaseConfigVersion !== undefined && expectedBaseConfigVersion !== null;
  if (
    hasBase &&
    (typeof expectedBaseConfigVersion !== 'number' ||
      !Number.isSafeInteger(expectedBaseConfigVersion) ||
      expectedBaseConfigVersion < 0)
  ) {
    const err: CommandError = {
      code: 'InvalidInput',
      message:
        'ai.config.clear expectedBaseConfigVersion must be a non-negative safe integer (>= 0).',
      retryable: false,
      details: {
        reason: 'invalid_expected_base_config_version',
        expectedBaseConfigVersion,
      },
    };
    throw err;
  }

  if (configVersion === undefined || configVersion === null) {
    if (hasBase) {
      const err: CommandError = {
        code: 'InvalidInput',
        message:
          'ai.config.clear requires a positive safe integer configVersion (>= 1) when expectedBaseConfigVersion is provided.',
        retryable: false,
        details: {
          reason: 'invalid_config_version',
          configVersion: configVersion ?? null,
          expectedBaseConfigVersion,
        },
      };
      throw err;
    }
    return 'ai.config.clear';
  }
  if (
    typeof configVersion !== 'number' ||
    !Number.isSafeInteger(configVersion) ||
    configVersion < 1
  ) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: 'ai.config.clear configVersion must be a positive safe integer (>= 1).',
      retryable: false,
      details: {
        reason: 'invalid_config_version',
        configVersion,
      },
    };
    throw err;
  }
  const payload: {
    configVersion: number;
    expectedBaseConfigVersion?: number;
  } = hasBase
    ? { configVersion, expectedBaseConfigVersion }
    : { configVersion };
  return `ai.config.clear:${JSON.stringify(payload)}`;
}

/** AI 凭据端点绑定拒绝错误分类（R2-NEW-P0-01：与后端 AuthFailed details.reason 严格对齐） */
export type AiEndpointBindingErrorKind = 'missing' | 'mismatch';

/** 识别后端返回或流式失败帧中的 AI 凭据端点绑定错误（严格匹配 ai_endpoint_binding_missing / ai_endpoint_binding_mismatch） */
export function classifyAiEndpointBindingError(
  error: CommandError | null | undefined,
): AiEndpointBindingErrorKind | null {
  if (error === null || error === undefined || error.code !== 'AuthFailed') {
    return null;
  }
  const details = error.details;
  if (details !== null && typeof details === 'object' && !Array.isArray(details)) {
    const reason: unknown = Reflect.get(details, 'reason');
    if (reason === 'ai_endpoint_binding_missing') {
      return 'missing';
    }
    if (reason === 'ai_endpoint_binding_mismatch') {
      return 'mismatch';
    }
  }
  return null;
}

/** AI 配置同步/清除（`ai.config.sync` / `ai.config.clear`）冲突分类（P0-07） */
export type AiConfigConflictKind =
  | 'version_not_greater_than_watermark'
  | 'base_version_mismatch';

/** AI 配置同步/清除成功返回或错误回传的权威水位快照（P0-07） */
export interface AiConfigAuthorityState {
  confirmedConfigVersion: number | null;
  activeConfigVersion: number | null;
  hasActiveConfigVersionField: boolean;
}

/** `ai.secret.status` 探测结果（含钥匙串配置态、后端权威水位/活跃配置版本、绑定端点指纹与未绑定拦截指示，10I P0-07 / R2-NEW-P0-01 / R2-NEW-P2-02） */
export interface AiSecretStatusProbeResult {
  configured: boolean;
  confirmedConfigVersion: number | null;
  activeConfigVersion: number | null;
  boundEndpointFingerprint: string | null;
  hasBoundEndpoint: boolean;
  endpointBindingRequired: boolean;
  error: CommandError | null;
}

function readNonNegativeSafeIntegerField(
  record: object,
  key: string,
): number | null {
  const raw: unknown = Reflect.get(record, key);
  if (typeof raw === 'number' && Number.isSafeInteger(raw) && raw >= 0) {
    return raw;
  }
  return null;
}

function readNonEmptyStringField(
  record: object,
  key: string,
): string | null {
  const raw: unknown = Reflect.get(record, key);
  if (typeof raw === 'string' && raw.trim().length > 0) {
    return raw.trim();
  }
  return null;
}

function readBooleanField(
  record: object,
  key: string,
): boolean | null {
  const raw: unknown = Reflect.get(record, key);
  return typeof raw === 'boolean' ? raw : null;
}

/**
 * 从 `ai.secret.status` 正常响应对象或 `CommandError`（含 `ai.config.sync` / `ai.config.clear` 的 `StaleState`）中
 * 安全提取 `details.confirmedConfigVersion` 水位版本号（10I P0-07）。
 */
export function extractConfirmedAiConfigVersion(source: unknown): number | null {
  if (source === null || typeof source !== 'object' || Array.isArray(source)) {
    return null;
  }
  const rawDetails: unknown = Reflect.get(source, 'details');
  if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
    const fromDetails = readNonNegativeSafeIntegerField(
      rawDetails,
      'confirmedConfigVersion',
    );
    if (fromDetails !== null) {
      return fromDetails;
    }
  }
  const fromTopLevel = readNonNegativeSafeIntegerField(
    source,
    'confirmedConfigVersion',
  );
  if (fromTopLevel !== null) {
    return fromTopLevel;
  }
  if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
    const fromLatest = readNonNegativeSafeIntegerField(
      rawDetails,
      'latestConfigVersion',
    );
    if (fromLatest !== null) {
      return fromLatest;
    }
  }
  return null;
}

/**
 * 从 `ai.secret.status`、`ai.config.sync` / `ai.config.clear` 正常响应对象或 `CommandError` 中
 * 安全提取 `activeConfigVersion`（并区分字段是否显式存在，P0-07）。
 */
export function extractActiveAiConfigVersionInfo(source: unknown): {
  value: number | null;
  present: boolean;
} {
  if (source === null || typeof source !== 'object' || Array.isArray(source)) {
    return { value: null, present: false };
  }
  if (Object.prototype.hasOwnProperty.call(source, 'activeConfigVersion')) {
    const raw: unknown = Reflect.get(source, 'activeConfigVersion');
    if (raw === null) {
      return { value: null, present: true };
    }
    if (typeof raw === 'number' && Number.isSafeInteger(raw) && raw >= 0) {
      return { value: raw, present: true };
    }
  }
  const rawDetails: unknown = Reflect.get(source, 'details');
  if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
    if (Object.prototype.hasOwnProperty.call(rawDetails, 'activeConfigVersion')) {
      const raw: unknown = Reflect.get(rawDetails, 'activeConfigVersion');
      if (raw === null) {
        return { value: null, present: true };
      }
      if (typeof raw === 'number' && Number.isSafeInteger(raw) && raw >= 0) {
        return { value: raw, present: true };
      }
    }
  }
  return { value: null, present: false };
}

/** 从响应对象或错误中安全提取 `activeConfigVersion`（缺省或为 `null` 时返回 `null`） */
export function extractActiveAiConfigVersion(source: unknown): number | null {
  return extractActiveAiConfigVersionInfo(source).value;
}

/** 从 `StaleState` 冲突错误中安全提取 `details.conflictKind`（P0-07） */
export function extractAiConfigConflictKind(source: unknown): AiConfigConflictKind | null {
  if (source === null || typeof source !== 'object' || Array.isArray(source)) {
    return null;
  }
  const readKind = (record: object): AiConfigConflictKind | null => {
    const raw: unknown = Reflect.get(record, 'conflictKind');
    if (
      raw === 'version_not_greater_than_watermark' ||
      raw === 'base_version_mismatch'
    ) {
      return raw;
    }
    return null;
  };
  const rawDetails: unknown = Reflect.get(source, 'details');
  if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
    const fromDetails = readKind(rawDetails);
    if (fromDetails !== null) {
      return fromDetails;
    }
  }
  return readKind(source);
}

/**
 * 解析 `ai.config.sync` / `ai.config.clear` 成功返回值中的后端权威水位与活跃配置版本（P0-07）：
 * 兼容后端返回 `{ confirmedConfigVersion, activeConfigVersion }` 以及旧 mock 返回 `null` / `undefined`。
 */
export function parseAiConfigMutationResponse(raw: unknown): AiConfigAuthorityState {
  const confirmedConfigVersion = extractConfirmedAiConfigVersion(raw);
  const activeInfo = extractActiveAiConfigVersionInfo(raw);
  return {
    confirmedConfigVersion,
    activeConfigVersion: activeInfo.value,
    hasActiveConfigVersionField: activeInfo.present,
  };
}

function extractBoundEndpointFingerprint(source: unknown): string | null {
  if (source === null || typeof source !== 'object' || Array.isArray(source)) {
    return null;
  }
  const fromTopLevel = readNonEmptyStringField(source, 'boundEndpointFingerprint');
  if (fromTopLevel !== null) {
    return fromTopLevel;
  }
  const rawDetails: unknown = Reflect.get(source, 'details');
  if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
    return readNonEmptyStringField(rawDetails, 'boundEndpointFingerprint');
  }
  return null;
}

function extractHasBoundEndpoint(
  source: unknown,
  boundEndpointFingerprint: string | null,
): boolean {
  if (source !== null && typeof source === 'object' && !Array.isArray(source)) {
    const fromTopLevel = readBooleanField(source, 'hasBoundEndpoint');
    if (fromTopLevel !== null) {
      return fromTopLevel;
    }
    const rawDetails: unknown = Reflect.get(source, 'details');
    if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
      const fromDetails = readBooleanField(rawDetails, 'hasBoundEndpoint');
      if (fromDetails !== null) {
        return fromDetails;
      }
    }
  }
  return boundEndpointFingerprint !== null;
}

function extractEndpointBindingRequired(
  source: unknown,
  configured: boolean,
  hasBoundEndpoint: boolean,
): boolean {
  if (source !== null && typeof source === 'object' && !Array.isArray(source)) {
    const fromTopLevel = readBooleanField(source, 'endpointBindingRequired');
    if (fromTopLevel !== null) {
      return fromTopLevel;
    }
    const rawDetails: unknown = Reflect.get(source, 'details');
    if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
      const fromDetails = readBooleanField(rawDetails, 'endpointBindingRequired');
      if (fromDetails !== null) {
        return fromDetails;
      }
    }
  }
  return configured && !hasBoundEndpoint;
}

/**
 * 严格解析并校验 `ai.secret.status` 正常返回载荷（R2-NEW-P2-02 / R2-NEW-P0-01 / P0-07）：
 * - 响应必须为非空普通对象且显式包含布尔类型 `configured` 字段；
 * - 响应为 `null`、`undefined`、非对象、数组、缺失 `configured` 或 `configured` 非布尔时，
 *   一律严格拒绝并返回 `configured: false` 与结构化 `SerializationError`，绝不再默认视为 `true`；
 * - 同步解析 `confirmedConfigVersion`、`activeConfigVersion`、`boundEndpointFingerprint`、`hasBoundEndpoint` 与 `endpointBindingRequired`。
 */
export function parseAiSecretStatusResponse(raw: unknown): AiSecretStatusProbeResult {
  if (raw === null || raw === undefined || typeof raw !== 'object' || Array.isArray(raw)) {
    const err: CommandError = {
      code: 'SerializationError',
      message:
        'Invalid ai.secret.status response: expected a JSON object containing boolean "configured".',
      retryable: false,
      details: {
        reason: 'invalid_ai_secret_status_response',
        receivedType: raw === null ? 'null' : Array.isArray(raw) ? 'array' : typeof raw,
      },
    };
    return {
      configured: false,
      confirmedConfigVersion: null,
      activeConfigVersion: null,
      boundEndpointFingerprint: null,
      hasBoundEndpoint: false,
      endpointBindingRequired: false,
      error: err,
    };
  }

  const confirmedConfigVersion = extractConfirmedAiConfigVersion(raw);
  const activeConfigVersion = extractActiveAiConfigVersion(raw);
  const boundEndpointFingerprint = extractBoundEndpointFingerprint(raw);
  const hasBoundEndpoint = extractHasBoundEndpoint(raw, boundEndpointFingerprint);

  const hasConfiguredKey = Object.prototype.hasOwnProperty.call(raw, 'configured');
  const rawConfigured: unknown = hasConfiguredKey
    ? Reflect.get(raw, 'configured')
    : undefined;

  if (!hasConfiguredKey || typeof rawConfigured !== 'boolean') {
    const err: CommandError = {
      code: 'SerializationError',
      message:
        'Invalid ai.secret.status response: missing or non-boolean "configured" field.',
      retryable: false,
      details: {
        reason: 'invalid_ai_secret_status_configured_field',
        hasConfiguredKey,
        configuredType:
          rawConfigured === null
            ? 'null'
            : Array.isArray(rawConfigured)
              ? 'array'
              : typeof rawConfigured,
        ...(confirmedConfigVersion !== null ? { confirmedConfigVersion } : {}),
        ...(activeConfigVersion !== null ? { activeConfigVersion } : {}),
      },
    };
    return {
      configured: false,
      confirmedConfigVersion,
      activeConfigVersion,
      boundEndpointFingerprint,
      hasBoundEndpoint,
      endpointBindingRequired: false,
      error: err,
    };
  }

  const endpointBindingRequired = extractEndpointBindingRequired(
    raw,
    rawConfigured,
    hasBoundEndpoint,
  );

  return {
    configured: rawConfigured,
    confirmedConfigVersion,
    activeConfigVersion,
    boundEndpointFingerprint,
    hasBoundEndpoint,
    endpointBindingRequired,
    error: null,
  };
}

/**
 * 通过冻结 `action_dispatch("ai.secret.status", null)` 查询系统钥匙串非敏感元数据配置态、绑定端点指纹与后端 `confirmedConfigVersion`/`activeConfigVersion`（10I P0-07 / R2-NEW-P0-01 / R2-NEW-P2-02）：
 * - 正常返回：经 `parseAiSecretStatusResponse` 严格校验布尔 `configured` 字段，畸形或缺失响应一律拒绝（`configured: false` + `SerializationError`），绝不默认当成 `true`；
 * - 兼容旧桩 `Err(AuthFailed)` 且 `keychain_missing`/`NotFound`：返回 `configured: false`、`error: null` 及已提取的版本与元数据字段；
 * - 其他异常：原样保留 `error` 并同步提取 `details.confirmedConfigVersion`/`activeConfigVersion`，绝不丢失版本水位。
 */
export async function invokeAiSecretStatus(): Promise<AiSecretStatusProbeResult> {
  try {
    const raw = await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
      actionId: 'ai.secret.status',
      repoId: null,
    });
    return parseAiSecretStatusResponse(raw);
  } catch (err) {
    const normalized = normalizeCommandError(err);
    const confirmedConfigVersion = extractConfirmedAiConfigVersion(normalized);
    const activeConfigVersion = extractActiveAiConfigVersion(normalized);
    const boundEndpointFingerprint = extractBoundEndpointFingerprint(normalized);
    const hasBoundEndpoint = extractHasBoundEndpoint(
      normalized,
      boundEndpointFingerprint,
    );
    const isMissing =
      normalized.code === 'AuthFailed' &&
      normalized.details !== null &&
      typeof normalized.details === 'object' &&
      (Reflect.get(normalized.details, 'reason') === 'keychain_missing' ||
        Reflect.get(normalized.details, 'category') === 'NotFound');
    return {
      configured: false,
      confirmedConfigVersion,
      activeConfigVersion,
      boundEndpointFingerprint,
      hasBoundEndpoint,
      endpointBindingRequired: false,
      error: isMissing ? null : normalized,
    };
  }
}

export type UnlistenFn = () => void;
export type IpcEventHandler<T = unknown> = (envelope: IpcEventEnvelope<T>) => void;

const localEventListeners = new Map<string, Set<IpcEventHandler<unknown>>>();

/** 在非 Tauri 运行时（如 Vitest）向内存事件总线派发事件 */
export function emitLocalIpcEvent<T = unknown>(envelope: IpcEventEnvelope<T>): void {
  const handlers = localEventListeners.get(envelope.eventName);
  if (!handlers) {
    return;
  }
  for (const handler of handlers) {
    (handler as IpcEventHandler<T>)(envelope);
  }
}

/** 订阅 Tauri 事件，在 Node/Vitest 环境下安全降级为内存事件总线 */
export async function listenIpcEvent<T = unknown>(
  eventName: string,
  handler: IpcEventHandler<T>,
): Promise<UnlistenFn> {
  if (isTauriRuntime()) {
    const { listen } = await import('@tauri-apps/api/event');
    return await listen<IpcEventEnvelope<T>>(eventName, (event) => {
      handler(event.payload);
    });
  }

  let handlers = localEventListeners.get(eventName);
  if (!handlers) {
    handlers = new Set();
    localEventListeners.set(eventName, handlers);
  }
  const typedHandler = handler as IpcEventHandler<unknown>;
  handlers.add(typedHandler);

  return () => {
    const current = localEventListeners.get(eventName);
    if (!current) {
      return;
    }
    current.delete(typedHandler);
    if (current.size === 0) {
      localEventListeners.delete(eventName);
    }
  };
}

/**
 * 订阅当前 WebView 窗口限定范围的 Tauri 事件（10I P0-11）：
 * - 在 Tauri 运行时优先使用 `getCurrentWebviewWindow().listen` 仅监听定向发往当前窗口的原生菜单事件；
 * - 若当前窗口句柄不可用则安全回退至全局 `listen`（消费端继续严格校验 `windowLabel`/`repoId`/`selectionEpoch`）；
 * - 在 Node/Vitest 或浏览器预览环境下安全降级为内存事件总线。
 */
export async function listenCurrentWindowIpcEvent<T = unknown>(
  eventName: string,
  handler: IpcEventHandler<T>,
): Promise<UnlistenFn> {
  if (isTauriRuntime()) {
    try {
      const { getCurrentWebviewWindow } = await import('@tauri-apps/api/webviewWindow');
      const currentWebview = getCurrentWebviewWindow();
      if (typeof currentWebview?.listen === 'function') {
        return await currentWebview.listen<IpcEventEnvelope<T>>(eventName, (event) => {
          handler(event.payload);
        });
      }
    } catch {
      // 当前窗口句柄不可用时安全回退至全局监听
    }
    const { listen } = await import('@tauri-apps/api/event');
    return await listen<IpcEventEnvelope<T>>(eventName, (event) => {
      handler(event.payload);
    });
  }

  return await listenIpcEvent<T>(eventName, handler);
}

/** 类型安全的跨环境流式 Channel 封装（支持幂等 dispose/cancel、乱序与重复终态过滤） */
export interface IpcChannelLike<T = IpcStreamFrame> {
  readonly isDisposed: boolean;
  readonly isCancelled: boolean;
  readonly rawChannel: unknown;
  cancel(): void;
  dispose(): void;
  emitLocal?: (message: T) => void;
}

const NOOP_CHANNEL_HANDLER = (): void => {};

/** Channel 双 ID 强制绑定入参 */
export interface IpcChannelBinding {
  requestId: string;
  operationId: string;
}

interface TauriInternalsCallbackRegistry {
  unregisterCallback?: (id: number) => void;
}

const activeIpcChannelTokens = new Set<symbol>();

/** 获取当前尚未释放的活跃 IpcChannel 数量 */
export function getActiveIpcChannelCount(): number {
  return activeIpcChannelTokens.size;
}

function getTauriCallbackRegistry(): TauriInternalsCallbackRegistry | null {
  if (typeof window === 'undefined') {
    return null;
  }
  const internals: unknown = Reflect.get(window, '__TAURI_INTERNALS__');
  if (internals === null || typeof internals !== 'object') {
    return null;
  }
  const unregisterFn: unknown = Reflect.get(internals, 'unregisterCallback');
  return {
    unregisterCallback:
      typeof unregisterFn === 'function'
        ? (id: number) => {
            Reflect.apply(unregisterFn, internals, [id]);
          }
        : undefined,
  };
}

function isStreamFrameRecord(value: unknown): value is IpcStreamFrame {
  if (value === null || typeof value !== 'object') {
    return false;
  }
  const candidate = value as Record<string, unknown>;
  return (
    typeof candidate.kind === 'string' &&
    typeof candidate.seq === 'number' &&
    Number.isFinite(candidate.seq)
  );
}

/** 创建 Tauri Channel 的安全包装器（构造强制绑定双 ID、解绑清理底层回调注册表、忽略乱序/缺 ID/重复终态帧） */
export async function createIpcChannel<T = IpcStreamFrame>(
  onMessage: ((message: T) => void) | undefined,
  binding: IpcChannelBinding,
): Promise<IpcChannelLike<T>> {
  if (
    binding === null ||
    binding === undefined ||
    typeof binding !== 'object' ||
    typeof binding.requestId !== 'string' ||
    binding.requestId.trim().length === 0 ||
    typeof binding.operationId !== 'string' ||
    binding.operationId.trim().length === 0
  ) {
    const err: CommandError = {
      code: 'InvalidInput',
      message:
        'createIpcChannel requires non-empty binding.requestId and binding.operationId.',
      retryable: false,
      details: {
        hasRequestId:
          typeof binding?.requestId === 'string' && binding.requestId.trim().length > 0,
        hasOperationId:
          typeof binding?.operationId === 'string' &&
          binding.operationId.trim().length > 0,
      },
    };
    throw err;
  }

  const boundRequestId = binding.requestId;
  const boundOperationId = binding.operationId;
  const channelToken = Symbol('ipc-channel');

  let disposed = false;
  let cancelled = false;
  let terminalSeen = false;
  let lastSeq = 0;
  let detachRawHandler: (() => void) | null = null;

  const deliver = (message: T): void => {
    if (disposed || cancelled || terminalSeen) {
      return;
    }

    if (!isStreamFrameRecord(message)) {
      return;
    }

    const candidate = message as Record<string, unknown>;
    const frameRequestId =
      typeof candidate.requestId === 'string' ? candidate.requestId : null;
    const frameOperationId =
      typeof candidate.operationId === 'string' ? candidate.operationId : null;

    // 任何帧（含 cancelled/failed/completed/delta/progress）均必须同时匹配绑定的双 ID
    if (frameRequestId !== boundRequestId || frameOperationId !== boundOperationId) {
      return;
    }

    if (message.seq <= lastSeq) {
      return;
    }

    lastSeq = message.seq;

    if (
      message.kind === 'completed' ||
      message.kind === 'failed' ||
      message.kind === 'cancelled'
    ) {
      terminalSeen = true;
    }

    onMessage?.(message);
  };

  const dispose = (): void => {
    if (disposed) {
      return;
    }
    disposed = true;
    activeIpcChannelTokens.delete(channelToken);
    detachRawHandler?.();
    detachRawHandler = null;
  };

  const cancel = (): void => {
    if (cancelled) {
      return;
    }
    cancelled = true;
    dispose();
  };

  if (isTauriRuntime()) {
    const { Channel } = await import('@tauri-apps/api/core');
    const channel = new Channel<T>(deliver);
    activeIpcChannelTokens.add(channelToken);
    detachRawHandler = () => {
      channel.onmessage = NOOP_CHANNEL_HANDLER;
      if (typeof channel.id === 'number') {
        getTauriCallbackRegistry()?.unregisterCallback?.(channel.id);
      }
    };

    return {
      get isDisposed() {
        return disposed;
      },
      get isCancelled() {
        return cancelled;
      },
      rawChannel: channel,
      cancel,
      dispose,
    };
  }

  activeIpcChannelTokens.add(channelToken);

  return {
    get isDisposed() {
      return disposed;
    },
    get isCancelled() {
      return cancelled;
    },
    rawChannel: null,
    cancel,
    dispose,
    emitLocal(message: T) {
      deliver(message);
    },
  };
}

/** 检查单操作通道标识是否包含 ASCII 控制字符（0x00..=0x1F 与 0x7F） */
function hasOperationIdControlChar(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}

/** 单操作流式通道帧最小结构约束（绑定 operationId 与严格递增正安全整数 seq） */
export interface OperationIpcFrameLike {
  operationId: string;
  seq: number;
  kind?: string;
}

/** 单操作流式 Channel 安全包装器（与 IpcChannelLike 兼容，提供幂等 close() 与终态/绑定查询） */
export interface OperationIpcChannel<
  TFrame extends { operationId: string; seq: number },
> extends IpcChannelLike<TFrame> {
  readonly boundOperationId: string;
  readonly isClosed: boolean;
  readonly isTerminal: boolean;
  readonly onmessage: (frame: TFrame) => void;
  close(): void;
  emitLocal(frame: TFrame): void;
}

/**
 * 创建仅绑定单个 `operationId` 的 M1.1 流式通道安全包装器（P1-01）：
 * - 构造强制校验 `boundOperationId` 为非空且无控制字符的字符串、`onFrame` 为函数；
 * - 严格按 `frame.operationId === boundOperationId` 过滤，忽略异 ID 帧；
 * - 严格校验 `frame.seq` 为 `>= 1` 的安全整数且严格递增（`frame.seq > lastSeq`），丢弃乱序/重复/非法 `seq`；
 * - 收到终态帧（`completed` / `failed` / `cancelled`）交付一次 `onFrame` 后立即锁定终止态，拒绝后续任何重复终态或迟到进度帧；
 * - 沿用 `activeIpcChannelTokens` 活跃通道计数，支持幂等 `close()`（与 `dispose()` / `cancel()` 等价释放计数并解绑底层回调）。
 */
export async function createOperationIpcChannel<
  TFrame extends { operationId: string; seq: number },
>(
  boundOperationId: string,
  onFrame: (frame: TFrame) => void,
): Promise<OperationIpcChannel<TFrame>> {
  if (
    typeof boundOperationId !== 'string' ||
    boundOperationId.trim().length === 0 ||
    hasOperationIdControlChar(boundOperationId)
  ) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: 'createOperationIpcChannel 要求非空且不含控制字符的 boundOperationId。',
      retryable: false,
      details: {
        reason: 'invalid_bound_operation_id',
        hasOperationId:
          typeof boundOperationId === 'string' && boundOperationId.trim().length > 0,
      },
    };
    throw err;
  }

  if (typeof onFrame !== 'function') {
    const err: CommandError = {
      code: 'InvalidInput',
      message: 'createOperationIpcChannel 要求提供有效的 onFrame 回调函数。',
      retryable: false,
      details: {
        reason: 'invalid_on_frame_callback',
        onFrameType: typeof onFrame,
      },
    };
    throw err;
  }

  const channelToken = Symbol('operation-ipc-channel');

  let closed = false;
  let cancelled = false;
  let terminalSeen = false;
  let lastSeq = 0;
  let detachRawHandler: (() => void) | null = null;

  const deliver = (frame: TFrame): void => {
    if (closed || cancelled || terminalSeen) {
      return;
    }

    if (frame === null || typeof frame !== 'object' || Array.isArray(frame)) {
      return;
    }

    const frameOperationId: unknown = Reflect.get(frame, 'operationId');
    if (typeof frameOperationId !== 'string' || frameOperationId !== boundOperationId) {
      return;
    }

    const frameSeq: unknown = Reflect.get(frame, 'seq');
    if (
      typeof frameSeq !== 'number' ||
      !Number.isSafeInteger(frameSeq) ||
      frameSeq < 1 ||
      frameSeq <= lastSeq
    ) {
      return;
    }

    lastSeq = frameSeq;

    const frameKind: unknown = Reflect.get(frame, 'kind');
    if (
      frameKind === 'completed' ||
      frameKind === 'failed' ||
      frameKind === 'cancelled'
    ) {
      terminalSeen = true;
    }

    onFrame(frame);
  };

  const close = (): void => {
    if (closed) {
      return;
    }
    closed = true;
    activeIpcChannelTokens.delete(channelToken);
    detachRawHandler?.();
    detachRawHandler = null;
  };

  const cancel = (): void => {
    if (cancelled) {
      return;
    }
    cancelled = true;
    close();
  };

  if (isTauriRuntime()) {
    const { Channel } = await import('@tauri-apps/api/core');
    const channel = new Channel<TFrame>(deliver);
    activeIpcChannelTokens.add(channelToken);
    detachRawHandler = () => {
      channel.onmessage = NOOP_CHANNEL_HANDLER;
      if (typeof channel.id === 'number') {
        getTauriCallbackRegistry()?.unregisterCallback?.(channel.id);
      }
    };

    return {
      boundOperationId,
      get isClosed() {
        return closed;
      },
      get isDisposed() {
        return closed;
      },
      get isCancelled() {
        return cancelled;
      },
      get isTerminal() {
        return terminalSeen;
      },
      rawChannel: channel,
      get onmessage() {
        return closed ? NOOP_CHANNEL_HANDLER : deliver;
      },
      close,
      dispose: close,
      cancel,
      emitLocal(frame: TFrame) {
        deliver(frame);
      },
    };
  }

  const localRawChannel: {
    readonly operationId: string;
    onmessage: (frame: TFrame) => void;
  } = {
    operationId: boundOperationId,
    onmessage: deliver,
  };
  activeIpcChannelTokens.add(channelToken);
  detachRawHandler = () => {
    localRawChannel.onmessage = NOOP_CHANNEL_HANDLER;
  };

  return {
    boundOperationId,
    get isClosed() {
      return closed;
    },
    get isDisposed() {
      return closed;
    },
    get isCancelled() {
      return cancelled;
    },
    get isTerminal() {
      return terminalSeen;
    },
    rawChannel: localRawChannel,
    get onmessage() {
      return closed ? NOOP_CHANNEL_HANDLER : deliver;
    },
    close,
    dispose: close,
    cancel,
    emitLocal(frame: TFrame) {
      deliver(frame);
    },
  };
}

/** 高层封装：调用 ping 探测双向 IPC 连通性 */
export function ping(request: PingRequest): Promise<PingResponse> {
  return invokeCommand(IPC_COMMANDS.PING, { request });
}

/** 高层封装：调用 app_bootstrap 获取平台信息与默认阈值 */
export function appBootstrap(): Promise<AppBootstrapResponse> {
  return invokeCommand(IPC_COMMANDS.APP_BOOTSTRAP);
}

/** 高层封装：调用 ai_generate_commit_message 并传入绑定安全 Channel */
export function aiGenerateCommitMessage(
  request: AiGenerateCommitRequest,
  onEvent: IpcChannelLike<IpcStreamFrame>,
): Promise<void> {
  return invokeCommand(IPC_COMMANDS.AI_GENERATE_COMMIT_MESSAGE, {
    request,
    onEvent: onEvent.rawChannel,
  });
}

/** 受限二进制图片预览协议查询参数（与 Rust turret-preview 协议 100% 对齐） */
export interface TurretPreviewFetchParams {
  handle: string;
  repoId: string;
  basis: DiffBasis;
  stateVersion: number;
  indexVersion: number;
  side: 'old' | 'new';
  fingerprint: string;
}

/** 受限图片预览协议拉取结果（原始字节与服务端 Content-Type） */
export interface TurretPreviewFetchResult {
  bytes: Uint8Array;
  contentType: string | null;
}

/** 检测宿主是否为 Windows 平台（用于决定自定义协议在 WebView2 下的本地虚拟域名形态） */
function isWindowsHostPlatform(platformOverride?: PlatformTarget): boolean {
  if (platformOverride !== undefined) {
    return platformOverride === 'windows';
  }
  if (typeof navigator === 'undefined') {
    return false;
  }
  const source = `${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`;
  return /Win/i.test(source);
}

/** 拼装受限 turret-preview 协议 URL（macOS/Linux 使用 turret-preview://localhost，Windows WebView2 使用 http://turret-preview.localhost） */
export function buildTurretPreviewUrl(
  params: TurretPreviewFetchParams,
  options?: { platform?: PlatformTarget },
): string {
  const origin = isWindowsHostPlatform(options?.platform)
    ? 'http://turret-preview.localhost'
    : 'turret-preview://localhost';
  const query = [
    `handle=${encodeURIComponent(params.handle)}`,
    `repoId=${encodeURIComponent(params.repoId)}`,
    `basis=${encodeURIComponent(params.basis)}`,
    `stateVersion=${encodeURIComponent(String(params.stateVersion))}`,
    `indexVersion=${encodeURIComponent(String(params.indexVersion))}`,
    `side=${encodeURIComponent(params.side)}`,
    `fingerprint=${encodeURIComponent(params.fingerprint)}`,
  ].join('&');
  return `${origin}/image?${query}`;
}

/** 经受限 turret-preview 协议拉取单侧图片原始字节与 Content-Type（由消费端进一步执行安全审计与 Blob URL 创建） */
export async function fetchTurretPreviewBytes(
  params: TurretPreviewFetchParams,
  options?: {
    platform?: PlatformTarget;
    fetchImpl?: typeof fetch;
  },
): Promise<TurretPreviewFetchResult> {
  const fetchFn = options?.fetchImpl ?? (typeof fetch === 'function' ? fetch : null);
  if (fetchFn === null) {
    const err: CommandError = {
      code: 'NotImplemented',
      message: 'Fetch API is unavailable for turret-preview protocol requests.',
      retryable: false,
      details: { handle: params.handle },
    };
    throw err;
  }

  const url = buildTurretPreviewUrl(params, { platform: options?.platform });
  let response: Response;
  try {
    response = await fetchFn(url, {
      method: 'GET',
      cache: 'no-store',
    });
  } catch (err) {
    throw normalizeCommandError(err);
  }

  if (!response.ok) {
    const code: CommandErrorCode =
      response.status === 404
        ? 'StaleState'
        : response.status === 400 || response.status === 403
          ? 'InvalidInput'
          : 'IoError';
    const err: CommandError = {
      code,
      message: `Image preview request failed with status ${response.status}`,
      retryable: response.status >= 500,
      details: {
        status: response.status,
        handle: params.handle,
        side: params.side,
        basis: params.basis,
      },
    };
    throw err;
  }

  const buffer = await response.arrayBuffer();
  const rawContentType = response.headers.get('content-type');
  const contentType =
    rawContentType !== null && rawContentType.trim().length > 0
      ? rawContentType.split(';')[0].trim().toLowerCase()
      : null;

  return {
    bytes: new Uint8Array(buffer),
    contentType,
  };
}

/** 进行中仓库操作出口动作标识 */
export type RepoOperationExitActionKind = 'continue' | 'skip' | 'abort';

/** 通过冻结 action_dispatch 命令触发后端 git::cli_writer::execute_operation_exit */
export async function invokeRepoOperationExit(params: {
  repoId: string;
  action: RepoOperationExitActionKind;
  operationId: string;
  expectedStateVersion?: number;
  expectedIndexVersion?: number;
}): Promise<void> {
  const trimmedRepoId = params.repoId.trim();
  const trimmedOpId = params.operationId.trim();
  if (trimmedRepoId.length === 0 || trimmedOpId.length === 0) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: 'invokeRepoOperationExit requires non-empty repoId and operationId.',
      retryable: false,
      details: { action: params.action },
    };
    throw err;
  }

  const hasExpectedVersions =
    typeof params.expectedStateVersion === 'number' &&
    Number.isSafeInteger(params.expectedStateVersion) &&
    typeof params.expectedIndexVersion === 'number' &&
    Number.isSafeInteger(params.expectedIndexVersion);

  const actionId = hasExpectedVersions
    ? `operation.exit:${params.action}:${trimmedOpId}:${params.expectedStateVersion}:${params.expectedIndexVersion}`
    : `operation.exit:${params.action}:${trimmedOpId}`;

  await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
    actionId,
    repoId: trimmedRepoId,
  });
}

/** 原生显示器逻辑工作区描述（与 layout.svelte.ts 的 DisplayRect 严格对齐） */
export interface NativeMonitorInfo {
  displayId: string;
  x: number;
  y: number;
  width: number;
  height: number;
  scaleFactor: number;
  isPrimary: boolean;
}

/** 原生桌面窗口实时逻辑几何快照 */
export interface NativeWindowGeometry {
  displayId: string | null;
  x: number;
  y: number;
  width: number;
  height: number;
  scaleFactor: number;
}

/** 原生窗口关闭请求事件抽象 */
export interface NativeWindowCloseEvent {
  preventDefault(): void;
}

/** 原生桌面窗口几何与生命周期桥接接口（集中封装 @tauri-apps/api/window 与 @tauri-apps/api/dpi，非 Tauri 环境降级为 null） */
export interface NativeWindowBridge {
  readGeometry(): Promise<NativeWindowGeometry | null>;
  listMonitors(): Promise<NativeMonitorInfo[]>;
  applyGeometry(bounds: {
    x: number;
    y: number;
    width: number;
    height: number;
  }): Promise<void>;
  minimize(): Promise<void>;
  close(): Promise<void>;
  destroy(): Promise<void>;
  onResized(
    handler: (size: { width: number; height: number; scaleFactor: number }) => void,
  ): Promise<UnlistenFn>;
  onMoved(
    handler: (pos: { x: number; y: number; scaleFactor: number }) => void,
  ): Promise<UnlistenFn>;
  onScaleChanged(
    handler: (payload: { scaleFactor: number; width: number; height: number }) => void,
  ): Promise<UnlistenFn>;
  onCloseRequested(
    handler: (event: NativeWindowCloseEvent) => void | Promise<void>,
  ): Promise<UnlistenFn>;
}

let customNativeWindowBridge: NativeWindowBridge | null = null;
let cachedTauriWindowBridge: NativeWindowBridge | null = null;

/** 注入自定义原生窗口桥接（用于单测或集成验证），传 null 恢复默认行为 */
export function setNativeWindowBridge(bridge: NativeWindowBridge | null): void {
  customNativeWindowBridge = bridge;
}

/** 读取当前生效的原生窗口桥接（非 Tauri 运行时且未注入自定义桥接时返回 null，优雅降级不报错） */
export function getNativeWindowBridge(): NativeWindowBridge | null {
  if (customNativeWindowBridge !== null) {
    return customNativeWindowBridge;
  }
  if (!isTauriRuntime()) {
    return null;
  }
  if (cachedTauriWindowBridge === null) {
    cachedTauriWindowBridge = createTauriNativeWindowBridge();
  }
  return cachedTauriWindowBridge;
}

interface PhysicalPointLike {
  x: number;
  y: number;
  toLogical?: (scaleFactor: number) => { x: number; y: number };
}

interface PhysicalSizeLike {
  width: number;
  height: number;
  toLogical?: (scaleFactor: number) => { width: number; height: number };
}

interface TauriMonitorLike {
  name: string | null;
  position: PhysicalPointLike;
  size: PhysicalSizeLike;
  workArea?: {
    position: PhysicalPointLike;
    size: PhysicalSizeLike;
  };
  scaleFactor: number;
}

function safeScaleFactor(value: number): number {
  return typeof value === 'number' && Number.isFinite(value) && value > 0 ? value : 1;
}

function toLogicalPoint(
  point: PhysicalPointLike,
  scaleFactor: number,
): { x: number; y: number } {
  const scale = safeScaleFactor(scaleFactor);
  if (typeof point.toLogical === 'function') {
    const converted = point.toLogical(scale);
    return { x: Math.round(converted.x), y: Math.round(converted.y) };
  }
  return { x: Math.round(point.x / scale), y: Math.round(point.y / scale) };
}

function toLogicalSize(
  size: PhysicalSizeLike,
  scaleFactor: number,
): { width: number; height: number } {
  const scale = safeScaleFactor(scaleFactor);
  if (typeof size.toLogical === 'function') {
    const converted = size.toLogical(scale);
    return { width: Math.round(converted.width), height: Math.round(converted.height) };
  }
  return { width: Math.round(size.width / scale), height: Math.round(size.height / scale) };
}

function deriveMonitorDisplayId(monitor: TauriMonitorLike): string {
  const trimmedName = monitor.name?.trim() ?? '';
  if (trimmedName.length > 0) {
    return trimmedName;
  }
  return `monitor:${monitor.position.x},${monitor.position.y},${monitor.size.width}x${monitor.size.height}`;
}

function isSameMonitor(
  candidate: TauriMonitorLike,
  reference: TauriMonitorLike | null,
): boolean {
  if (reference === null) {
    return false;
  }
  return (
    candidate.name === reference.name &&
    candidate.position.x === reference.position.x &&
    candidate.position.y === reference.position.y &&
    candidate.size.width === reference.size.width &&
    candidate.size.height === reference.size.height
  );
}

function toNativeMonitorInfo(
  monitor: TauriMonitorLike,
  primary: TauriMonitorLike | null,
): NativeMonitorInfo {
  const scale = safeScaleFactor(monitor.scaleFactor);
  const areaPos = monitor.workArea?.position ?? monitor.position;
  const areaSize = monitor.workArea?.size ?? monitor.size;
  const logicalPos = toLogicalPoint(areaPos, scale);
  const logicalSize = toLogicalSize(areaSize, scale);

  return {
    displayId: deriveMonitorDisplayId(monitor),
    x: logicalPos.x,
    y: logicalPos.y,
    width: Math.max(1, logicalSize.width),
    height: Math.max(1, logicalSize.height),
    scaleFactor: scale,
    isPrimary: isSameMonitor(monitor, primary),
  };
}

/** 构造基于 Tauri v2 Window/DPI API 的原生窗口桥接（所有 @tauri-apps/api 导入均收口于 src/lib/ipc.ts） */
function createTauriNativeWindowBridge(): NativeWindowBridge {
  let lastKnownScaleFactor = 1;

  return {
    async readGeometry(): Promise<NativeWindowGeometry | null> {
      const { getCurrentWindow, currentMonitor } = await import('@tauri-apps/api/window');
      const win = getCurrentWindow();
      const [outerPos, innerSz, rawScale, curMon] = await Promise.all([
        win.outerPosition(),
        win.innerSize(),
        win.scaleFactor(),
        currentMonitor(),
      ]);
      const scale = safeScaleFactor(rawScale);
      lastKnownScaleFactor = scale;
      const logicalPos = toLogicalPoint(outerPos, scale);
      const logicalSize = toLogicalSize(innerSz, scale);
      return {
        displayId: curMon !== null ? deriveMonitorDisplayId(curMon) : null,
        x: logicalPos.x,
        y: logicalPos.y,
        width: logicalSize.width,
        height: logicalSize.height,
        scaleFactor: scale,
      };
    },

    async listMonitors(): Promise<NativeMonitorInfo[]> {
      const { availableMonitors, primaryMonitor } = await import('@tauri-apps/api/window');
      const [monitors, primary] = await Promise.all([
        availableMonitors(),
        primaryMonitor(),
      ]);
      return monitors.map((mon) => toNativeMonitorInfo(mon, primary));
    },

    async applyGeometry(bounds: {
      x: number;
      y: number;
      width: number;
      height: number;
    }): Promise<void> {
      const [{ getCurrentWindow }, { LogicalPosition, LogicalSize }] = await Promise.all([
        import('@tauri-apps/api/window'),
        import('@tauri-apps/api/dpi'),
      ]);
      const win = getCurrentWindow();
      await win.setSize(new LogicalSize(Math.round(bounds.width), Math.round(bounds.height)));
      await win.setPosition(new LogicalPosition(Math.round(bounds.x), Math.round(bounds.y)));
    },

    async minimize(): Promise<void> {
      const { getCurrentWindow } = await import('@tauri-apps/api/window');
      await getCurrentWindow().minimize();
    },

    async close(): Promise<void> {
      const { getCurrentWindow } = await import('@tauri-apps/api/window');
      await getCurrentWindow().close();
    },

    async destroy(): Promise<void> {
      const { getCurrentWindow } = await import('@tauri-apps/api/window');
      await getCurrentWindow().destroy();
    },

    async onResized(handler): Promise<UnlistenFn> {
      const { getCurrentWindow } = await import('@tauri-apps/api/window');
      const win = getCurrentWindow();
      return await win.onResized(({ payload }) => {
        void win
          .scaleFactor()
          .then((raw) => safeScaleFactor(raw))
          .catch(() => lastKnownScaleFactor)
          .then((scale) => {
            lastKnownScaleFactor = scale;
            const logical = toLogicalSize(payload, scale);
            handler({
              width: logical.width,
              height: logical.height,
              scaleFactor: scale,
            });
          });
      });
    },

    async onMoved(handler): Promise<UnlistenFn> {
      const { getCurrentWindow } = await import('@tauri-apps/api/window');
      const win = getCurrentWindow();
      return await win.onMoved(({ payload }) => {
        void win
          .scaleFactor()
          .then((raw) => safeScaleFactor(raw))
          .catch(() => lastKnownScaleFactor)
          .then((scale) => {
            lastKnownScaleFactor = scale;
            const logical = toLogicalPoint(payload, scale);
            handler({
              x: logical.x,
              y: logical.y,
              scaleFactor: scale,
            });
          });
      });
    },

    async onScaleChanged(handler): Promise<UnlistenFn> {
      const { getCurrentWindow } = await import('@tauri-apps/api/window');
      const win = getCurrentWindow();
      return await win.onScaleChanged(({ payload }) => {
        const scale = safeScaleFactor(payload.scaleFactor);
        lastKnownScaleFactor = scale;
        const logical = toLogicalSize(payload.size, scale);
        handler({
          scaleFactor: scale,
          width: logical.width,
          height: logical.height,
        });
      });
    },

    async onCloseRequested(handler): Promise<UnlistenFn> {
      const { getCurrentWindow } = await import('@tauri-apps/api/window');
      const win = getCurrentWindow();
      return await win.onCloseRequested((event) => handler(event));
    },
  };
}

/** 查询当前窗口已绑定仓库初始快照的冻结 action_dispatch 动作前缀（11A P1-04） */
export const WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX = 'window.bound_repo_snapshot';

/** 新窗口启动查询调用方窗口已绑定仓库的初始快照响应（与后端 action_dispatch 契约 100% 对齐） */
export interface WindowBoundRepoSnapshot {
  windowLabel: string;
  repoId: string;
  snapshot: RepoSnapshot;
}

/** 构造查询调用方窗口绑定仓库初始快照的 action_dispatch actionId（无后缀或带当前窗口标签后缀） */
export function buildWindowBoundRepoSnapshotActionId(
  windowLabel?: string | null,
): string {
  if (windowLabel === undefined || windowLabel === null) {
    return WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX;
  }
  const trimmed = windowLabel.trim();
  if (trimmed.length === 0) {
    return WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX;
  }
  if (hasOperationIdControlChar(trimmed)) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: 'windowLabel 不得包含控制字符。',
      retryable: false,
      details: { reason: 'invalid_window_label' },
    };
    throw err;
  }
  return `${WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX}:${trimmed}`;
}

/** 运行时校验对象是否符合 RepoSnapshot 基础字段结构 */
function isRepoSnapshotLike(raw: unknown): raw is RepoSnapshot {
  if (raw === null || typeof raw !== 'object' || Array.isArray(raw)) {
    return false;
  }
  const repoId: unknown = Reflect.get(raw, 'repoId');
  const worktreePath: unknown = Reflect.get(raw, 'worktreePath');
  const gitDirPath: unknown = Reflect.get(raw, 'gitDirPath');
  const stateVersion: unknown = Reflect.get(raw, 'stateVersion');
  const indexVersion: unknown = Reflect.get(raw, 'indexVersion');
  const headKind: unknown = Reflect.get(raw, 'headKind');
  const operationKind: unknown = Reflect.get(raw, 'operationKind');
  const conflictedPaths: unknown = Reflect.get(raw, 'conflictedPaths');
  const files: unknown = Reflect.get(raw, 'files');
  const allowedActions: unknown = Reflect.get(raw, 'allowedActions');
  return (
    typeof repoId === 'string' &&
    repoId.trim().length > 0 &&
    typeof worktreePath === 'string' &&
    typeof gitDirPath === 'string' &&
    typeof stateVersion === 'number' &&
    Number.isSafeInteger(stateVersion) &&
    typeof indexVersion === 'number' &&
    Number.isSafeInteger(indexVersion) &&
    typeof headKind === 'string' &&
    typeof operationKind === 'string' &&
    Array.isArray(conflictedPaths) &&
    Array.isArray(files) &&
    allowedActions !== null &&
    typeof allowedActions === 'object' &&
    !Array.isArray(allowedActions)
  );
}

/**
 * 解析并强校验后端返回的窗口绑定仓库初始快照响应：
 * - `null` 或 `undefined` 表示当前窗口尚未绑定仓库（安全回退空仓态）；
 * - 非空对象必须严格包含 `windowLabel`、`repoId` 与 `snapshot`，且 `snapshot.repoId === repoId`。
 */
export function parseWindowBoundRepoSnapshotResponse(
  raw: unknown,
): WindowBoundRepoSnapshot | null {
  if (raw === null || raw === undefined) {
    return null;
  }
  if (typeof raw !== 'object' || Array.isArray(raw)) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: '窗口绑定仓库初始快照响应结构非法。',
      retryable: false,
      details: { reason: 'invalid_bound_repo_snapshot_payload' },
    };
    throw err;
  }
  const rawWindowLabel: unknown = Reflect.get(raw, 'windowLabel');
  const rawRepoId: unknown = Reflect.get(raw, 'repoId');
  const rawSnapshot: unknown = Reflect.get(raw, 'snapshot');
  if (
    typeof rawWindowLabel !== 'string' ||
    rawWindowLabel.trim().length === 0 ||
    typeof rawRepoId !== 'string' ||
    rawRepoId.trim().length === 0 ||
    !isRepoSnapshotLike(rawSnapshot) ||
    rawSnapshot.repoId !== rawRepoId
  ) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: '窗口绑定仓库初始快照缺少有效 windowLabel/repoId 或快照归属不一致。',
      retryable: false,
      details: { reason: 'invalid_bound_repo_snapshot_fields' },
    };
    throw err;
  }
  return {
    windowLabel: rawWindowLabel.trim(),
    repoId: rawRepoId,
    snapshot: rawSnapshot,
  };
}

/**
 * 按调用方窗口标签向后端查询当前窗口已绑定的仓库初始快照（11A P1-04）：
 * - 复用冻结 `action_dispatch` 命令（不改动 35 命令表）；
 * - 若当前窗口未绑定任何仓库，返回 `null`。
 */
export async function getWindowBoundRepoSnapshot(
  windowLabel?: string | null,
): Promise<WindowBoundRepoSnapshot | null> {
  const actionId = buildWindowBoundRepoSnapshotActionId(windowLabel);
  const raw = await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
    actionId,
    repoId: null,
  });
  return parseWindowBoundRepoSnapshotResponse(raw);
}

// 统一重导出 M1.1 冻结契约、常量、运行时守卫与调用辅助
export * from './ipc_m11';
