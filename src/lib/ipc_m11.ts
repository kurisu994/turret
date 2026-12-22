// M1.1 跨边界 IPC 类型契约、冻结常量、运行时守卫与类型安全调用辅助

import type {
  CommandError,
  DiffBasis,
  DiffRequest,
  FileChangeStatus,
  IpcChannelLike,
  RepoSnapshot,
} from './ipc';
// 仅在函数体内引用 IPC_COMMANDS、invokeCommand 与 isCommandError，避免与 ./ipc 出现顶层循环依赖 TDZ
import { IPC_COMMANDS, invokeCommand, isCommandError } from './ipc';

// ============================================================================
// 0. 跨边界冻结数值边界常量（与 Rust `ipc_m11.rs` 严格同源）
// ============================================================================

/** JavaScript IEEE-754 安全整数绝对值上界（2^53 - 1，与 Rust `MAX_JS_SAFE_INT` 严格一致） */
export const MAX_JS_SAFE_INT = 9_007_199_254_740_991;

/** 无符号 32 位整数上界（与 Rust `u32::MAX` 严格一致） */
export const MAX_U32 = 4_294_967_295;

/** 提交历史分页单次查询条数硬上限（与 Rust `MAX_HISTORY_PAGE_LIMIT` 严格一致） */
export const MAX_HISTORY_PAGE_LIMIT = 1000;

/** 写操作期望状态版本号最小合法值（与 Rust `MIN_EXPECTED_STATE_VERSION` 严格一致） */
export const MIN_EXPECTED_STATE_VERSION = 1;

// ============================================================================
// 1. 书签与最近列表
// ============================================================================

/** 书签分组文件夹节点 */
export interface BookmarkFolder {
  id: string;
  name: string;
  parentId: string | null;
  sortOrder: number;
}

/** 书签列表展示用的仓库轻量状态摘要 */
export interface BookmarkRepoSummary {
  repoId: string | null;
  headRef: string | null;
  ahead: number;
  behind: number;
  diverged: boolean;
  dirty: boolean;
  lastFetchTimestampMs: number | null;
}

/** 持久化书签条目 */
export interface BookmarkEntry {
  id: string;
  name: string;
  worktreePath: string;
  canonicalGitDirPath: string;
  folderId: string | null;
  sortOrder: number;
  addedAtMs: number;
  summary: BookmarkRepoSummary | null;
}

/** 最近打开仓库记录 */
export interface RecentRepoEntry {
  worktreePath: string;
  canonicalGitDirPath: string;
  displayName: string;
  lastOpenedAtMs: number;
}

/** 书签与最近列表存储快照 */
export interface BookmarkStoreSnapshot {
  schemaVersion: number;
  folders: BookmarkFolder[];
  bookmarks: BookmarkEntry[];
  recents: RecentRepoEntry[];
}

/** 书签与文件夹变更请求（按 kind 判别联合） */
export type BookmarkMutationRequest =
  | {
      kind: 'addBookmark';
      name: string;
      worktreePath: string;
      folderId: string | null;
    }
  | {
      kind: 'updateBookmark';
      bookmarkId: string;
      name: string;
      folderId: string | null;
    }
  | {
      kind: 'removeBookmark';
      bookmarkId: string;
    }
  | {
      kind: 'createFolder';
      name: string;
      parentId: string | null;
    }
  | {
      kind: 'renameFolder';
      folderId: string;
      name: string;
    }
  | {
      kind: 'removeFolder';
      folderId: string;
    }
  | {
      kind: 'reorder';
      folderIds: string[];
      bookmarkIds: string[];
    };

// ============================================================================
// 2. 多仓窗口聚焦与去重打开
// ============================================================================

/** 窗口聚焦或开窗结果枚举常量 */
export const WINDOW_FOCUS_OUTCOMES = [
  'OpenedNew',
  'FocusedExisting',
  'ReservedConcurrent',
] as const;

/** 窗口聚焦或开窗结果类型 */
export type WindowFocusOutcome = (typeof WINDOW_FOCUS_OUTCOMES)[number];

/** 聚焦已有仓库窗口或打开新窗口的请求 */
export interface WindowFocusRequest {
  path: string;
  preferredWindowLabel: string | null;
  requestId: string;
}

/** 聚焦已有仓库窗口或打开新窗口的响应 */
export interface WindowFocusResponse {
  outcome: WindowFocusOutcome;
  windowLabel: string;
  repoId: string;
  canonicalWorktreePath: string;
  canonicalGitDirPath: string;
  snapshot: RepoSnapshot | null;
}

// ============================================================================
// 3. Init 与 Clone 进度和终态
// ============================================================================

/** 初始化新仓库请求 */
export interface InitRepoRequest {
  targetPath: string;
  defaultBranch: string | null;
  operationId: string;
}

/** 初始化新仓库响应 */
export interface InitRepoResponse {
  repoId: string;
  worktreePath: string;
  gitDirPath: string;
  defaultBranch: string;
  snapshot: RepoSnapshot;
}

/** Clone 执行阶段枚举常量 */
export const CLONE_PHASES = [
  'Preparing',
  'Enumerating',
  'Counting',
  'Compressing',
  'Receiving',
  'Resolving',
  'CheckingOut',
  'Verifying',
  'Delivering',
  'CleaningUp',
] as const;

/** Clone 执行阶段类型 */
export type ClonePhase = (typeof CLONE_PHASES)[number];

/** Clone 失败或取消后的临时目录清理状态常量 */
export const CLONE_CLEANUP_STATUSES = [
  'NotNeeded',
  'Cleaned',
  'RetainedUncertain',
  'CleanupFailed',
] as const;

/** Clone 失败或取消后的临时目录清理状态类型 */
export type CloneCleanupStatus = (typeof CLONE_CLEANUP_STATUSES)[number];

/** Clone 终态类别 */
export type CloneTerminalKind = 'completed' | 'failed' | 'cancelled';

/** 克隆远程仓库请求 */
export interface CloneRepoRequest {
  remoteUrl: string;
  targetPath: string;
  branch: string | null;
  authMode: SyncAuthMode;
  operationId: string;
}

/** Clone 流式通道帧（按 kind 判别联合，终态严格互斥） */
export type CloneStreamFrame =
  | {
      kind: 'progress';
      operationId: string;
      seq: number;
      phase: ClonePhase;
      percent: number | null;
      received: number | null;
      total: number | null;
      message: string | null;
    }
  | {
      kind: 'completed';
      operationId: string;
      seq: number;
      repoId: string;
      worktreePath: string;
      canonicalGitDirPath: string;
      stateVersion: number;
    }
  | {
      kind: 'failed';
      operationId: string;
      seq: number;
      error: CommandError;
      cleanupStatus: CloneCleanupStatus;
      retainedTempPath: string | null;
    }
  | {
      kind: 'cancelled';
      operationId: string;
      seq: number;
      cleanupStatus: CloneCleanupStatus;
      retainedTempPath: string | null;
    };

/** Clone 终态帧联合类型 */
export type CloneTerminalFrame = Extract<
  CloneStreamFrame,
  { kind: 'completed' | 'failed' | 'cancelled' }
>;

/** 克隆远程仓库终态响应 */
export interface CloneRepoResponse {
  operationId: string;
  terminalKind: CloneTerminalKind;
  repoId: string | null;
  worktreePath: string | null;
  cleanupStatus: CloneCleanupStatus;
  retainedTempPath: string | null;
}

/** 取消克隆操作请求 */
export interface CloneCancelRequest {
  operationId: string;
}

/** 取消克隆操作响应 */
export interface CloneCancelResponse {
  operationId: string;
  accepted: boolean;
  alreadyTerminal: boolean;
  cleanupStatus: CloneCleanupStatus;
  retainedTempPath: string | null;
}

// ============================================================================
// 4. 单仓身份（严格仅允许 user.name / user.email / commit.gpgSign）
// ============================================================================

/** 单仓身份允许读写的 Git 配置键白名单 */
export const ALLOWED_REPO_IDENTITY_GIT_KEYS = [
  'user.name',
  'user.email',
  'commit.gpgSign',
] as const;

/** 单仓身份允许的 Git 配置键联合类型 */
export type AllowedRepoIdentityGitKey =
  (typeof ALLOWED_REPO_IDENTITY_GIT_KEYS)[number];

/** 单仓身份允许的 Git 配置键别名（与 Rust `RepoIdentityGitConfigKey` 命名保持一致） */
export type RepoIdentityGitConfigKey = AllowedRepoIdentityGitKey;

/** 单仓身份允许读写的字段常量 */
export const REPO_IDENTITY_FIELDS = [
  'userName',
  'userEmail',
  'gpgSign',
] as const;

/** 单仓身份字段枚举 */
export type RepoIdentityField = (typeof REPO_IDENTITY_FIELDS)[number];

/** 单仓身份补丁操作类型常量 */
export const REPO_IDENTITY_PATCH_OPS = ['keep', 'set', 'clear'] as const;

/** 单仓身份补丁操作联合类型 */
export type RepoIdentityPatchOp = (typeof REPO_IDENTITY_PATCH_OPS)[number];

/** 单仓身份字段到 Git 配置键的冻结映射 */
export const REPO_IDENTITY_FIELD_TO_GIT_KEY: Readonly<
  Record<RepoIdentityField, AllowedRepoIdentityGitKey>
> = {
  userName: 'user.name',
  userEmail: 'user.email',
  gpgSign: 'commit.gpgSign',
};

/** commit.gpgSign 三态配置常量 */
export const GPG_SIGN_SETTINGS = ['Inherit', 'Enabled', 'Disabled'] as const;

/** commit.gpgSign 三态配置类型 */
export type GpgSignSetting = (typeof GPG_SIGN_SETTINGS)[number];

/** 身份配置值来源常量 */
export const IDENTITY_VALUE_ORIGINS = [
  'Local',
  'Global',
  'System',
  'Inherited',
  'Unset',
] as const;

/** 身份配置值来源类型 */
export type IdentityValueOrigin = (typeof IDENTITY_VALUE_ORIGINS)[number];

/** 单仓字符串身份字段快照 */
export interface RepoIdentityStringField {
  localValue: string | null;
  effectiveValue: string | null;
  origin: IdentityValueOrigin;
}

/** 单仓 GPG 签名字段快照 */
export interface RepoIdentityGpgSignField {
  localSetting: GpgSignSetting;
  effectiveEnabled: boolean | null;
  origin: IdentityValueOrigin;
}

/** 读取单仓身份配置请求 */
export interface RepoIdentityRequest {
  repoId: string;
}

/** 单仓身份配置快照 */
export interface RepoIdentitySnapshot {
  repoId: string;
  gitDirPath: string;
  commonGitDirPath: string;
  sharesGitDir: boolean;
  configVersion: string;
  userName: RepoIdentityStringField;
  userEmail: RepoIdentityStringField;
  gpgSign: RepoIdentityGpgSignField;
}

/** 字符串字段局部变更补丁 */
export type StringFieldPatch =
  | { op: 'keep' }
  | { op: 'set'; value: string }
  | { op: 'clear' };

/** GPG 签名字段局部变更补丁 */
export type GpgSignFieldPatch =
  | { op: 'keep' }
  | { op: 'set'; value: GpgSignSetting }
  | { op: 'clear' };

/** 更新单仓身份配置请求 */
export interface RepoIdentityUpdateRequest {
  repoId: string;
  operationId: string;
  expectedConfigVersion: string;
  expectedCommonGitDirPath: string;
  userName: StringFieldPatch;
  userEmail: StringFieldPatch;
  gpgSign: GpgSignFieldPatch;
}

/** 单仓身份单个字段的写入结果 */
export interface RepoIdentityFieldWriteResult {
  field: RepoIdentityField;
  gitConfigKey: AllowedRepoIdentityGitKey;
  requestedOp: RepoIdentityPatchOp;
  succeeded: boolean;
  error: CommandError | null;
}

/** 更新单仓身份配置响应 */
export interface RepoIdentityUpdateResponse {
  repoId: string;
  operationId: string;
  allSucceeded: boolean;
  results: RepoIdentityFieldWriteResult[];
  snapshot: RepoIdentitySnapshot;
}

// ============================================================================
// 5. 引用浏览与分支操作
// ============================================================================

/** Git 引用类别常量 */
export const REF_KINDS = ['LocalBranch', 'RemoteBranch', 'Tag'] as const;

/** Git 引用类别类型 */
export type RefKind = (typeof REF_KINDS)[number];

/** 引用选中意图常量（区分仅浏览历史与真实检出） */
export const REF_SELECTION_INTENTS = ['BrowseHistory', 'Checkout'] as const;

/** 引用选中意图类型 */
export type RefSelectionIntent = (typeof REF_SELECTION_INTENTS)[number];

/** 分支相对上游的领先/落后统计 */
export interface RefAheadBehind {
  ahead: number;
  behind: number;
  diverged: boolean;
}

/** 单个引用条目 */
export interface RefEntry {
  fullName: string;
  shortName: string;
  kind: RefKind;
  targetOid: string;
  isHead: boolean;
  upstreamFullName: string | null;
  aheadBehind: RefAheadBehind | null;
  remoteName: string | null;
}

/** 查询仓库引用树请求 */
export interface ListRefsRequest {
  repoId: string;
}

/** 仓库引用树快照 */
export interface RefTreeSnapshot {
  repoId: string;
  stateVersion: number;
  headRef: string | null;
  headOid: string | null;
  dirty: boolean;
  lastFetchTimestampMs: number | null;
  localBranches: RefEntry[];
  remoteBranches: RefEntry[];
  tags: RefEntry[];
}

/** 创建分支请求 */
export interface BranchCreateRequest {
  repoId: string;
  name: string;
  startPoint: string | null;
  checkoutAfterCreate: boolean;
  operationId: string;
  expectedStateVersion: number;
}

/** 重命名分支请求 */
export interface BranchRenameRequest {
  repoId: string;
  oldName: string;
  newName: string;
  operationId: string;
  expectedStateVersion: number;
}

/** 删除分支请求 */
export interface BranchDeleteRequest {
  repoId: string;
  name: string;
  force: boolean;
  operationId: string;
  expectedStateVersion: number;
  /** 可选的确认目标提交 OID（40/64 位十六进制）；提供时后端在写锁内以原子比较更新保护该引用 */
  expectedOid?: string | null;
}

/** 检出引用请求 */
export interface CheckoutRefRequest {
  repoId: string;
  targetRef: string;
  intent: RefSelectionIntent;
  operationId: string;
  expectedStateVersion: number;
}

/** 合并分支请求 */
export interface MergeBranchRequest {
  repoId: string;
  sourceRef: string;
  noFastForward: boolean;
  operationId: string;
  expectedStateVersion: number;
}

/** 变基分支请求 */
export interface RebaseBranchRequest {
  repoId: string;
  ontoRef: string;
  operationId: string;
  expectedStateVersion: number;
}

/** 分支写操作统一响应 */
export interface BranchOperationResponse {
  operationId: string;
  snapshot: RepoSnapshot;
  refs: RefTreeSnapshot;
}

// ============================================================================
// 6. 历史游标、Parent、Commit 详情与 Amend 基准
// ============================================================================

/** 提交历史分页游标 */
export interface CommitHistoryCursor {
  lastOid: string;
  lastCommitterTimestampSec: number;
  offset: number;
}

/** 查询提交历史请求 */
export interface CommitHistoryRequest {
  repoId: string;
  refName: string | null;
  cursor: CommitHistoryCursor | null;
  limit: number;
  requestId: string;
}

/** 提交历史列表摘要条目 */
export interface CommitSummaryEntry {
  oid: string;
  shortOid: string;
  subject: string;
  authorName: string;
  authorEmail: string;
  authorTimestampSec: number;
  committerTimestampSec: number;
  parentOids: string[];
  refBadges: string[];
  isHead: boolean;
  isMerge: boolean;
  isRoot: boolean;
}

/** 提交历史分页响应 */
export interface CommitHistoryPage {
  repoId: string;
  refName: string | null;
  requestId: string;
  stateVersion: number;
  entries: CommitSummaryEntry[];
  nextCursor: CommitHistoryCursor | null;
  hasMore: boolean;
}

/** 提交父节点摘要 */
export interface CommitParentSummary {
  oid: string;
  shortOid: string;
  subject: string;
}

/** 提交变更文件条目 */
export interface CommitFileEntry {
  repoPath: string;
  displayPath: string;
  oldPath: string | null;
  status: FileChangeStatus;
  additions: number | null;
  deletions: number | null;
}

/** 查询提交详情请求 */
export interface CommitDetailRequest {
  repoId: string;
  commitOid: string;
  parentOid: string | null;
  requestId: string;
}

/** 查询提交详情响应 */
export interface CommitDetailResponse {
  repoId: string;
  requestId: string;
  commitOid: string;
  selectedParentOid: string | null;
  parentOids: string[];
  parents: CommitParentSummary[];
  subject: string;
  body: string;
  authorName: string;
  authorEmail: string;
  authorTimestampSec: number;
  committerName: string;
  committerEmail: string;
  committerTimestampSec: number;
  refBadges: string[];
  files: CommitFileEntry[];
}

/** 查询 Amend 基准信息请求 */
export interface AmendBaselineRequest {
  repoId: string;
}

/** Amend 基准信息响应 */
export interface AmendBaselineResponse {
  repoId: string;
  stateVersion: number;
  indexVersion: number;
  headOid: string;
  parentOids: string[];
  subject: string;
  body: string;
  isRootCommit: boolean;
  isMergeCommit: boolean;
  isPushedToUpstream: boolean;
  upstreamRef: string | null;
  canAmendMessageOnly: boolean;
}

// ============================================================================
// 7. 前台认证与远程同步参数
// ============================================================================

/** 远程同步认证模式常量 */
export const SYNC_AUTH_MODES = [
  'foregroundInteractive',
  'nonInteractive',
] as const;

/** 远程同步认证模式类型 */
export type SyncAuthMode = (typeof SYNC_AUTH_MODES)[number];

/** Pull 拉取策略常量 */
export const PULL_STRATEGIES = ['merge', 'rebase'] as const;

/** Pull 拉取策略类型 */
export type PullStrategy = (typeof PULL_STRATEGIES)[number];

/** 远程 Fetch 请求 */
export interface FetchRequest {
  repoId: string;
  remoteName: string | null;
  prune: boolean;
  authMode: SyncAuthMode;
  operationId: string;
  expectedStateVersion: number;
}

/** 远程 Pull 请求 */
export interface PullRequest {
  repoId: string;
  remoteName: string | null;
  branchName: string | null;
  strategy: PullStrategy;
  authMode: SyncAuthMode;
  operationId: string;
  expectedStateVersion: number;
}

/** 远程 Push 请求 */
export interface PushRequest {
  repoId: string;
  remoteName: string | null;
  branchName: string | null;
  setUpstream: boolean;
  publish: boolean;
  authMode: SyncAuthMode;
  operationId: string;
  expectedStateVersion: number;
}

/** 远程同步流式通道帧（按 kind 判别联合） */
export type SyncStreamFrame =
  | {
      kind: 'progress';
      operationId: string;
      seq: number;
      phase: string;
      percent: number | null;
      message: string | null;
    }
  | {
      kind: 'authWaiting';
      operationId: string;
      seq: number;
      promptHint: string | null;
    }
  | {
      kind: 'completed';
      operationId: string;
      seq: number;
      stateVersion: number;
    }
  | {
      kind: 'failed';
      operationId: string;
      seq: number;
      error: CommandError;
    }
  | {
      kind: 'cancelled';
      operationId: string;
      seq: number;
    };

/** 远程同步终态帧联合类型 */
export type SyncTerminalFrame = Extract<
  SyncStreamFrame,
  { kind: 'completed' | 'failed' | 'cancelled' }
>;

/** 远程同步终态响应 */
export interface SyncOperationResponse {
  operationId: string;
  snapshot: RepoSnapshot;
  refs: RefTreeSnapshot;
  rejectedNonFastForward: boolean;
  hasConflicts: boolean;
  diagnosticOutput: string;
  /** 写入已成功但写后快照/引用刷新失败时的标记（后端为 false 时序列化省略） */
  refreshFailed?: boolean;
  /** 写入成功后的刷新失败原因摘要（后端为 None 时序列化省略） */
  refreshError?: string | null;
}

// ============================================================================
// 8. 运行时守卫与序列/请求校验器
// ============================================================================

const ALLOWED_REPO_IDENTITY_GIT_KEY_SET: ReadonlySet<string> = new Set(
  ALLOWED_REPO_IDENTITY_GIT_KEYS,
);
const REPO_IDENTITY_FIELD_SET: ReadonlySet<string> = new Set(
  REPO_IDENTITY_FIELDS,
);
const REPO_IDENTITY_PATCH_OP_SET: ReadonlySet<string> = new Set(
  REPO_IDENTITY_PATCH_OPS,
);
const CLONE_PHASE_SET: ReadonlySet<string> = new Set(CLONE_PHASES);
const CLONE_CLEANUP_STATUS_SET: ReadonlySet<string> = new Set(
  CLONE_CLEANUP_STATUSES,
);
const WINDOW_FOCUS_OUTCOME_SET: ReadonlySet<string> = new Set(
  WINDOW_FOCUS_OUTCOMES,
);
const GPG_SIGN_SETTING_SET: ReadonlySet<string> = new Set(GPG_SIGN_SETTINGS);
const IDENTITY_VALUE_ORIGIN_SET: ReadonlySet<string> = new Set(
  IDENTITY_VALUE_ORIGINS,
);
const REF_KIND_SET: ReadonlySet<string> = new Set(REF_KINDS);
const REF_SELECTION_INTENT_SET: ReadonlySet<string> = new Set(
  REF_SELECTION_INTENTS,
);
const SYNC_AUTH_MODE_SET: ReadonlySet<string> = new Set(SYNC_AUTH_MODES);
const PULL_STRATEGY_SET: ReadonlySet<string> = new Set(PULL_STRATEGIES);
const DIFF_BASIS_SET: ReadonlySet<DiffBasis> = new Set<DiffBasis>([
  'Unstaged',
  'Staged',
  'Commit',
]);
const REPO_IDENTITY_UPDATE_REQUEST_ALLOWED_KEYS: ReadonlySet<string> = new Set([
  'repoId',
  'operationId',
  'expectedConfigVersion',
  'expectedCommonGitDirPath',
  'userName',
  'userEmail',
  'gpgSign',
]);
const PATCH_OP_ONLY_ALLOWED_KEYS: ReadonlySet<string> = new Set(['op']);
const PATCH_SET_ALLOWED_KEYS: ReadonlySet<string> = new Set(['op', 'value']);

/** 判断未知值是否为普通非数组对象 */
function isPlainObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

/** 检查字符串是否包含 NUL、换行符或其他 ASCII 控制字符（0x00..=0x1F 与 0x7F） */
function hasControlChar(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}

/** 检查字符串是否包含任意空白字符或 ASCII 控制字符 */
function hasWhitespaceOrControlChar(value: string): boolean {
  return hasControlChar(value) || /\s/.test(value);
}

/** 校验非空且不含控制字符的字符串 */
function isNonEmptyCleanString(value: unknown): value is string {
  return (
    typeof value === 'string' &&
    value.trim().length > 0 &&
    !hasControlChar(value)
  );
}

/** 判定给定帧 kind 是否属于流式终态（completed / failed / cancelled） */
function isTerminalFrameKind(value: unknown): value is CloneTerminalKind {
  return value === 'completed' || value === 'failed' || value === 'cancelled';
}

/** 判定给定值是否为合法的 JS 有符号安全整数（|n| <= MAX_JS_SAFE_INT） */
export function isSafeJsInt(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    Math.abs(value) <= MAX_JS_SAFE_INT
  );
}

/** 判定给定值是否为合法的非负 JS 安全整数（0..=MAX_JS_SAFE_INT） */
function isSafeNonNegativeInt(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    value >= 0 &&
    value <= MAX_JS_SAFE_INT
  );
}

/** 判定给定值是否为合法的无符号 32 位安全整数（0..=MAX_U32） */
export function isValidU32(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    value >= 0 &&
    value <= MAX_U32
  );
}

/** 判定给定值是否为合法的期望状态版本号（MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT） */
export function isValidExpectedStateVersion(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    value >= MIN_EXPECTED_STATE_VERSION &&
    value <= MAX_JS_SAFE_INT
  );
}

/** 判定给定值是否为合法的历史分页 limit（1..=MAX_HISTORY_PAGE_LIMIT） */
function isValidHistoryLimit(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    value >= 1 &&
    value <= MAX_HISTORY_PAGE_LIMIT
  );
}

/** 判定给定值是否为合法的百分比整数（0..=100） */
function isValidPercent(value: unknown): value is number {
  return (
    typeof value === 'number' &&
    Number.isSafeInteger(value) &&
    value >= 0 &&
    value <= 100
  );
}

/** 判定给定值是否为结构与整数边界均合法的 CommandError */
function isValidCommandErrorValue(value: unknown): value is CommandError {
  if (!isCommandError(value)) {
    return false;
  }
  if (
    value.latestStateVersion !== undefined &&
    !isSafeNonNegativeInt(value.latestStateVersion)
  ) {
    return false;
  }
  if (
    value.latestIndexVersion !== undefined &&
    !isSafeNonNegativeInt(value.latestIndexVersion)
  ) {
    return false;
  }
  return true;
}

/** 构造统一结构的 InvalidInput CommandError */
function createInvalidInputError(
  message: string,
  details: unknown,
): CommandError {
  return {
    code: 'InvalidInput',
    message,
    retryable: false,
    details,
  };
}

/** 契约静态校验通用返回结构 */
export interface M11ValidationResult {
  ok: boolean;
  errors: string[];
}

/** 将契约校验失败结果统一转为 InvalidInput CommandError 抛出 */
function assertM11Validation(
  result: M11ValidationResult,
  commandName: string,
): void {
  if (!result.ok) {
    throw createInvalidInputError(
      `${commandName} 参数校验失败：${result.errors.join('；')}`,
      {
        command: commandName,
        errors: result.errors,
      },
    );
  }
}

/** 判定给定键名是否属于单仓身份允许的 3 个 Git 配置键白名单 */
export function isAllowedRepoIdentityGitKey(
  value: unknown,
): value is AllowedRepoIdentityGitKey {
  return typeof value === 'string' && ALLOWED_REPO_IDENTITY_GIT_KEY_SET.has(value);
}

/** 判定给定值是否为合法的单仓身份字段标识 */
export function isRepoIdentityField(
  value: unknown,
): value is RepoIdentityField {
  return typeof value === 'string' && REPO_IDENTITY_FIELD_SET.has(value);
}

/** 判定给定值是否为合法的单仓身份补丁操作类型 */
export function isRepoIdentityPatchOp(
  value: unknown,
): value is RepoIdentityPatchOp {
  return typeof value === 'string' && REPO_IDENTITY_PATCH_OP_SET.has(value);
}

/** 判定给定值是否为合法的 ClonePhase */
export function isClonePhase(value: unknown): value is ClonePhase {
  return typeof value === 'string' && CLONE_PHASE_SET.has(value);
}

/** 判定给定值是否为合法的 CloneCleanupStatus */
export function isCloneCleanupStatus(
  value: unknown,
): value is CloneCleanupStatus {
  return typeof value === 'string' && CLONE_CLEANUP_STATUS_SET.has(value);
}

/** 判定给定值是否为合法的 WindowFocusOutcome */
export function isWindowFocusOutcome(
  value: unknown,
): value is WindowFocusOutcome {
  return typeof value === 'string' && WINDOW_FOCUS_OUTCOME_SET.has(value);
}

/** 判定给定值是否为合法的 GpgSignSetting */
export function isGpgSignSetting(value: unknown): value is GpgSignSetting {
  return typeof value === 'string' && GPG_SIGN_SETTING_SET.has(value);
}

/** 判定给定值是否为合法的 IdentityValueOrigin */
export function isIdentityValueOrigin(
  value: unknown,
): value is IdentityValueOrigin {
  return typeof value === 'string' && IDENTITY_VALUE_ORIGIN_SET.has(value);
}

/** 判定给定值是否为合法的 RefKind */
export function isRefKind(value: unknown): value is RefKind {
  return typeof value === 'string' && REF_KIND_SET.has(value);
}

/** 判定给定值是否为合法的 RefSelectionIntent */
export function isRefSelectionIntent(
  value: unknown,
): value is RefSelectionIntent {
  return typeof value === 'string' && REF_SELECTION_INTENT_SET.has(value);
}

/** 判定给定值是否为合法的 SyncAuthMode */
export function isSyncAuthMode(value: unknown): value is SyncAuthMode {
  return typeof value === 'string' && SYNC_AUTH_MODE_SET.has(value);
}

/** 判定给定值是否为合法的 PullStrategy */
export function isPullStrategy(value: unknown): value is PullStrategy {
  return typeof value === 'string' && PULL_STRATEGY_SET.has(value);
}

/**
 * 严格判定未知值是否为完整的 CloneStreamFrame（P2-03 / P1-09 / P2-02）：
 * - 逐变体校验全部必填字段、类型与整数安全边界，拒绝 `{ kind: 'completed' }` 等残缺帧；
 * - 进度帧要求 `percent` 为 `null` 或 `0..=100` 整数；`total` 非 `null` 时必须 `> 0` 且 `received <= total`；
 * - 若 `total` 为 `null` 或 `0`，则 `percent` 必须为 `null`。
 */
export function isCloneStreamFrame(frame: unknown): frame is CloneStreamFrame {
  if (!isPlainObject(frame)) {
    return false;
  }

  const kind: unknown = Reflect.get(frame, 'kind');
  const operationId: unknown = Reflect.get(frame, 'operationId');
  const seq: unknown = Reflect.get(frame, 'seq');

  if (!isNonEmptyCleanString(operationId)) {
    return false;
  }
  if (!isSafeNonNegativeInt(seq) || seq < 1) {
    return false;
  }

  switch (kind) {
    case 'progress': {
      const phase: unknown = Reflect.get(frame, 'phase');
      const percent: unknown = Reflect.get(frame, 'percent');
      const received: unknown = Reflect.get(frame, 'received');
      const total: unknown = Reflect.get(frame, 'total');
      const message: unknown = Reflect.get(frame, 'message');

      if (!isClonePhase(phase)) {
        return false;
      }
      if (percent !== null && !isValidPercent(percent)) {
        return false;
      }
      if (received !== null && !isSafeNonNegativeInt(received)) {
        return false;
      }
      if (total !== null && (!isSafeNonNegativeInt(total) || total <= 0)) {
        return false;
      }
      if (total === null && percent !== null) {
        return false;
      }
      if (total !== null && received !== null && received > total) {
        return false;
      }
      if (message !== null && typeof message !== 'string') {
        return false;
      }
      return true;
    }
    case 'completed': {
      const repoId: unknown = Reflect.get(frame, 'repoId');
      const worktreePath: unknown = Reflect.get(frame, 'worktreePath');
      const canonicalGitDirPath: unknown = Reflect.get(
        frame,
        'canonicalGitDirPath',
      );
      const stateVersion: unknown = Reflect.get(frame, 'stateVersion');

      return (
        isNonEmptyCleanString(repoId) &&
        isNonEmptyCleanString(worktreePath) &&
        isNonEmptyCleanString(canonicalGitDirPath) &&
        isValidExpectedStateVersion(stateVersion)
      );
    }
    case 'failed': {
      const error: unknown = Reflect.get(frame, 'error');
      const cleanupStatus: unknown = Reflect.get(frame, 'cleanupStatus');
      const retainedTempPath: unknown = Reflect.get(frame, 'retainedTempPath');

      return (
        isValidCommandErrorValue(error) &&
        isCloneCleanupStatus(cleanupStatus) &&
        (retainedTempPath === null || isNonEmptyCleanString(retainedTempPath))
      );
    }
    case 'cancelled': {
      const cleanupStatus: unknown = Reflect.get(frame, 'cleanupStatus');
      const retainedTempPath: unknown = Reflect.get(frame, 'retainedTempPath');

      return (
        isCloneCleanupStatus(cleanupStatus) &&
        (retainedTempPath === null || isNonEmptyCleanString(retainedTempPath))
      );
    }
    default:
      return false;
  }
}

/** 严格判定未知值是否为完整的 Clone 终态帧（completed / failed / cancelled） */
export function isCloneTerminalFrame(
  frame: unknown,
): frame is CloneTerminalFrame {
  if (!isCloneStreamFrame(frame)) {
    return false;
  }
  return (
    frame.kind === 'completed' ||
    frame.kind === 'failed' ||
    frame.kind === 'cancelled'
  );
}

/**
 * 严格判定未知值是否为完整的 SyncStreamFrame（P2-03 / P1-09）：
 * - 逐变体校验全部必填字段、类型与整数安全边界，拒绝 `{ kind: 'completed' }` 等残缺帧；
 * - 进度帧要求 `phase` 非空且无控制字符、`percent` 为 `null` 或 `0..=100` 整数；
 * - `completed` 要求 `stateVersion` 在 `MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT` 内。
 */
export function isSyncStreamFrame(frame: unknown): frame is SyncStreamFrame {
  if (!isPlainObject(frame)) {
    return false;
  }

  const kind: unknown = Reflect.get(frame, 'kind');
  const operationId: unknown = Reflect.get(frame, 'operationId');
  const seq: unknown = Reflect.get(frame, 'seq');

  if (!isNonEmptyCleanString(operationId)) {
    return false;
  }
  if (!isSafeNonNegativeInt(seq) || seq < 1) {
    return false;
  }

  switch (kind) {
    case 'progress': {
      const phase: unknown = Reflect.get(frame, 'phase');
      const percent: unknown = Reflect.get(frame, 'percent');
      const message: unknown = Reflect.get(frame, 'message');

      if (!isNonEmptyCleanString(phase)) {
        return false;
      }
      if (percent !== null && !isValidPercent(percent)) {
        return false;
      }
      if (message !== null && typeof message !== 'string') {
        return false;
      }
      return true;
    }
    case 'authWaiting': {
      const promptHint: unknown = Reflect.get(frame, 'promptHint');
      return promptHint === null || typeof promptHint === 'string';
    }
    case 'completed': {
      const stateVersion: unknown = Reflect.get(frame, 'stateVersion');
      return isValidExpectedStateVersion(stateVersion);
    }
    case 'failed': {
      const error: unknown = Reflect.get(frame, 'error');
      return isValidCommandErrorValue(error);
    }
    case 'cancelled':
      return true;
    default:
      return false;
  }
}

/** 严格判定未知值是否为完整的远程同步终态帧（completed / failed / cancelled） */
export function isSyncTerminalFrame(
  frame: unknown,
): frame is SyncTerminalFrame {
  if (!isSyncStreamFrame(frame)) {
    return false;
  }
  return (
    frame.kind === 'completed' ||
    frame.kind === 'failed' ||
    frame.kind === 'cancelled'
  );
}

/**
 * 校验 Clone 流式帧序列契约：
 * - 按 operationId 独立分组校验 seq 为 `1..=MAX_JS_SAFE_INT` 的安全整数且严格递增；
 * - 每个 operationId 最多出现 1 个终态帧且终态必须位于该流末尾（拒绝重复终态与终态后追帧）；
 * - 逐变体严格校验必填字段、整数范围与进度不变量（`total > 0`、`received <= total`、`total` 为 `null`/`0` 时 `percent` 必须为 `null`、`percent` 为 `0..=100` 整数）。
 */
export function validateCloneStreamSequence(
  frames: readonly CloneStreamFrame[],
): M11ValidationResult {
  const errors: string[] = [];
  if (!Array.isArray(frames)) {
    return { ok: false, errors: ['frames 必须为数组。'] };
  }

  const stateByOp = new Map<
    string,
    { lastSeq: number | null; terminalKind: CloneTerminalKind | null }
  >();

  for (let index = 0; index < frames.length; index += 1) {
    const rawFrame: unknown = frames[index];
    if (!isPlainObject(rawFrame)) {
      errors.push(`frames[${index}]: 帧必须为普通对象。`);
      continue;
    }

    const opId: unknown = Reflect.get(rawFrame, 'operationId');
    const opLabel = isNonEmptyCleanString(opId) ? opId : '<invalid-operationId>';
    if (!isNonEmptyCleanString(opId)) {
      errors.push(
        `frames[${index}]: operationId 必须为非空且不含控制字符的字符串。`,
      );
    }

    let opState: {
      lastSeq: number | null;
      terminalKind: CloneTerminalKind | null;
    } | null = null;
    if (isNonEmptyCleanString(opId)) {
      opState = stateByOp.get(opId) ?? null;
      if (opState === null) {
        opState = { lastSeq: null, terminalKind: null };
        stateByOp.set(opId, opState);
      }
    }

    const seq: unknown = Reflect.get(rawFrame, 'seq');
    if (!isSafeNonNegativeInt(seq) || seq < 1) {
      errors.push(
        `frames[${index}] (${opLabel}): seq 必须为 1..=${MAX_JS_SAFE_INT} 范围内的安全整数。`,
      );
    } else if (opState !== null) {
      if (opState.lastSeq !== null && seq <= opState.lastSeq) {
        errors.push(
          `frames[${index}] (${opLabel}): seq ${seq} 必须在 ${opState.lastSeq} 之后严格递增。`,
        );
      } else {
        opState.lastSeq = seq;
      }
    }

    const kind: unknown = Reflect.get(rawFrame, 'kind');
    if (opState !== null) {
      if (opState.terminalKind !== null) {
        if (isTerminalFrameKind(kind)) {
          errors.push(
            `frames[${index}] (${opLabel}): 禁止重复终态帧 (duplicate terminal "${kind}" after "${opState.terminalKind}")。`,
          );
        } else {
          errors.push(
            `frames[${index}] (${opLabel}): 终态后追帧 (frame "${String(kind)}" received after terminal "${opState.terminalKind}")。`,
          );
        }
      } else if (isTerminalFrameKind(kind)) {
        opState.terminalKind = kind;
      }
    }

    if (kind === 'progress') {
      const phase: unknown = Reflect.get(rawFrame, 'phase');
      const received: unknown = Reflect.get(rawFrame, 'received');
      const total: unknown = Reflect.get(rawFrame, 'total');
      const percent: unknown = Reflect.get(rawFrame, 'percent');
      const message: unknown = Reflect.get(rawFrame, 'message');

      if (!isClonePhase(phase)) {
        errors.push(
          `frames[${index}] (${opLabel}): 非法 ClonePhase "${String(phase)}"。`,
        );
      }
      if (received !== null && !isSafeNonNegativeInt(received)) {
        errors.push(
          `frames[${index}] (${opLabel}): received 必须为 null 或 0..=${MAX_JS_SAFE_INT} 安全整数。`,
        );
      }
      if (total !== null && (!isSafeNonNegativeInt(total) || total <= 0)) {
        errors.push(
          `frames[${index}] (${opLabel}): total 若非 null 必须为 > 0 且 <= ${MAX_JS_SAFE_INT} 的安全整数。`,
        );
      }
      if ((total === null || total === 0) && percent !== null) {
        errors.push(
          `frames[${index}] (${opLabel}): 未知总量（total === null 或 total === 0）时 percent 必须为 null。`,
        );
      }
      if (percent !== null && !isValidPercent(percent)) {
        errors.push(
          `frames[${index}] (${opLabel}): percent 必须为 null 或 0..=100 整数。`,
        );
      }
      if (
        isSafeNonNegativeInt(total) &&
        total > 0 &&
        isSafeNonNegativeInt(received) &&
        received > total
      ) {
        errors.push(
          `frames[${index}] (${opLabel}): received (${received}) 不得大于 total (${total})。`,
        );
      }
      if (message !== null && typeof message !== 'string') {
        errors.push(
          `frames[${index}] (${opLabel}): message 必须为 null 或字符串。`,
        );
      }
    } else if (kind === 'completed') {
      const repoId: unknown = Reflect.get(rawFrame, 'repoId');
      const worktreePath: unknown = Reflect.get(rawFrame, 'worktreePath');
      const canonicalGitDirPath: unknown = Reflect.get(
        rawFrame,
        'canonicalGitDirPath',
      );
      const stateVersion: unknown = Reflect.get(rawFrame, 'stateVersion');

      if (!isNonEmptyCleanString(repoId)) {
        errors.push(
          `frames[${index}] (${opLabel}): completed 帧缺少合法 repoId。`,
        );
      }
      if (!isNonEmptyCleanString(worktreePath)) {
        errors.push(
          `frames[${index}] (${opLabel}): completed 帧缺少合法 worktreePath。`,
        );
      }
      if (!isNonEmptyCleanString(canonicalGitDirPath)) {
        errors.push(
          `frames[${index}] (${opLabel}): completed 帧缺少合法 canonicalGitDirPath。`,
        );
      }
      if (!isValidExpectedStateVersion(stateVersion)) {
        errors.push(
          `frames[${index}] (${opLabel}): completed 帧 stateVersion 必须为 ${MIN_EXPECTED_STATE_VERSION}..=${MAX_JS_SAFE_INT} 安全整数。`,
        );
      }
    } else if (kind === 'failed') {
      const error: unknown = Reflect.get(rawFrame, 'error');
      const cleanupStatus: unknown = Reflect.get(rawFrame, 'cleanupStatus');
      const retainedTempPath: unknown = Reflect.get(rawFrame, 'retainedTempPath');

      if (!isValidCommandErrorValue(error)) {
        errors.push(
          `frames[${index}] (${opLabel}): failed 帧缺少合法 CommandError。`,
        );
      }
      if (!isCloneCleanupStatus(cleanupStatus)) {
        errors.push(
          `frames[${index}] (${opLabel}): 非法 cleanupStatus "${String(cleanupStatus)}"。`,
        );
      }
      if (retainedTempPath !== null && !isNonEmptyCleanString(retainedTempPath)) {
        errors.push(
          `frames[${index}] (${opLabel}): retainedTempPath 必须为 null 或非空无控制字符字符串。`,
        );
      }
    } else if (kind === 'cancelled') {
      const cleanupStatus: unknown = Reflect.get(rawFrame, 'cleanupStatus');
      const retainedTempPath: unknown = Reflect.get(rawFrame, 'retainedTempPath');

      if (!isCloneCleanupStatus(cleanupStatus)) {
        errors.push(
          `frames[${index}] (${opLabel}): 非法 cleanupStatus "${String(cleanupStatus)}"。`,
        );
      }
      if (retainedTempPath !== null && !isNonEmptyCleanString(retainedTempPath)) {
        errors.push(
          `frames[${index}] (${opLabel}): retainedTempPath 必须为 null 或非空无控制字符字符串。`,
        );
      }
    } else {
      errors.push(
        `frames[${index}] (${opLabel}): 未知 CloneStreamFrame kind "${String(kind)}"。`,
      );
    }
  }

  return { ok: errors.length === 0, errors };
}

/**
 * 校验远程同步流式帧序列契约（Fetch / Pull / Push）：
 * - 按 operationId 独立分组校验 seq 为 `1..=MAX_JS_SAFE_INT` 的安全整数且严格递增；
 * - 每个 operationId 最多出现 1 个终态帧且位于末尾；
 * - 逐变体校验全部必填字段与整数安全上界。
 */
export function validateSyncStreamSequence(
  frames: readonly SyncStreamFrame[],
): M11ValidationResult {
  const errors: string[] = [];
  if (!Array.isArray(frames)) {
    return { ok: false, errors: ['frames 必须为数组。'] };
  }

  const stateByOp = new Map<
    string,
    { lastSeq: number | null; terminalKind: CloneTerminalKind | null }
  >();

  for (let index = 0; index < frames.length; index += 1) {
    const rawFrame: unknown = frames[index];
    if (!isPlainObject(rawFrame)) {
      errors.push(`frames[${index}]: 帧必须为普通对象。`);
      continue;
    }

    const opId: unknown = Reflect.get(rawFrame, 'operationId');
    const opLabel = isNonEmptyCleanString(opId) ? opId : '<invalid-operationId>';
    if (!isNonEmptyCleanString(opId)) {
      errors.push(
        `frames[${index}]: operationId 必须为非空且不含控制字符的字符串。`,
      );
    }

    let opState: {
      lastSeq: number | null;
      terminalKind: CloneTerminalKind | null;
    } | null = null;
    if (isNonEmptyCleanString(opId)) {
      opState = stateByOp.get(opId) ?? null;
      if (opState === null) {
        opState = { lastSeq: null, terminalKind: null };
        stateByOp.set(opId, opState);
      }
    }

    const seq: unknown = Reflect.get(rawFrame, 'seq');
    if (!isSafeNonNegativeInt(seq) || seq < 1) {
      errors.push(
        `frames[${index}] (${opLabel}): seq 必须为 1..=${MAX_JS_SAFE_INT} 范围内的安全整数。`,
      );
    } else if (opState !== null) {
      if (opState.lastSeq !== null && seq <= opState.lastSeq) {
        errors.push(
          `frames[${index}] (${opLabel}): seq ${seq} 必须在 ${opState.lastSeq} 之后严格递增。`,
        );
      } else {
        opState.lastSeq = seq;
      }
    }

    const kind: unknown = Reflect.get(rawFrame, 'kind');
    if (opState !== null) {
      if (opState.terminalKind !== null) {
        if (isTerminalFrameKind(kind)) {
          errors.push(
            `frames[${index}] (${opLabel}): 禁止重复终态帧 (duplicate terminal "${kind}" after "${opState.terminalKind}")。`,
          );
        } else {
          errors.push(
            `frames[${index}] (${opLabel}): 终态后追帧 (frame "${String(kind)}" received after terminal "${opState.terminalKind}")。`,
          );
        }
      } else if (isTerminalFrameKind(kind)) {
        opState.terminalKind = kind;
      }
    }

    if (kind === 'progress') {
      const phase: unknown = Reflect.get(rawFrame, 'phase');
      const percent: unknown = Reflect.get(rawFrame, 'percent');
      const message: unknown = Reflect.get(rawFrame, 'message');

      if (!isNonEmptyCleanString(phase)) {
        errors.push(
          `frames[${index}] (${opLabel}): progress 帧 phase 必须为非空无控制字符字符串。`,
        );
      }
      if (percent !== null && !isValidPercent(percent)) {
        errors.push(
          `frames[${index}] (${opLabel}): percent 必须为 null 或 0..=100 整数。`,
        );
      }
      if (message !== null && typeof message !== 'string') {
        errors.push(
          `frames[${index}] (${opLabel}): message 必须为 null 或字符串。`,
        );
      }
    } else if (kind === 'authWaiting') {
      const promptHint: unknown = Reflect.get(rawFrame, 'promptHint');
      if (promptHint !== null && typeof promptHint !== 'string') {
        errors.push(
          `frames[${index}] (${opLabel}): promptHint 必须为 null 或字符串。`,
        );
      }
    } else if (kind === 'completed') {
      const stateVersion: unknown = Reflect.get(rawFrame, 'stateVersion');
      if (!isValidExpectedStateVersion(stateVersion)) {
        errors.push(
          `frames[${index}] (${opLabel}): completed 帧 stateVersion 必须为 ${MIN_EXPECTED_STATE_VERSION}..=${MAX_JS_SAFE_INT} 安全整数。`,
        );
      }
    } else if (kind === 'failed') {
      const error: unknown = Reflect.get(rawFrame, 'error');
      if (!isValidCommandErrorValue(error)) {
        errors.push(
          `frames[${index}] (${opLabel}): failed 帧缺少合法 CommandError。`,
        );
      }
    } else if (kind !== 'cancelled') {
      errors.push(
        `frames[${index}] (${opLabel}): 未知 SyncStreamFrame kind "${String(kind)}"。`,
      );
    }
  }

  return { ok: errors.length === 0, errors };
}

function validateRequiredNonEmptyField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || value.trim().length === 0) {
    errors.push(`${fieldName} 必须为非空字符串。`);
    return;
  }
  if (hasControlChar(value)) {
    errors.push(`${fieldName} 不得包含 NUL、换行符或控制字符。`);
  }
}

function validateNullableNonEmptyField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (value === null) {
    return;
  }
  validateRequiredNonEmptyField(value, fieldName, errors);
}

function validateRequiredGitArgField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (typeof value !== 'string' || value.trim().length === 0) {
    errors.push(`${fieldName} 必须为非空字符串。`);
    return;
  }
  if (hasWhitespaceOrControlChar(value)) {
    errors.push(`${fieldName} 不得包含空白或控制字符。`);
  }
  if (value.trim().startsWith('-')) {
    errors.push(`${fieldName} 不得以 '-' 开头（防止 Git CLI 选项注入）。`);
  }
}

function validateOptionalGitArgField(
  value: unknown,
  fieldName: string,
  errors: string[],
  allowUndefined = false,
): void {
  if (value === null || (allowUndefined && value === undefined)) {
    return;
  }
  validateRequiredGitArgField(value, fieldName, errors);
}

function validateExpectedStateVersionField(
  value: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (!isValidExpectedStateVersion(value)) {
    errors.push(
      `${fieldName} 必须为 ${MIN_EXPECTED_STATE_VERSION}..=${MAX_JS_SAFE_INT} 范围内的安全整数。`,
    );
  }
}

function validateU32Field(
  value: unknown,
  fieldName: string,
  errors: string[],
  min = 0,
): void {
  if (!isValidU32(value) || value < min) {
    errors.push(`${fieldName} 必须为 ${min}..=${MAX_U32} 范围内的安全整数。`);
  }
}

function validateAllowedKeys(
  record: object,
  allowedKeys: ReadonlySet<string>,
  scopeLabel: string,
  errors: string[],
): void {
  for (const key of Object.keys(record)) {
    if (!allowedKeys.has(key)) {
      errors.push(`${scopeLabel} 包含白名单之外的未知字段 "${key}"。`);
    }
  }
}

function validateStringFieldPatch(
  patch: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (!isPlainObject(patch)) {
    errors.push(`${fieldName} 补丁必须为对象。`);
    return;
  }
  const op: unknown = Reflect.get(patch, 'op');
  if (op === 'keep' || op === 'clear') {
    validateAllowedKeys(
      patch,
      PATCH_OP_ONLY_ALLOWED_KEYS,
      `${fieldName}(op="${op}")`,
      errors,
    );
    return;
  }
  if (op === 'set') {
    validateAllowedKeys(
      patch,
      PATCH_SET_ALLOWED_KEYS,
      `${fieldName}(op="set")`,
      errors,
    );
    const value: unknown = Reflect.get(patch, 'value');
    if (typeof value !== 'string' || value.trim().length === 0) {
      errors.push(`${fieldName}.value 在 op 为 "set" 时必须为非空字符串。`);
      return;
    }
    if (hasControlChar(value)) {
      errors.push(`${fieldName}.value 不得包含 NUL、换行符或控制字符。`);
    }
    return;
  }
  validateAllowedKeys(patch, PATCH_SET_ALLOWED_KEYS, fieldName, errors);
  errors.push(`${fieldName}.op 必须为 "keep"、"set" 或 "clear" 之一。`);
}

function validateGpgSignFieldPatch(
  patch: unknown,
  fieldName: string,
  errors: string[],
): void {
  if (!isPlainObject(patch)) {
    errors.push(`${fieldName} 补丁必须为对象。`);
    return;
  }
  const op: unknown = Reflect.get(patch, 'op');
  if (op === 'keep' || op === 'clear') {
    validateAllowedKeys(
      patch,
      PATCH_OP_ONLY_ALLOWED_KEYS,
      `${fieldName}(op="${op}")`,
      errors,
    );
    return;
  }
  if (op === 'set') {
    validateAllowedKeys(
      patch,
      PATCH_SET_ALLOWED_KEYS,
      `${fieldName}(op="set")`,
      errors,
    );
    const value: unknown = Reflect.get(patch, 'value');
    if (!isGpgSignSetting(value)) {
      errors.push(
        `${fieldName}.value 在 op 为 "set" 时必须为 ${GPG_SIGN_SETTINGS.join(' / ')} 之一。`,
      );
    }
    return;
  }
  validateAllowedKeys(patch, PATCH_SET_ALLOWED_KEYS, fieldName, errors);
  errors.push(`${fieldName}.op 必须为 "keep"、"set" 或 "clear" 之一。`);
}

/**
 * 校验单仓身份更新请求契约（P1-05 严格白名单）：
 * - 对顶层请求与 3 个补丁对象均执行精确白名单键集合校验，拒绝 `userSigningKey` 等未知键及 `keep`/`clear` 多余 `value`；
 * - 校验必填字符串字段非空且无控制字符；
 * - 校验 userName / userEmail 补丁 op 合法且 set 值非空无控制字符，gpgSign set 值为合法三态枚举。
 */
export function validateRepoIdentityUpdateRequest(
  request: RepoIdentityUpdateRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RepoIdentityUpdateRequest 必须为普通对象。'] };
  }

  validateAllowedKeys(
    request,
    REPO_IDENTITY_UPDATE_REQUEST_ALLOWED_KEYS,
    'RepoIdentityUpdateRequest',
    errors,
  );

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateRequiredNonEmptyField(
    request.expectedConfigVersion,
    'expectedConfigVersion',
    errors,
  );
  validateRequiredNonEmptyField(
    request.expectedCommonGitDirPath,
    'expectedCommonGitDirPath',
    errors,
  );

  validateStringFieldPatch(request.userName, 'userName', errors);
  validateStringFieldPatch(request.userEmail, 'userEmail', errors);
  validateGpgSignFieldPatch(request.gpgSign, 'gpgSign', errors);

  return { ok: errors.length === 0, errors };
}

/**
 * 校验提交 Diff 请求契约（P1-06）：
 * - 当 `basis === 'Commit'` 时必须提供非空合法 `commitOid`；
 * - `parentOid` 允许 `null` / `undefined`（根提交相对空树语义）或非空合法 OID 字符串，拒绝空/纯空白字符串；
 * - 校验 `stateVersion` / `indexVersion` 安全整数范围及可选 `hunkIndex` / `chunkIndex` 的 `u32` 边界。
 */
export function validateCommitDiffRequest(
  request: DiffRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['DiffRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredNonEmptyField(request.repoPath, 'repoPath', errors);

  const basis: unknown = Reflect.get(request, 'basis');
  if (typeof basis !== 'string' || !DIFF_BASIS_SET.has(basis as DiffBasis)) {
    errors.push('basis 必须为 "Unstaged"、"Staged" 或 "Commit"。');
  }

  if (typeof request.ignoreWhitespace !== 'boolean') {
    errors.push('ignoreWhitespace 必须为布尔值。');
  }
  if (!isSafeNonNegativeInt(request.stateVersion)) {
    errors.push(
      `stateVersion 必须为 0..=${MAX_JS_SAFE_INT} 范围内的安全整数。`,
    );
  }
  if (!isSafeNonNegativeInt(request.indexVersion)) {
    errors.push(
      `indexVersion 必须为 0..=${MAX_JS_SAFE_INT} 范围内的安全整数。`,
    );
  }
  if (request.requestId !== undefined && request.requestId !== null) {
    validateRequiredNonEmptyField(request.requestId, 'requestId', errors);
  }
  if (request.hunkIndex !== undefined && request.hunkIndex !== null) {
    validateU32Field(request.hunkIndex, 'hunkIndex', errors, 0);
  }
  if (request.chunkIndex !== undefined && request.chunkIndex !== null) {
    validateU32Field(request.chunkIndex, 'chunkIndex', errors, 0);
  }

  if (basis === 'Commit') {
    if (request.commitOid === undefined || request.commitOid === null) {
      errors.push('basis 为 "Commit" 时必须提供非空 commitOid。');
    } else {
      validateRequiredGitArgField(request.commitOid, 'commitOid', errors);
    }
    validateOptionalGitArgField(request.parentOid, 'parentOid', errors, true);
  } else {
    validateOptionalGitArgField(request.commitOid, 'commitOid', errors, true);
    validateOptionalGitArgField(request.parentOid, 'parentOid', errors, true);
  }

  return { ok: errors.length === 0, errors };
}

/**
 * 校验提交历史分页查询请求（P1-09）：
 * - 校验 `limit` 在 `1..=MAX_HISTORY_PAGE_LIMIT`（1000）安全整数范围内；
 * - 校验可选 `refName` 与游标 `cursor` 的 OID、时间戳与非负安全偏移。
 */
export function validateHistoryRequest(
  request: CommitHistoryRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['CommitHistoryRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredNonEmptyField(request.requestId, 'requestId', errors);
  validateOptionalGitArgField(request.refName, 'refName', errors);

  if (!isValidHistoryLimit(request.limit)) {
    errors.push(
      `limit 必须为 1..=${MAX_HISTORY_PAGE_LIMIT} 范围内的安全整数。`,
    );
  }

  if (request.cursor !== null) {
    if (!isPlainObject(request.cursor)) {
      errors.push('cursor 必须为 null 或游标对象。');
    } else {
      validateRequiredGitArgField(
        request.cursor.lastOid,
        'cursor.lastOid',
        errors,
      );
      if (!isSafeJsInt(request.cursor.lastCommitterTimestampSec)) {
        errors.push(
          `cursor.lastCommitterTimestampSec 必须为 |n| <= ${MAX_JS_SAFE_INT} 的安全整数。`,
        );
      }
      if (!isSafeNonNegativeInt(request.cursor.offset)) {
        errors.push(
          `cursor.offset 必须为 0..=${MAX_JS_SAFE_INT} 范围内的安全整数。`,
        );
      }
    }
  }

  return { ok: errors.length === 0, errors };
}

/** 校验提交历史分页查询请求（与 `validateHistoryRequest` 等价导出别名） */
export function validateCommitHistoryRequest(
  request: CommitHistoryRequest,
): M11ValidationResult {
  return validateHistoryRequest(request);
}

/** 校验克隆仓库请求参数 */
export function validateCloneRequest(
  request: CloneRepoRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['CloneRepoRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.remoteUrl, 'remoteUrl', errors);
  if (
    typeof request.remoteUrl === 'string' &&
    request.remoteUrl.trim().startsWith('-')
  ) {
    errors.push("remoteUrl 不得以 '-' 开头（防止 Git CLI 选项注入）。");
  }
  validateRequiredNonEmptyField(request.targetPath, 'targetPath', errors);
  validateOptionalGitArgField(request.branch, 'branch', errors);
  if (!isSyncAuthMode(request.authMode)) {
    errors.push(`authMode 必须为 ${SYNC_AUTH_MODES.join(' / ')} 之一。`);
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);

  return { ok: errors.length === 0, errors };
}

/** 校验远程 Fetch 请求参数 */
export function validateFetchRequest(
  request: FetchRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['FetchRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateOptionalGitArgField(request.remoteName, 'remoteName', errors);
  if (typeof request.prune !== 'boolean') {
    errors.push('prune 必须为布尔值。');
  }
  if (!isSyncAuthMode(request.authMode)) {
    errors.push(`authMode 必须为 ${SYNC_AUTH_MODES.join(' / ')} 之一。`);
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/**
 * 校验同步请求中的单一来源/目标本地分支短名（与 Rust `ipc_m11.rs` 规则严格同源）：
 * - 拒绝 `:` refspec 映射、完整 `refs/` 前缀及 Git 非法分支名字符/结构；
 * - Pull 路径额外观测 `forbidLeadingPlus: true`，禁止 `+` 强推前缀；
 * - Push 路径允许合法本地分支短名（如 `+main`），由后端构造显式 `refs/heads/<src>:refs/heads/<dst>` 映射。
 */
function validateOptionalSyncBranchShortName(
  value: unknown,
  fieldName: string,
  options: { forbidLeadingPlus: boolean },
  errors: string[],
): void {
  if (value === null) {
    return;
  }
  validateRequiredGitArgField(value, fieldName, errors);
  if (typeof value !== 'string') {
    return;
  }
  const trimmed = value.trim();
  if (trimmed.length === 0) {
    return;
  }
  if (trimmed.includes(':')) {
    errors.push(`${fieldName} 不得包含 ':'（禁止携带 src:dst refspec 写入语义）。`);
  }
  if (options.forbidLeadingPlus && trimmed.startsWith('+')) {
    errors.push(`${fieldName} 不得以 '+' 开头（Pull 禁止强制更新前缀）。`);
  }
  if (trimmed.startsWith('refs/')) {
    errors.push(`${fieldName} 必须为分支短名，不得以 'refs/' 开头。`);
  }
  if (trimmed === 'HEAD' || trimmed === '@') {
    errors.push(`${fieldName} 不得为保留名 "${trimmed}"。`);
  }
  if (
    trimmed.includes('..') ||
    trimmed.includes('@{') ||
    trimmed.includes('//') ||
    /[~^?*[\\]/.test(trimmed) ||
    trimmed.startsWith('/') ||
    trimmed.endsWith('/') ||
    trimmed.endsWith('.')
  ) {
    errors.push(`${fieldName} 包含非法的 Git 分支名字符或格式。`);
    return;
  }
  const segments = trimmed.split('/');
  for (const segment of segments) {
    if (
      segment.length === 0 ||
      segment.startsWith('.') ||
      segment.endsWith('.lock')
    ) {
      errors.push(`${fieldName} 的分支路径段 "${segment}" 不符合 Git 引用命名规范。`);
      break;
    }
  }
}

/** 校验远程 Pull 请求参数（收紧 branchName，仅允许合法单一来源分支短名，拒绝 ':'、'+' 与非法分支名） */
export function validatePullRequest(request: PullRequest): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['PullRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateOptionalGitArgField(request.remoteName, 'remoteName', errors);
  validateOptionalSyncBranchShortName(
    request.branchName,
    'branchName',
    { forbidLeadingPlus: true },
    errors,
  );
  if (!isPullStrategy(request.strategy)) {
    errors.push(`strategy 必须为 ${PULL_STRATEGIES.join(' / ')} 之一。`);
  }
  if (!isSyncAuthMode(request.authMode)) {
    errors.push(`authMode 必须为 ${SYNC_AUTH_MODES.join(' / ')} 之一。`);
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/**
 * 校验远程 Push 请求参数（P1-08 & P1-09 & R1-P0-01）：
 * - 拒绝 `:` refspec、`refs/` 前缀及非法分支名字符，允许合法本地分支短名（如 `+main`）；
 * - 严格拒绝 `publish === true && authMode === 'nonInteractive'`（发布推送必须采用前台交互认证）；
 * - 校验 `expectedStateVersion` 位于 `MIN_EXPECTED_STATE_VERSION..=MAX_JS_SAFE_INT`。
 */
export function validatePushRequest(request: PushRequest): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['PushRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateOptionalGitArgField(request.remoteName, 'remoteName', errors);
  validateOptionalSyncBranchShortName(
    request.branchName,
    'branchName',
    { forbidLeadingPlus: false },
    errors,
  );
  if (typeof request.setUpstream !== 'boolean') {
    errors.push('setUpstream 必须为布尔值。');
  }
  if (typeof request.publish !== 'boolean') {
    errors.push('publish 必须为布尔值。');
  }
  if (!isSyncAuthMode(request.authMode)) {
    errors.push(`authMode 必须为 ${SYNC_AUTH_MODES.join(' / ')} 之一。`);
  }
  if (request.publish === true && request.authMode === 'nonInteractive') {
    errors.push(
      'publish 为 true 时禁止使用 nonInteractive 认证模式，必须使用 foregroundInteractive。',
    );
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/**
 * 校验检出引用请求参数（P2-10 & P1-09）：
 * - 仅允许 `intent === 'Checkout'`，严格拒绝 `BrowseHistory` 进入写命令；
 * - 校验必填字段与 `expectedStateVersion` 安全边界。
 */
export function validateCheckoutRefRequest(
  request: CheckoutRefRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['CheckoutRefRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.targetRef, 'targetRef', errors);
  if (!isRefSelectionIntent(request.intent)) {
    errors.push(`intent 必须为 ${REF_SELECTION_INTENTS.join(' / ')} 之一。`);
  } else if (request.intent !== 'Checkout') {
    errors.push(
      'CheckoutRefRequest 仅允许 intent 为 "Checkout"，禁止将只读意图 "BrowseHistory" 传入检出写命令。',
    );
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/** 校验创建分支请求参数 */
export function validateBranchCreateRequest(
  request: BranchCreateRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['BranchCreateRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.name, 'name', errors);
  validateOptionalGitArgField(request.startPoint, 'startPoint', errors);
  if (typeof request.checkoutAfterCreate !== 'boolean') {
    errors.push('checkoutAfterCreate 必须为布尔值。');
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/** 校验重命名分支请求参数 */
export function validateBranchRenameRequest(
  request: BranchRenameRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['BranchRenameRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.oldName, 'oldName', errors);
  validateRequiredGitArgField(request.newName, 'newName', errors);
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/** 校验删除分支请求参数 */
export function validateBranchDeleteRequest(
  request: BranchDeleteRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['BranchDeleteRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.name, 'name', errors);
  if (typeof request.force !== 'boolean') {
    errors.push('force 必须为布尔值。');
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );
  if (request.expectedOid !== undefined && request.expectedOid !== null) {
    if (
      typeof request.expectedOid !== 'string' ||
      !/^[0-9a-fA-F]{40}([0-9a-fA-F]{24})?$/.test(request.expectedOid)
    ) {
      errors.push('expectedOid 必须为 40 位或 64 位十六进制完整提交 OID。');
    }
  }

  return { ok: errors.length === 0, errors };
}

/** 校验合并分支请求参数 */
export function validateMergeBranchRequest(
  request: MergeBranchRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['MergeBranchRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.sourceRef, 'sourceRef', errors);
  if (typeof request.noFastForward !== 'boolean') {
    errors.push('noFastForward 必须为布尔值。');
  }
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/** 校验变基分支请求参数 */
export function validateRebaseBranchRequest(
  request: RebaseBranchRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['RebaseBranchRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.ontoRef, 'ontoRef', errors);
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  validateExpectedStateVersionField(
    request.expectedStateVersion,
    'expectedStateVersion',
    errors,
  );

  return { ok: errors.length === 0, errors };
}

/** 校验初始化新仓库请求参数 */
export function validateInitRepoRequest(
  request: InitRepoRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['InitRepoRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.targetPath, 'targetPath', errors);
  validateOptionalGitArgField(request.defaultBranch, 'defaultBranch', errors);
  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);

  return { ok: errors.length === 0, errors };
}

/** 校验取消克隆请求参数 */
export function validateCloneCancelRequest(
  request: CloneCancelRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['CloneCancelRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.operationId, 'operationId', errors);
  return { ok: errors.length === 0, errors };
}

/** 校验提交详情查询请求参数 */
export function validateCommitDetailRequest(
  request: CommitDetailRequest,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(request)) {
    return { ok: false, errors: ['CommitDetailRequest 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(request.repoId, 'repoId', errors);
  validateRequiredGitArgField(request.commitOid, 'commitOid', errors);
  validateOptionalGitArgField(request.parentOid, 'parentOid', errors);
  validateRequiredNonEmptyField(request.requestId, 'requestId', errors);

  return { ok: errors.length === 0, errors };
}

/** 校验书签文件夹条目（含 `sortOrder` 的 `0..=MAX_U32` 整数边界校验） */
export function validateBookmarkFolder(
  folder: BookmarkFolder,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(folder)) {
    return { ok: false, errors: ['BookmarkFolder 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(folder.id, 'id', errors);
  validateRequiredNonEmptyField(folder.name, 'name', errors);
  validateNullableNonEmptyField(folder.parentId, 'parentId', errors);
  validateU32Field(folder.sortOrder, 'sortOrder', errors, 0);

  return { ok: errors.length === 0, errors };
}

/** 校验书签条目（含 `sortOrder`/`ahead`/`behind` 的 `u32` 边界与时间戳安全整数校验） */
export function validateBookmarkEntry(
  entry: BookmarkEntry,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(entry)) {
    return { ok: false, errors: ['BookmarkEntry 必须为普通对象。'] };
  }

  validateRequiredNonEmptyField(entry.id, 'id', errors);
  validateRequiredNonEmptyField(entry.name, 'name', errors);
  validateRequiredNonEmptyField(entry.worktreePath, 'worktreePath', errors);
  validateRequiredNonEmptyField(
    entry.canonicalGitDirPath,
    'canonicalGitDirPath',
    errors,
  );
  validateNullableNonEmptyField(entry.folderId, 'folderId', errors);
  validateU32Field(entry.sortOrder, 'sortOrder', errors, 0);
  if (!isSafeNonNegativeInt(entry.addedAtMs)) {
    errors.push(`addedAtMs 必须为 0..=${MAX_JS_SAFE_INT} 范围内的安全整数。`);
  }
  if (entry.summary !== null) {
    if (!isPlainObject(entry.summary)) {
      errors.push('summary 必须为 null 或摘要对象。');
    } else {
      validateNullableNonEmptyField(
        entry.summary.repoId,
        'summary.repoId',
        errors,
      );
      validateNullableNonEmptyField(
        entry.summary.headRef,
        'summary.headRef',
        errors,
      );
      validateU32Field(entry.summary.ahead, 'summary.ahead', errors, 0);
      validateU32Field(entry.summary.behind, 'summary.behind', errors, 0);
      if (typeof entry.summary.diverged !== 'boolean') {
        errors.push('summary.diverged 必须为布尔值。');
      }
      if (typeof entry.summary.dirty !== 'boolean') {
        errors.push('summary.dirty 必须为布尔值。');
      }
      if (
        entry.summary.lastFetchTimestampMs !== null &&
        !isSafeNonNegativeInt(entry.summary.lastFetchTimestampMs)
      ) {
        errors.push(
          `summary.lastFetchTimestampMs 必须为 null 或 0..=${MAX_JS_SAFE_INT} 安全整数。`,
        );
      }
    }
  }

  return { ok: errors.length === 0, errors };
}

/** 校验书签存储快照（含 `schemaVersion`、`sortOrder` 与时间戳整数边界） */
export function validateBookmarkStoreSnapshot(
  snapshot: BookmarkStoreSnapshot,
): M11ValidationResult {
  const errors: string[] = [];
  if (!isPlainObject(snapshot)) {
    return { ok: false, errors: ['BookmarkStoreSnapshot 必须为普通对象。'] };
  }

  validateU32Field(snapshot.schemaVersion, 'schemaVersion', errors, 1);

  if (!Array.isArray(snapshot.folders)) {
    errors.push('folders 必须为数组。');
  } else {
    snapshot.folders.forEach((folder, idx) => {
      const res = validateBookmarkFolder(folder);
      for (const err of res.errors) {
        errors.push(`folders[${idx}]: ${err}`);
      }
    });
  }

  if (!Array.isArray(snapshot.bookmarks)) {
    errors.push('bookmarks 必须为数组。');
  } else {
    snapshot.bookmarks.forEach((entry, idx) => {
      const res = validateBookmarkEntry(entry);
      for (const err of res.errors) {
        errors.push(`bookmarks[${idx}]: ${err}`);
      }
    });
  }

  if (!Array.isArray(snapshot.recents)) {
    errors.push('recents 必须为数组。');
  } else {
    snapshot.recents.forEach((recent, idx) => {
      if (!isPlainObject(recent)) {
        errors.push(`recents[${idx}] 必须为普通对象。`);
        return;
      }
      validateRequiredNonEmptyField(
        recent.worktreePath,
        `recents[${idx}].worktreePath`,
        errors,
      );
      validateRequiredNonEmptyField(
        recent.canonicalGitDirPath,
        `recents[${idx}].canonicalGitDirPath`,
        errors,
      );
      validateRequiredNonEmptyField(
        recent.displayName,
        `recents[${idx}].displayName`,
        errors,
      );
      if (!isSafeNonNegativeInt(recent.lastOpenedAtMs)) {
        errors.push(
          `recents[${idx}].lastOpenedAtMs 必须为 0..=${MAX_JS_SAFE_INT} 安全整数。`,
        );
      }
    });
  }

  return { ok: errors.length === 0, errors };
}

/** 校验书签与分组变更请求 */
export function validateBookmarkMutationRequest(
  request: BookmarkMutationRequest,
): M11ValidationResult {
  const errors: string[] = [];
  const raw: unknown = request;
  if (!isPlainObject(raw)) {
    return { ok: false, errors: ['BookmarkMutationRequest 必须为普通对象。'] };
  }

  const kind: unknown = Reflect.get(raw, 'kind');
  switch (kind) {
    case 'addBookmark':
      validateRequiredNonEmptyField(Reflect.get(raw, 'name'), 'name', errors);
      validateRequiredNonEmptyField(
        Reflect.get(raw, 'worktreePath'),
        'worktreePath',
        errors,
      );
      validateNullableNonEmptyField(
        Reflect.get(raw, 'folderId'),
        'folderId',
        errors,
      );
      break;
    case 'updateBookmark':
      validateRequiredNonEmptyField(
        Reflect.get(raw, 'bookmarkId'),
        'bookmarkId',
        errors,
      );
      validateRequiredNonEmptyField(Reflect.get(raw, 'name'), 'name', errors);
      validateNullableNonEmptyField(
        Reflect.get(raw, 'folderId'),
        'folderId',
        errors,
      );
      break;
    case 'removeBookmark':
      validateRequiredNonEmptyField(
        Reflect.get(raw, 'bookmarkId'),
        'bookmarkId',
        errors,
      );
      break;
    case 'createFolder':
      validateRequiredNonEmptyField(Reflect.get(raw, 'name'), 'name', errors);
      validateNullableNonEmptyField(
        Reflect.get(raw, 'parentId'),
        'parentId',
        errors,
      );
      break;
    case 'renameFolder':
      validateRequiredNonEmptyField(
        Reflect.get(raw, 'folderId'),
        'folderId',
        errors,
      );
      validateRequiredNonEmptyField(Reflect.get(raw, 'name'), 'name', errors);
      break;
    case 'removeFolder':
      validateRequiredNonEmptyField(
        Reflect.get(raw, 'folderId'),
        'folderId',
        errors,
      );
      break;
    case 'reorder': {
      const folderIds: unknown = Reflect.get(raw, 'folderIds');
      const bookmarkIds: unknown = Reflect.get(raw, 'bookmarkIds');
      if (!Array.isArray(folderIds)) {
        errors.push('folderIds 必须为字符串数组。');
      } else {
        folderIds.forEach((id, idx) =>
          validateRequiredNonEmptyField(id, `folderIds[${idx}]`, errors),
        );
      }
      if (!Array.isArray(bookmarkIds)) {
        errors.push('bookmarkIds 必须为字符串数组。');
      } else {
        bookmarkIds.forEach((id, idx) =>
          validateRequiredNonEmptyField(id, `bookmarkIds[${idx}]`, errors),
        );
      }
      break;
    }
    default:
      errors.push(`未知的 BookmarkMutationRequest.kind "${String(kind)}"。`);
  }

  return { ok: errors.length === 0, errors };
}

// ============================================================================
// 9. M1.1 类型安全 IPC 调用辅助（22 个命令）
// ============================================================================

/**
 * 严格校验并解包流式命令 `onEvent` 通道参数（P1-02）：
 * - 拒绝 `null`、`undefined`、非对象、数组及已关闭/已取消通道；
 * - 若传入 `IpcChannelLike` / `OperationIpcChannel` 包装器，要求 `rawChannel` 为非空非数组对象且含函数型 `onmessage`；
 * - 若直接传入底层通道对象，要求其本身含函数型 `onmessage`；
 * - 校验不通过时立即抛出 `CommandError`（`code: 'InvalidInput'`）。
 */
function validateAndUnwrapEventChannel(
  onEvent: unknown,
  commandName: string,
): unknown {
  if (!isPlainObject(onEvent)) {
    throw createInvalidInputError(
      `${commandName} 需要传入有效的 onEvent 通道对象，禁止 null/undefined/非对象/数组。`,
      {
        command: commandName,
        reason: 'invalid_on_event_channel',
        receivedType:
          onEvent === null
            ? 'null'
            : Array.isArray(onEvent)
              ? 'array'
              : typeof onEvent,
      },
    );
  }

  if (
    Reflect.get(onEvent, 'isDisposed') === true ||
    Reflect.get(onEvent, 'isClosed') === true ||
    Reflect.get(onEvent, 'isCancelled') === true
  ) {
    throw createInvalidInputError(
      `${commandName} 不能使用已关闭或已取消的 onEvent 通道。`,
      {
        command: commandName,
        reason: 'closed_on_event_channel',
      },
    );
  }

  if ('rawChannel' in onEvent) {
    const raw: unknown = Reflect.get(onEvent, 'rawChannel');
    if (isPlainObject(raw) && typeof Reflect.get(raw, 'onmessage') === 'function') {
      return raw;
    }
    throw createInvalidInputError(
      `${commandName} 的 onEvent.rawChannel 必须为包含 onmessage 回调函数的有效通道对象。`,
      {
        command: commandName,
        reason: 'invalid_raw_event_channel',
      },
    );
  }

  if (typeof Reflect.get(onEvent, 'onmessage') === 'function') {
    return onEvent;
  }

  throw createInvalidInputError(
    `${commandName} 的 onEvent 通道缺少有效的 onmessage 回调函数。`,
    {
      command: commandName,
      reason: 'missing_on_event_onmessage',
    },
  );
}

/** 关闭并回收指定仓库会话 */
export function repoClose(repoId: string): Promise<boolean>;
/** 关闭并回收指定仓库会话（支持参数对象形态） */
export function repoClose(args: { repoId: string }): Promise<boolean>;
export function repoClose(
  repoIdOrArgs: string | { repoId: string },
): Promise<boolean> {
  const repoId =
    typeof repoIdOrArgs === 'string' ? repoIdOrArgs : repoIdOrArgs.repoId;
  return invokeCommand(IPC_COMMANDS.REPO_CLOSE, { repoId });
}

/** 获取书签与最近仓库存储快照 */
export function bookmarksList(): Promise<BookmarkStoreSnapshot> {
  return invokeCommand(IPC_COMMANDS.BOOKMARKS_LIST);
}

/** 执行书签与文件夹变更并获取最新快照 */
export async function bookmarksMutate(
  request: BookmarkMutationRequest,
): Promise<BookmarkStoreSnapshot> {
  assertM11Validation(
    validateBookmarkMutationRequest(request),
    IPC_COMMANDS.BOOKMARKS_MUTATE,
  );
  return await invokeCommand(IPC_COMMANDS.BOOKMARKS_MUTATE, { request });
}

/** 聚焦已打开同仓窗口或打开新仓库窗口 */
export function windowFocusOrOpenRepo(
  request: WindowFocusRequest,
): Promise<WindowFocusResponse> {
  return invokeCommand(IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO, { request });
}

/** 查询仓库本地分支、远程分支与标签引用树 */
export function repoListRefs(
  request: ListRefsRequest,
): Promise<RefTreeSnapshot> {
  return invokeCommand(IPC_COMMANDS.REPO_LIST_REFS, { request });
}

/** 按游标分页查询仓库提交历史（前置校验 limit 与游标边界） */
export async function repoListHistory(
  request: CommitHistoryRequest,
): Promise<CommitHistoryPage> {
  assertM11Validation(
    validateHistoryRequest(request),
    IPC_COMMANDS.REPO_LIST_HISTORY,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_LIST_HISTORY, { request });
}

/** 查询单个提交的元数据、父节点与变更文件列表 */
export async function repoGetCommitDetail(
  request: CommitDetailRequest,
): Promise<CommitDetailResponse> {
  assertM11Validation(
    validateCommitDetailRequest(request),
    IPC_COMMANDS.REPO_GET_COMMIT_DETAIL,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_GET_COMMIT_DETAIL, { request });
}

/** 查询当前 HEAD 的 Amend 基准与保护状态 */
export function repoGetAmendBaseline(
  request: AmendBaselineRequest,
): Promise<AmendBaselineResponse> {
  return invokeCommand(IPC_COMMANDS.REPO_GET_AMEND_BASELINE, { request });
}

/** 在目标目录初始化新的 Git 仓库 */
export async function repoInit(
  request: InitRepoRequest,
): Promise<InitRepoResponse> {
  assertM11Validation(validateInitRepoRequest(request), IPC_COMMANDS.REPO_INIT);
  return await invokeCommand(IPC_COMMANDS.REPO_INIT, { request });
}

/** 克隆远程仓库并通过强制有效的 Channel 接收流式进度与终态帧 */
export async function repoClone(
  request: CloneRepoRequest,
  onEvent: IpcChannelLike<CloneStreamFrame>,
): Promise<CloneRepoResponse> {
  assertM11Validation(validateCloneRequest(request), IPC_COMMANDS.REPO_CLONE);
  const channelArg = validateAndUnwrapEventChannel(
    onEvent,
    IPC_COMMANDS.REPO_CLONE,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_CLONE, {
    request,
    onEvent: channelArg,
  });
}

/** 取消进行中的克隆任务并回报临时目录清理结果 */
export async function repoCloneCancel(
  request: CloneCancelRequest,
): Promise<CloneCancelResponse> {
  assertM11Validation(
    validateCloneCancelRequest(request),
    IPC_COMMANDS.REPO_CLONE_CANCEL,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_CLONE_CANCEL, { request });
}

/** 执行远程 Fetch 并通过强制有效的 Channel 接收进度与认证状态帧 */
export async function repoFetch(
  request: FetchRequest,
  onEvent: IpcChannelLike<SyncStreamFrame>,
): Promise<SyncOperationResponse> {
  assertM11Validation(validateFetchRequest(request), IPC_COMMANDS.REPO_FETCH);
  const channelArg = validateAndUnwrapEventChannel(
    onEvent,
    IPC_COMMANDS.REPO_FETCH,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_FETCH, {
    request,
    onEvent: channelArg,
  });
}

/** 执行远程 Pull 并通过强制有效的 Channel 接收进度与认证状态帧 */
export async function repoPull(
  request: PullRequest,
  onEvent: IpcChannelLike<SyncStreamFrame>,
): Promise<SyncOperationResponse> {
  assertM11Validation(validatePullRequest(request), IPC_COMMANDS.REPO_PULL);
  const channelArg = validateAndUnwrapEventChannel(
    onEvent,
    IPC_COMMANDS.REPO_PULL,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_PULL, {
    request,
    onEvent: channelArg,
  });
}

/** 执行远程 Push 并通过强制有效的 Channel 接收进度与认证状态帧 */
export async function repoPush(
  request: PushRequest,
  onEvent: IpcChannelLike<SyncStreamFrame>,
): Promise<SyncOperationResponse> {
  assertM11Validation(validatePushRequest(request), IPC_COMMANDS.REPO_PUSH);
  const channelArg = validateAndUnwrapEventChannel(
    onEvent,
    IPC_COMMANDS.REPO_PUSH,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_PUSH, {
    request,
    onEvent: channelArg,
  });
}

/** 创建本地分支（可选创建后检出） */
export async function repoBranchCreate(
  request: BranchCreateRequest,
): Promise<BranchOperationResponse> {
  assertM11Validation(
    validateBranchCreateRequest(request),
    IPC_COMMANDS.REPO_BRANCH_CREATE,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_BRANCH_CREATE, { request });
}

/** 重命名本地分支 */
export async function repoBranchRename(
  request: BranchRenameRequest,
): Promise<BranchOperationResponse> {
  assertM11Validation(
    validateBranchRenameRequest(request),
    IPC_COMMANDS.REPO_BRANCH_RENAME,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_BRANCH_RENAME, { request });
}

/** 删除本地分支 */
export async function repoBranchDelete(
  request: BranchDeleteRequest,
): Promise<BranchOperationResponse> {
  assertM11Validation(
    validateBranchDeleteRequest(request),
    IPC_COMMANDS.REPO_BRANCH_DELETE,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_BRANCH_DELETE, { request });
}

/** 检出指定引用（仅允许 Checkout 意图，严格拒绝 BrowseHistory） */
export async function repoCheckoutRef(
  request: CheckoutRefRequest,
): Promise<BranchOperationResponse> {
  assertM11Validation(
    validateCheckoutRefRequest(request),
    IPC_COMMANDS.REPO_CHECKOUT_REF,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_CHECKOUT_REF, { request });
}

/** 将源分支合并到当前分支 */
export async function repoMergeBranch(
  request: MergeBranchRequest,
): Promise<BranchOperationResponse> {
  assertM11Validation(
    validateMergeBranchRequest(request),
    IPC_COMMANDS.REPO_MERGE_BRANCH,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_MERGE_BRANCH, { request });
}

/** 将当前分支变基到目标引用 */
export async function repoRebaseBranch(
  request: RebaseBranchRequest,
): Promise<BranchOperationResponse> {
  assertM11Validation(
    validateRebaseBranchRequest(request),
    IPC_COMMANDS.REPO_REBASE_BRANCH,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_REBASE_BRANCH, { request });
}

/** 读取单仓身份配置快照（user.name / user.email / commit.gpgSign） */
export function repoGetIdentity(
  request: RepoIdentityRequest,
): Promise<RepoIdentitySnapshot> {
  return invokeCommand(IPC_COMMANDS.REPO_GET_IDENTITY, { request });
}

/** 更新单仓本地身份配置（严格限定 user.name / user.email / commit.gpgSign 白名单） */
export async function repoSetIdentity(
  request: RepoIdentityUpdateRequest,
): Promise<RepoIdentityUpdateResponse> {
  assertM11Validation(
    validateRepoIdentityUpdateRequest(request),
    IPC_COMMANDS.REPO_SET_IDENTITY,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_SET_IDENTITY, { request });
}
