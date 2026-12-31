// M1.1 跨边界 IPC 类型契约、冻结常量、运行时守卫与类型安全调用辅助

import type { InvokeGuardOptions, IpcChannelLike } from './ipc';
// 仅在函数体内引用 IPC_COMMANDS 与 invokeCommand，保留与原入口 ./ipc 的两入口值引用环
import { IPC_COMMANDS, invokeCommand, invokeCommandWithGuard } from './ipc';
import type {
  BookmarkMutationRequest, BookmarkStoreSnapshot,
} from './ipc/m11-bookmarks';
import type {
  CloneCancelRequest, CloneCancelResponse, CloneRepoRequest, CloneRepoResponse,
  CloneStreamFrame, InitRepoRequest, InitRepoResponse,
} from './ipc/m11-clone';
import type {
  AmendBaselineRequest, AmendBaselineResponse, CommitDetailRequest,
  CommitDetailResponse, CommitHistoryPage, CommitHistoryRequest,
} from './ipc/m11-history';
import type {
  RepoIdentityRequest, RepoIdentitySnapshot, RepoIdentityUpdateRequest,
  RepoIdentityUpdateResponse,
} from './ipc/m11-identity';
import type {
  BranchCreateRequest, BranchDeleteRequest, BranchOperationResponse,
  BranchRenameRequest, CheckoutRefRequest, ListRefsRequest, MergeBranchRequest,
  RebaseBranchRequest, RefTreeSnapshot,
} from './ipc/m11-refs';
import type {
  FetchRequest, PullRequest, PushRequest, SyncOperationResponse, SyncStreamFrame,
} from './ipc/m11-sync';
import type {
  WindowFocusRequest, WindowFocusResponse,
} from './ipc/window';
import {
  assertM11Validation, createInvalidInputError, isPlainObject,
} from './ipc/validation';
import { validateBookmarkMutationRequest } from './ipc/m11-bookmarks';
import {
  validateCloneCancelRequest, validateCloneRequest, validateInitRepoRequest,
} from './ipc/m11-clone';
import {
  validateCommitDetailRequest, validateHistoryRequest,
} from './ipc/m11-history';
import { validateRepoIdentityUpdateRequest } from './ipc/m11-identity';
import {
  validateBranchCreateRequest, validateBranchDeleteRequest,
  validateBranchRenameRequest, validateCheckoutRefRequest, validateMergeBranchRequest,
  validateRebaseBranchRequest,
} from './ipc/m11-refs';
import {
  validateFetchRequest, validatePullRequest, validatePushRequest,
} from './ipc/m11-sync';

export {
  MAX_HISTORY_PAGE_LIMIT, MAX_JS_SAFE_INT, MAX_U32, MIN_EXPECTED_STATE_VERSION,
  isSafeJsInt, isValidExpectedStateVersion, isValidU32,
} from './ipc/validation';
export type { M11ValidationResult } from './ipc/validation';
export type {
  BookmarkEntry, BookmarkFolder, BookmarkMutationRequest, BookmarkRepoSummary,
  BookmarkStoreSnapshot, RecentRepoEntry,
} from './ipc/m11-bookmarks';
export {
  validateBookmarkEntry, validateBookmarkFolder, validateBookmarkMutationRequest,
  validateBookmarkStoreSnapshot,
} from './ipc/m11-bookmarks';
export type {
  CloneCancelRequest, CloneCancelResponse, CloneCleanupStatus, ClonePhase,
  CloneRepoRequest, CloneRepoResponse, CloneStreamFrame, CloneTerminalFrame,
  CloneTerminalKind, InitRepoRequest, InitRepoResponse,
} from './ipc/m11-clone';
export {
  CLONE_CLEANUP_STATUSES, CLONE_PHASES, isCloneCleanupStatus, isClonePhase,
  isCloneStreamFrame, isCloneTerminalFrame, validateCloneCancelRequest,
  validateCloneRequest, validateCloneStreamSequence, validateInitRepoRequest,
} from './ipc/m11-clone';
export type {
  AmendBaselineRequest, AmendBaselineResponse, CommitDetailRequest,
  CommitDetailResponse, CommitFileEntry, CommitHistoryCursor, CommitHistoryPage,
  CommitHistoryRequest, CommitParentSummary, CommitSummaryEntry,
} from './ipc/m11-history';
export {
  validateCommitDetailRequest, validateCommitDiffRequest,
  validateCommitHistoryRequest, validateHistoryRequest,
} from './ipc/m11-history';
export type {
  AllowedRepoIdentityGitKey, GpgSignFieldPatch, GpgSignSetting, IdentityValueOrigin,
  RepoIdentityField, RepoIdentityFieldWriteResult, RepoIdentityGitConfigKey,
  RepoIdentityGpgSignField, RepoIdentityPatchOp, RepoIdentityRequest,
  RepoIdentitySnapshot, RepoIdentityStringField, RepoIdentityUpdateRequest,
  RepoIdentityUpdateResponse, StringFieldPatch,
} from './ipc/m11-identity';
export {
  ALLOWED_REPO_IDENTITY_GIT_KEYS, GPG_SIGN_SETTINGS, IDENTITY_VALUE_ORIGINS,
  REPO_IDENTITY_FIELDS, REPO_IDENTITY_FIELD_TO_GIT_KEY, REPO_IDENTITY_PATCH_OPS,
  isAllowedRepoIdentityGitKey, isGpgSignSetting, isIdentityValueOrigin,
  isRepoIdentityField, isRepoIdentityPatchOp, validateRepoIdentityUpdateRequest,
} from './ipc/m11-identity';
export type {
  BranchCreateRequest, BranchDeleteRequest, BranchOperationResponse,
  BranchRenameRequest, CheckoutRefRequest, ListRefsRequest, MergeBranchRequest,
  RebaseBranchRequest, RefAheadBehind, RefEntry, RefKind, RefSelectionIntent,
  RefTreeSnapshot,
} from './ipc/m11-refs';
export {
  REF_KINDS, REF_SELECTION_INTENTS, isRefKind, isRefSelectionIntent,
  validateBranchCreateRequest, validateBranchDeleteRequest,
  validateBranchRenameRequest, validateCheckoutRefRequest, validateMergeBranchRequest,
  validateRebaseBranchRequest,
} from './ipc/m11-refs';
export type {
  FetchRequest, PullRequest, PushRequest, PullStrategy, SyncAuthMode,
  SyncOperationResponse, SyncStreamFrame, SyncTerminalFrame,
} from './ipc/m11-sync';
export {
  PULL_STRATEGIES, SYNC_AUTH_MODES, isPullStrategy, isSyncAuthMode, isSyncStreamFrame,
  isSyncTerminalFrame, validateFetchRequest, validatePullRequest, validatePushRequest,
  validateSyncStreamSequence,
} from './ipc/m11-sync';
export type {
  WindowFocusOutcome, WindowFocusRequest, WindowFocusResponse,
} from './ipc/window';
export {
  WINDOW_FOCUS_OUTCOMES, isWindowFocusOutcome,
} from './ipc/window';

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

/** 执行远程 Fetch 并通过强制有效的 Channel 接收进度与认证状态帧（支持在紧贴底层 invoke 前执行同步门禁，R5-P1-04） */
export async function repoFetch(
  request: FetchRequest,
  onEvent: IpcChannelLike<SyncStreamFrame>,
  options?: InvokeGuardOptions,
): Promise<SyncOperationResponse> {
  assertM11Validation(validateFetchRequest(request), IPC_COMMANDS.REPO_FETCH);
  const channelArg = validateAndUnwrapEventChannel(
    onEvent,
    IPC_COMMANDS.REPO_FETCH,
  );
  return await invokeCommandWithGuard(
    IPC_COMMANDS.REPO_FETCH,
    {
      request,
      onEvent: channelArg,
    },
    options,
  );
}

/** 执行远程 Pull 并通过强制有效的 Channel 接收进度与认证状态帧（支持在紧贴底层 invoke 前执行同步门禁，R5-P1-04） */
export async function repoPull(
  request: PullRequest,
  onEvent: IpcChannelLike<SyncStreamFrame>,
  options?: InvokeGuardOptions,
): Promise<SyncOperationResponse> {
  assertM11Validation(validatePullRequest(request), IPC_COMMANDS.REPO_PULL);
  const channelArg = validateAndUnwrapEventChannel(
    onEvent,
    IPC_COMMANDS.REPO_PULL,
  );
  return await invokeCommandWithGuard(
    IPC_COMMANDS.REPO_PULL,
    {
      request,
      onEvent: channelArg,
    },
    options,
  );
}

/** 执行远程 Push 并通过强制有效的 Channel 接收进度与认证状态帧（支持在紧贴底层 invoke 前执行同步门禁，R5-P1-04） */
export async function repoPush(
  request: PushRequest,
  onEvent: IpcChannelLike<SyncStreamFrame>,
  options?: InvokeGuardOptions,
): Promise<SyncOperationResponse> {
  assertM11Validation(validatePushRequest(request), IPC_COMMANDS.REPO_PUSH);
  const channelArg = validateAndUnwrapEventChannel(
    onEvent,
    IPC_COMMANDS.REPO_PUSH,
  );
  return await invokeCommandWithGuard(
    IPC_COMMANDS.REPO_PUSH,
    {
      request,
      onEvent: channelArg,
    },
    options,
  );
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
