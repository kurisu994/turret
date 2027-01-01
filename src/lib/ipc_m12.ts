// M1.2（Wave 2A & Wave 3A）跨边界 IPC 类型契约、运行时守卫与类型安全调用辅助

import type { InvokeGuardOptions, OperationIpcChannel } from './ipc';
// 仅在函数体内引用 IPC_COMMANDS、invokeCommand 与 invokeCommandWithGuard，避免与 ./ipc 形成顶层值初始化环
import { IPC_COMMANDS, invokeCommand, invokeCommandWithGuard } from './ipc';
import type { RepoSnapshot } from './ipc/models';
import type { SyncOperationResponse, SyncStreamFrame } from './ipc/m11-sync';
import type {
  AppendGitignoreRequest,
  AppendGitignoreResponse,
  ApplyHunkRequest,
  DiscardFilesRequest,
  DiscardFilesResponse,
  PrepareDiscardFilesRequest,
  PrepareDiscardFilesResponse,
} from './ipc/m12-workspace';
import {
  validateAppendGitignoreRequest,
  validateApplyHunkRequest,
  validateDiscardFilesRequest,
  validatePrepareDiscardFilesRequest,
} from './ipc/m12-workspace';
import type {
  StashApplyRequest,
  StashDetailRequest,
  StashDetailResponse,
  StashDropRequest,
  StashListRequest,
  StashListResponse,
  StashMutationResponse,
  StashPopRequest,
  StashSaveRequest,
  StashSaveResponse,
} from './ipc/m12-stash';
import {
  validateStashApplyRequest,
  validateStashDetailRequest,
  validateStashDropRequest,
  validateStashListRequest,
  validateStashPopRequest,
  validateStashSaveRequest,
} from './ipc/m12-stash';
import type {
  ForcePushWithLeaseRequest,
  ResetCommitRequest,
  ResetCommitResponse,
  RevertAbortRequest,
  RevertCommitRequest,
  RevertCommitResponse,
  RevertContinueRequest,
} from './ipc/m12-history';
import {
  validateForcePushWithLeaseRequest,
  validateResetCommitRequest,
  validateRevertAbortRequest,
  validateRevertCommitRequest,
  validateRevertContinueRequest,
} from './ipc/m12-history';
import type {
  RemoteAddRequest,
  RemoteDeleteRequest,
  RemoteListRequest,
  RemoteListResponse,
  RemoteMutationResponse,
  RemotePruneRequest,
  RemotePruneResponse,
  RemoteRenameRequest,
  RemoteSetUrlRequest,
} from './ipc/m12-remotes';
import {
  validateRemoteAddRequest,
  validateRemoteDeleteRequest,
  validateRemoteListRequest,
  validateRemotePruneRequest,
  validateRemoteRenameRequest,
  validateRemoteSetUrlRequest,
} from './ipc/m12-remotes';
import type {
  PrepareTagDeleteRemoteRequest,
  PrepareTagDeleteRemoteResponse,
  TagCreateRequest,
  TagCreateResponse,
  TagDeleteLocalRequest,
  TagDeleteLocalResponse,
  TagDeleteRemoteRequest,
  TagDeleteRemoteResponse,
  TagListRequest,
  TagListResponse,
  TagPushMode,
  TagPushRequest,
  TagPushResponse,
} from './ipc/m12-tags';
import {
  validatePrepareTagDeleteRemoteRequest,
  validateTagCreateRequest,
  validateTagDeleteLocalRequest,
  validateTagDeleteRemoteRequest,
  validateTagListRequest,
  validateTagPushRequest,
} from './ipc/m12-tags';
import {
  assertM11Validation,
  createInvalidInputError,
  isPlainObject,
} from './ipc/validation';
import { NOOP_CHANNEL_HANDLER } from './ipc/channels';

export type {
  AppendGitignoreRequest,
  AppendGitignoreResponse,
  ApplyHunkRequest,
  DiscardExpectedTarget,
  DiscardFileOutcomeKind,
  DiscardFileResult,
  DiscardFilesRequest,
  DiscardFilesResponse,
  DiscardPendingItem,
  DiscardTargetKind,
  HunkAction,
  IgnoreRuleMode,
  M12ValidationOptions,
  PathValidationPlatform,
  PrepareDiscardFilesRequest,
  PrepareDiscardFilesResponse,
} from './ipc/m12-workspace';
export {
  DISCARD_FILE_OUTCOME_KINDS,
  DISCARD_TARGET_KINDS,
  HUNK_ACTIONS,
  IGNORE_RULE_MODES,
  detectHostPathPlatform,
  isDiscardFileOutcomeKind,
  isDiscardTargetKind,
  isHunkAction,
  isIgnoreRuleMode,
  validateAppendGitignoreRequest,
  validateApplyHunkRequest,
  validateDiscardFilesRequest,
  validatePrepareDiscardFilesRequest,
} from './ipc/m12-workspace';

export type {
  StashApplyRequest,
  StashDetailRequest,
  StashDetailResponse,
  StashDropRequest,
  StashDropStatus,
  StashEntry,
  StashFileDiffPreview,
  StashFileEntry,
  StashFileSource,
  StashListRequest,
  StashListResponse,
  StashMutationResponse,
  StashPopRequest,
  StashSaveRequest,
  StashSaveResponse,
} from './ipc/m12-stash';
export {
  STASH_DROP_STATUSES,
  STASH_FILE_SOURCES,
  isStashDropStatus,
  isStashFileSource,
  validateRequiredCommitOidField,
  validateStashApplyRequest,
  validateStashDetailRequest,
  validateStashDropRequest,
  validateStashListRequest,
  validateStashPopRequest,
  validateStashSaveRequest,
  validateStrictTokenField,
} from './ipc/m12-stash';

export type {
  ForcePushWithLeaseRequest,
  ResetCommitRequest,
  ResetCommitResponse,
  ResetMode,
  RevertAbortRequest,
  RevertCommitRequest,
  RevertCommitResponse,
  RevertContinueRequest,
} from './ipc/m12-history';
export {
  RESET_MODES,
  isResetMode,
  validateCanonicalRemoteHeadRefField,
  validateForcePushWithLeaseRequest,
  validateResetCommitRequest,
  validateRevertAbortRequest,
  validateRevertCommitRequest,
  validateRevertContinueRequest,
} from './ipc/m12-history';

export type {
  RemoteAddRequest,
  RemoteDeleteRequest,
  RemoteEntry,
  RemoteListRequest,
  RemoteListResponse,
  RemoteMutationResponse,
  RemotePruneRequest,
  RemotePruneResponse,
  RemoteRenameRequest,
  RemoteSetUrlRequest,
  RemoteUrlEntry,
} from './ipc/m12-remotes';
export {
  validateRemoteAddRequest,
  validateRemoteDeleteRequest,
  validateRemoteListRequest,
  validateRemoteNameField,
  validateRemotePruneRequest,
  validateRemoteRenameRequest,
  validateRemoteSetUrlRequest,
  validateRemoteUrlField,
  validateSha256HexField,
} from './ipc/m12-remotes';

export type {
  PrepareTagDeleteRemoteRequest,
  PrepareTagDeleteRemoteResponse,
  TagCreateRequest,
  TagCreateResponse,
  TagDeleteLocalRequest,
  TagDeleteLocalResponse,
  TagDeleteRemoteRequest,
  TagDeleteRemoteResponse,
  TagEntry,
  TagKind,
  TagListRequest,
  TagListResponse,
  TagPushExpectedRef,
  TagPushMode,
  TagPushRefResult,
  TagPushRefStatus,
  TagPushRequest,
  TagPushResponse,
  TagSignatureStatus,
} from './ipc/m12-tags';
export {
  TAG_KINDS,
  TAG_PUSH_REF_STATUSES,
  TAG_SIGNATURE_STATUSES,
  isTagKind,
  isTagPushRefStatus,
  isTagSignatureStatus,
  validatePrepareTagDeleteRemoteRequest,
  validateTagCreateRequest,
  validateTagDeleteLocalRequest,
  validateTagDeleteRemoteRequest,
  validateTagListRequest,
  validateTagNameField,
  validateTagPushRequest,
} from './ipc/m12-tags';

/** 首次解包后冻结的底层通道句柄快照（用于在外部 beforeInvoke 回调后复查底层通道未被替换或解绑） */
interface UnwrappedForcePushChannel {
  readonly rawChannel: unknown;
  readonly initialOnMessage: unknown;
}

/** 同步检查绑定操作身份的 `OperationIpcChannel` 仍处于存活、非终态、操作身份相等且底层 Channel 与回调未变更（W3A-R2-P1-11） */
function isOperationChannelActiveFor(
  onEvent: unknown,
  expectedOperationId: string,
  expectedRawChannel: unknown,
  expectedOnMessage: unknown,
): boolean {
  if (!isPlainObject(onEvent)) {
    return false;
  }
  if (
    Reflect.get(onEvent, 'isDisposed') === true ||
    Reflect.get(onEvent, 'isClosed') === true ||
    Reflect.get(onEvent, 'isCancelled') === true ||
    Reflect.get(onEvent, 'isTerminal') === true
  ) {
    return false;
  }
  const boundOpId: unknown = Reflect.get(onEvent, 'boundOperationId');
  if (typeof boundOpId !== 'string' || boundOpId !== expectedOperationId) {
    return false;
  }
  const liveRaw: unknown = Reflect.get(onEvent, 'rawChannel');
  if (!Object.is(liveRaw, expectedRawChannel) || !isPlainObject(liveRaw)) {
    return false;
  }
  const liveOnMessage: unknown = Reflect.get(liveRaw, 'onmessage');
  return (
    typeof liveOnMessage === 'function' &&
    liveOnMessage !== NOOP_CHANNEL_HANDLER &&
    Object.is(liveOnMessage, expectedOnMessage)
  );
}

/** 校验并解包安全强推命令的 `OperationIpcChannel`（强制核对 `boundOperationId`、非终态与通道存活状态） */
function validateAndUnwrapM12ForcePushChannel(
  onEvent: unknown,
  expectedOperationId: string,
  commandName: string,
): UnwrappedForcePushChannel {
  if (!isPlainObject(onEvent)) {
    throw createInvalidInputError(
      `${commandName} 需要传入有效的 OperationIpcChannel 通道对象，禁止 null/undefined/非对象/数组。`,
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
  if (Reflect.get(onEvent, 'isTerminal') === true) {
    throw createInvalidInputError(
      `${commandName} 不能复用已到达终态（isTerminal=true）的 onEvent 通道。`,
      {
        command: commandName,
        reason: 'terminal_on_event_channel',
      },
    );
  }
  const boundOpId: unknown = Reflect.get(onEvent, 'boundOperationId');
  if (typeof boundOpId !== 'string' || boundOpId.length === 0) {
    throw createInvalidInputError(
      `${commandName} 要求传入通过 createOperationIpcChannel 绑定操作身份的通道（缺少 boundOperationId）。`,
      {
        command: commandName,
        reason: 'missing_bound_operation_id',
      },
    );
  }
  if (boundOpId !== expectedOperationId) {
    throw createInvalidInputError(
      `${commandName} 的 onEvent 通道绑定了其他 operationId（预期 "${expectedOperationId}"，实际 "${boundOpId}"），已拒绝调用以防流式帧被静默丢弃。`,
      {
        command: commandName,
        reason: 'mismatched_channel_operation_id',
        expectedOperationId,
        boundOperationId: boundOpId,
      },
    );
  }
  const raw: unknown = Reflect.get(onEvent, 'rawChannel');
  if (isPlainObject(raw)) {
    const onMessage: unknown = Reflect.get(raw, 'onmessage');
    if (typeof onMessage === 'function' && onMessage !== NOOP_CHANNEL_HANDLER) {
      return {
        rawChannel: raw,
        initialOnMessage: onMessage,
      };
    }
  }
  throw createInvalidInputError(
    `${commandName} 的 onEvent.rawChannel 必须为包含有效活跃 onmessage 回调函数的通道对象。`,
    {
      command: commandName,
      reason: 'invalid_raw_event_channel',
    },
  );
}

/** 复制并冻结请求对象快照，防止异步准备阶段调用方篡改已确认载荷 */
function freezeConfirmedRequest<T extends object>(snapshot: T): Readonly<T> {
  return Object.freeze(snapshot);
}

// ============================================================================
// Wave 2A：Hunk 局部写、文件 Discard 与追加 `.gitignore`
// ============================================================================

/** 对指定文件的单个 Hunk 执行 Stage / Unstage / Discard 局部写入 */
export async function repoApplyHunk(
  request: ApplyHunkRequest,
): Promise<RepoSnapshot> {
  assertM11Validation(
    validateApplyHunkRequest(request),
    IPC_COMMANDS.REPO_APPLY_HUNK,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_APPLY_HUNK, { request });
}

/** 只读按需计算指定路径的 Discard 确认锚点与绑定版本号，供前端确认弹框展示并原样回传给 `repoDiscardFiles` */
export async function repoPrepareDiscardFiles(
  request: PrepareDiscardFilesRequest,
): Promise<PrepareDiscardFilesResponse> {
  assertM11Validation(
    validatePrepareDiscardFilesRequest(request),
    IPC_COMMANDS.REPO_PREPARE_DISCARD_FILES,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_PREPARE_DISCARD_FILES, {
    request,
  });
}

/** 安全丢弃工作区文件改动（已跟踪文件恢复为 Index，未跟踪文件移入系统废纸篓） */
export async function repoDiscardFiles(
  request: DiscardFilesRequest,
): Promise<DiscardFilesResponse> {
  assertM11Validation(
    validateDiscardFilesRequest(request),
    IPC_COMMANDS.REPO_DISCARD_FILES,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_DISCARD_FILES, { request });
}

/** 向仓库根 `.gitignore` 安全追加精确路径、扩展名或目录忽略规则 */
export async function repoAppendGitignore(
  request: AppendGitignoreRequest,
): Promise<AppendGitignoreResponse> {
  assertM11Validation(
    validateAppendGitignoreRequest(request),
    IPC_COMMANDS.REPO_APPEND_GITIGNORE,
  );
  return await invokeCommand(IPC_COMMANDS.REPO_APPEND_GITIGNORE, { request });
}

// ============================================================================
// Wave 3A：Stash 读写、History 动作（Revert / Reset）与独立安全 Force-Push
// ============================================================================

/** 只读查询当前仓库全部 Stash 条目 */
export async function repoListStashes(
  request: StashListRequest,
): Promise<StashListResponse> {
  assertM11Validation(
    validateStashListRequest(request),
    IPC_COMMANDS.REPO_LIST_STASHES,
  );
  const frozen = freezeConfirmedRequest<StashListRequest>({
    repoId: request.repoId,
  });
  return await invokeCommand(IPC_COMMANDS.REPO_LIST_STASHES, {
    request: frozen,
  });
}

/** 按稳定 `expectedStashOid` 只读查询 Stash 元数据、文件列表与单文件 Diff 预览 */
export async function repoGetStashDetail(
  request: StashDetailRequest,
): Promise<StashDetailResponse> {
  assertM11Validation(
    validateStashDetailRequest(request),
    IPC_COMMANDS.REPO_GET_STASH_DETAIL,
  );
  const snapshot: StashDetailRequest = {
    repoId: request.repoId,
    expectedStashOid: request.expectedStashOid,
  };
  if (request.previewPath !== undefined) {
    snapshot.previewPath = request.previewPath;
  }
  if (request.previewSource !== undefined) {
    snapshot.previewSource = request.previewSource;
  }
  const frozen = freezeConfirmedRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_GET_STASH_DETAIL, {
    request: frozen,
  });
}

/** 在单仓串行写队列内创建 Stash（支持可选备注、包含未跟踪文件与保留暂存区） */
export async function repoStashSave(
  request: StashSaveRequest,
): Promise<StashSaveResponse> {
  assertM11Validation(
    validateStashSaveRequest(request),
    IPC_COMMANDS.REPO_STASH_SAVE,
  );
  const snapshot: StashSaveRequest = {
    repoId: request.repoId,
    includeUntracked: request.includeUntracked ?? false,
    keepIndex: request.keepIndex ?? false,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
    expectedIndexVersion: request.expectedIndexVersion,
  };
  if (request.message !== undefined) {
    snapshot.message = request.message;
  }
  const frozen = freezeConfirmedRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_STASH_SAVE, {
    request: frozen,
  });
}

/** 按稳定 `expectedStashOid` 应用 Stash（成功后保留原条目） */
export async function repoStashApply(
  request: StashApplyRequest,
): Promise<StashMutationResponse> {
  assertM11Validation(
    validateStashApplyRequest(request),
    IPC_COMMANDS.REPO_STASH_APPLY,
  );
  const snapshot: StashApplyRequest = {
    repoId: request.repoId,
    expectedStashOid: request.expectedStashOid,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
    expectedIndexVersion: request.expectedIndexVersion,
  };
  if (request.restoreIndex !== undefined) {
    snapshot.restoreIndex = request.restoreIndex;
  }
  const frozen = freezeConfirmedRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_STASH_APPLY, {
    request: frozen,
  });
}

/** 按稳定 `expectedStashOid` 弹出 Stash（仅干净无冲突成功后原子删除精确条目，冲突绝不丢失） */
export async function repoStashPop(
  request: StashPopRequest,
): Promise<StashMutationResponse> {
  assertM11Validation(
    validateStashPopRequest(request),
    IPC_COMMANDS.REPO_STASH_POP,
  );
  const snapshot: StashPopRequest = {
    repoId: request.repoId,
    expectedStashOid: request.expectedStashOid,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
    expectedIndexVersion: request.expectedIndexVersion,
  };
  if (request.restoreIndex !== undefined) {
    snapshot.restoreIndex = request.restoreIndex;
  }
  const frozen = freezeConfirmedRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_STASH_POP, {
    request: frozen,
  });
}

/** 按稳定 `expectedStashOid` 持锁唯一匹配并原子删除对应 Stash 条目 */
export async function repoStashDrop(
  request: StashDropRequest,
): Promise<StashMutationResponse> {
  assertM11Validation(
    validateStashDropRequest(request),
    IPC_COMMANDS.REPO_STASH_DROP,
  );
  const frozen = freezeConfirmedRequest<StashDropRequest>({
    repoId: request.repoId,
    expectedStashOid: request.expectedStashOid,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
    expectedIndexVersion: request.expectedIndexVersion,
  });
  return await invokeCommand(IPC_COMMANDS.REPO_STASH_DROP, {
    request: frozen,
  });
}

/** 对目标历史提交执行 Revert（支持合并提交 mainline 与可选 noCommit） */
export async function repoRevertCommit(
  request: RevertCommitRequest,
): Promise<RevertCommitResponse> {
  assertM11Validation(
    validateRevertCommitRequest(request),
    IPC_COMMANDS.REPO_REVERT_COMMIT,
  );
  const snapshot: RevertCommitRequest = {
    repoId: request.repoId,
    targetCommitOid: request.targetCommitOid,
    expectedHeadOid: request.expectedHeadOid,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  };
  if (request.mainline !== undefined) {
    snapshot.mainline = request.mainline;
  }
  if (request.noCommit !== undefined) {
    snapshot.noCommit = request.noCommit;
  }
  const frozen = freezeConfirmedRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_REVERT_COMMIT, {
    request: frozen,
  });
}

/** 继续进行中的 Revert 操作（非交互，绝不拉起外部编辑器） */
export async function repoRevertContinue(
  request: RevertContinueRequest,
): Promise<RevertCommitResponse> {
  assertM11Validation(
    validateRevertContinueRequest(request),
    IPC_COMMANDS.REPO_REVERT_CONTINUE,
  );
  const snapshot: RevertContinueRequest = {
    repoId: request.repoId,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  };
  if (request.expectedIndexVersion !== undefined) {
    snapshot.expectedIndexVersion = request.expectedIndexVersion;
  }
  const frozen = freezeConfirmedRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_REVERT_CONTINUE, {
    request: frozen,
  });
}

/** 中止进行中的 Revert 操作并恢复清晰仓库状态 */
export async function repoRevertAbort(
  request: RevertAbortRequest,
): Promise<RevertCommitResponse> {
  assertM11Validation(
    validateRevertAbortRequest(request),
    IPC_COMMANDS.REPO_REVERT_ABORT,
  );
  const snapshot: RevertAbortRequest = {
    repoId: request.repoId,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  };
  if (request.expectedIndexVersion !== undefined) {
    snapshot.expectedIndexVersion = request.expectedIndexVersion;
  }
  const frozen = freezeConfirmedRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_REVERT_ABORT, {
    request: frozen,
  });
}

/** 按 Soft / Mixed / Hard 模式重置当前分支至目标提交 */
export async function repoResetCommit(
  request: ResetCommitRequest,
): Promise<ResetCommitResponse> {
  assertM11Validation(
    validateResetCommitRequest(request),
    IPC_COMMANDS.REPO_RESET_COMMIT,
  );
  const frozen = freezeConfirmedRequest<ResetCommitRequest>({
    repoId: request.repoId,
    targetCommitOid: request.targetCommitOid,
    mode: request.mode,
    expectedHeadOid: request.expectedHeadOid,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
    expectedIndexVersion: request.expectedIndexVersion,
  });
  return await invokeCommand(IPC_COMMANDS.REPO_RESET_COMMIT, {
    request: frozen,
  });
}

/** 执行显式预期 OID 租约安全 Force-Push 并通过绑定操作身份的 `OperationIpcChannel` 接收流式同步帧 */
export async function repoForcePushWithLease(
  request: ForcePushWithLeaseRequest,
  onEvent: OperationIpcChannel<SyncStreamFrame>,
  options?: InvokeGuardOptions,
): Promise<SyncOperationResponse> {
  assertM11Validation(
    validateForcePushWithLeaseRequest(request),
    IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE,
  );
  const frozenRequest = freezeConfirmedRequest<ForcePushWithLeaseRequest>({
    repoId: request.repoId,
    remoteName: request.remoteName,
    expectedPushUrl: request.expectedPushUrl,
    localBranch: request.localBranch,
    expectedLocalOid: request.expectedLocalOid,
    remoteRef: request.remoteRef,
    expectedRemoteOid: request.expectedRemoteOid,
    authMode: request.authMode,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  });
  const unwrappedChannel = validateAndUnwrapM12ForcePushChannel(
    onEvent,
    frozenRequest.operationId,
    IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE,
  );
  const userBeforeInvoke = options?.beforeInvoke;
  const guardedOptions: InvokeGuardOptions = {
    beforeInvoke: () => {
      // W3A-R2-P1-11：先执行调用方外部同步回调，再紧贴原生 invoke 之前最终复查通道存活、非终态、操作身份及底层 Channel 未变更
      if (userBeforeInvoke && !userBeforeInvoke()) {
        return false;
      }
      return isOperationChannelActiveFor(
        onEvent,
        frozenRequest.operationId,
        unwrappedChannel.rawChannel,
        unwrappedChannel.initialOnMessage,
      );
    },
  };
  return await invokeCommandWithGuard(
    IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE,
    {
      request: frozenRequest,
      onEvent: unwrappedChannel.rawChannel,
    },
    guardedOptions,
  );
}

// ============================================================================
// Wave 4A：Remotes（12D.1 / 12D.2）与 Tags（12D.2 / 12E.1）读写及同步封装
// ============================================================================

/** 只读列出当前仓库已配置的全部远端、Fetch/Push URL 与关联分支（12D.2） */
export async function repoListRemotes(
  request: RemoteListRequest,
): Promise<RemoteListResponse> {
  assertM11Validation(
    validateRemoteListRequest(request),
    IPC_COMMANDS.REPO_LIST_REMOTES,
  );
  const frozen = freezeConfirmedRequest<RemoteListRequest>({
    repoId: request.repoId,
  });
  return await invokeCommand(IPC_COMMANDS.REPO_LIST_REMOTES, {
    request: frozen,
  });
}

/** 新增远端（支持可选初始 Push URL，12D.1） */
export async function repoRemoteAdd(
  request: RemoteAddRequest,
): Promise<RemoteMutationResponse> {
  assertM11Validation(
    validateRemoteAddRequest(request),
    IPC_COMMANDS.REPO_REMOTE_ADD,
  );
  const snapshot: RemoteAddRequest = {
    repoId: request.repoId,
    name: request.name,
    fetchUrl: request.fetchUrl,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  };
  if (request.pushUrl !== undefined) {
    snapshot.pushUrl = request.pushUrl;
  }
  const frozen = freezeConfirmedRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_REMOTE_ADD, {
    request: frozen,
  });
}

/** 分别编辑远端 Fetch/Push URL 或恢复 Push URL 继承（12D.1） */
export async function repoRemoteSetUrl(
  request: RemoteSetUrlRequest,
): Promise<RemoteMutationResponse> {
  assertM11Validation(
    validateRemoteSetUrlRequest(request),
    IPC_COMMANDS.REPO_REMOTE_SET_URL,
  );
  const snapshot: RemoteSetUrlRequest = {
    repoId: request.repoId,
    name: request.name,
    resetPushUrlToInherited: request.resetPushUrlToInherited ?? false,
    expectedConfigFingerprint: request.expectedConfigFingerprint,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  };
  if (request.fetchUrl !== undefined) {
    snapshot.fetchUrl = request.fetchUrl;
  }
  if (request.pushUrl !== undefined) {
    snapshot.pushUrl = request.pushUrl;
  }
  if (request.targetFetchUrlEntryId !== undefined) {
    snapshot.targetFetchUrlEntryId = request.targetFetchUrlEntryId;
  }
  if (request.targetPushUrlEntryId !== undefined) {
    snapshot.targetPushUrlEntryId = request.targetPushUrlEntryId;
  }
  if (request.expectedFetchUrl !== undefined) {
    snapshot.expectedFetchUrl = request.expectedFetchUrl;
  }
  if (request.expectedPushUrl !== undefined) {
    snapshot.expectedPushUrl = request.expectedPushUrl;
  }
  const frozen = freezeConfirmedRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_REMOTE_SET_URL, {
    request: frozen,
  });
}

/** 重命名远端并同步配置与追踪引用（12D.1） */
export async function repoRemoteRename(
  request: RemoteRenameRequest,
): Promise<RemoteMutationResponse> {
  assertM11Validation(
    validateRemoteRenameRequest(request),
    IPC_COMMANDS.REPO_REMOTE_RENAME,
  );
  const frozen = freezeConfirmedRequest<RemoteRenameRequest>({
    repoId: request.repoId,
    oldName: request.oldName,
    newName: request.newName,
    expectedConfigFingerprint: request.expectedConfigFingerprint,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  });
  return await invokeCommand(IPC_COMMANDS.REPO_REMOTE_RENAME, {
    request: frozen,
  });
}

/** 删除本地远端配置与追踪引用（不动远端实体及其他远端，12D.1） */
export async function repoRemoteDelete(
  request: RemoteDeleteRequest,
): Promise<RemoteMutationResponse> {
  assertM11Validation(
    validateRemoteDeleteRequest(request),
    IPC_COMMANDS.REPO_REMOTE_DELETE,
  );
  const frozen = freezeConfirmedRequest<RemoteDeleteRequest>({
    repoId: request.repoId,
    name: request.name,
    expectedConfigFingerprint: request.expectedConfigFingerprint,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  });
  return await invokeCommand(IPC_COMMANDS.REPO_REMOTE_DELETE, {
    request: frozen,
  });
}

/** 清理指定远端失效追踪分支并通过绑定操作身份的 `OperationIpcChannel` 接收流式同步帧（12D.1 / Q12） */
export async function repoRemotePrune(
  request: RemotePruneRequest,
  onEvent: OperationIpcChannel<SyncStreamFrame>,
  options?: InvokeGuardOptions,
): Promise<RemotePruneResponse> {
  assertM11Validation(
    validateRemotePruneRequest(request),
    IPC_COMMANDS.REPO_REMOTE_PRUNE,
  );
  const frozenRequest = freezeConfirmedRequest<RemotePruneRequest>({
    repoId: request.repoId,
    name: request.name,
    expectedConfigFingerprint: request.expectedConfigFingerprint,
    authMode: request.authMode,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  });
  const unwrappedChannel = validateAndUnwrapM12ForcePushChannel(
    onEvent,
    frozenRequest.operationId,
    IPC_COMMANDS.REPO_REMOTE_PRUNE,
  );
  const userBeforeInvoke = options?.beforeInvoke;
  const guardedOptions: InvokeGuardOptions = {
    beforeInvoke: () => {
      if (userBeforeInvoke && !userBeforeInvoke()) {
        return false;
      }
      return isOperationChannelActiveFor(
        onEvent,
        frozenRequest.operationId,
        unwrappedChannel.rawChannel,
        unwrappedChannel.initialOnMessage,
      );
    },
  };
  return await invokeCommandWithGuard(
    IPC_COMMANDS.REPO_REMOTE_PRUNE,
    {
      request: frozenRequest,
      onEvent: unwrappedChannel.rawChannel,
    },
    guardedOptions,
  );
}

/** 只读列出当前仓库 `refs/tags/*` 全部标签元数据与可选签名核验结果（12D.2） */
export async function repoListTags(
  request: TagListRequest,
): Promise<TagListResponse> {
  assertM11Validation(
    validateTagListRequest(request),
    IPC_COMMANDS.REPO_LIST_TAGS,
  );
  const frozen = freezeConfirmedRequest<TagListRequest>({
    repoId: request.repoId,
    verifySignatures: request.verifySignatures ?? false,
  });
  return await invokeCommand(IPC_COMMANDS.REPO_LIST_TAGS, {
    request: frozen,
  });
}

/** 创建轻量、附注或 GPG/SSH 签名附注标签（12E.1） */
export async function repoTagCreate(
  request: TagCreateRequest,
): Promise<TagCreateResponse> {
  assertM11Validation(
    validateTagCreateRequest(request),
    IPC_COMMANDS.REPO_TAG_CREATE,
  );
  const snapshot: TagCreateRequest = {
    repoId: request.repoId,
    name: request.name,
    targetRef: request.targetRef,
    expectedTargetOid: request.expectedTargetOid,
    kind: request.kind,
    sign: request.sign ?? false,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  };
  if (request.message !== undefined) {
    snapshot.message = request.message;
  }
  if (request.signingKey !== undefined) {
    snapshot.signingKey = request.signingKey;
  }
  const frozen = freezeConfirmedRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_TAG_CREATE, {
    request: frozen,
  });
}

/** 删除本地标签（严格仅删本地 `refs/tags/<name>`，绝不触碰远端或同名分支，12E.1） */
export async function repoTagDeleteLocal(
  request: TagDeleteLocalRequest,
): Promise<TagDeleteLocalResponse> {
  assertM11Validation(
    validateTagDeleteLocalRequest(request),
    IPC_COMMANDS.REPO_TAG_DELETE_LOCAL,
  );
  const frozen = freezeConfirmedRequest<TagDeleteLocalRequest>({
    repoId: request.repoId,
    name: request.name,
    expectedObjectOid: request.expectedObjectOid,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  });
  return await invokeCommand(IPC_COMMANDS.REPO_TAG_DELETE_LOCAL, {
    request: frozen,
  });
}

/** 推送单个指定标签或全部本地标签到指定远端并接收流式同步帧（12E.1） */
export async function repoTagPush(
  request: TagPushRequest,
  onEvent: OperationIpcChannel<SyncStreamFrame>,
  options?: InvokeGuardOptions,
): Promise<TagPushResponse> {
  assertM11Validation(
    validateTagPushRequest(request),
    IPC_COMMANDS.REPO_TAG_PUSH,
  );
  const frozenMode: TagPushMode =
    request.mode.kind === 'single'
      ? Object.freeze({ kind: 'single', tagName: request.mode.tagName })
      : Object.freeze({ kind: 'all' });
  const frozenExpectedTags = Object.freeze(
    request.expectedTags.map((item) =>
      Object.freeze({
        tagName: item.tagName,
        objectOid: item.objectOid,
      }),
    ),
  );
  const frozenRequest = freezeConfirmedRequest<TagPushRequest>({
    repoId: request.repoId,
    remoteName: request.remoteName,
    expectedPushUrl: request.expectedPushUrl,
    mode: frozenMode,
    expectedTags: [...frozenExpectedTags],
    authMode: request.authMode,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  });
  const unwrappedChannel = validateAndUnwrapM12ForcePushChannel(
    onEvent,
    frozenRequest.operationId,
    IPC_COMMANDS.REPO_TAG_PUSH,
  );
  const userBeforeInvoke = options?.beforeInvoke;
  const guardedOptions: InvokeGuardOptions = {
    beforeInvoke: () => {
      if (userBeforeInvoke && !userBeforeInvoke()) {
        return false;
      }
      return isOperationChannelActiveFor(
        onEvent,
        frozenRequest.operationId,
        unwrappedChannel.rawChannel,
        unwrappedChannel.initialOnMessage,
      );
    },
  };
  return await invokeCommandWithGuard(
    IPC_COMMANDS.REPO_TAG_PUSH,
    {
      request: frozenRequest,
      onEvent: unwrappedChannel.rawChannel,
    },
    guardedOptions,
  );
}

/** 纯只读准备删除远端标签所需的唯一推送端点与远端标签对象 OID（保持 `repo_list_tags` 离线，12E.1 / W4A-R2-P1-05） */
export async function repoPrepareTagDeleteRemote(
  request: PrepareTagDeleteRemoteRequest,
): Promise<PrepareTagDeleteRemoteResponse> {
  assertM11Validation(
    validatePrepareTagDeleteRemoteRequest(request),
    IPC_COMMANDS.REPO_PREPARE_TAG_DELETE_REMOTE,
  );
  const snapshot: PrepareTagDeleteRemoteRequest = {
    repoId: request.repoId,
    remoteName: request.remoteName,
    tagName: request.tagName,
    operationId: request.operationId,
  };
  if (request.authMode !== undefined) {
    snapshot.authMode = request.authMode;
  }
  const frozen = freezeConfirmedRequest(snapshot);
  return await invokeCommand(IPC_COMMANDS.REPO_PREPARE_TAG_DELETE_REMOTE, {
    request: frozen,
  });
}

/** 删除指定远端上的指定标签并接收流式同步帧（严格 `:refs/tags/<name>`，12E.1） */
export async function repoTagDeleteRemote(
  request: TagDeleteRemoteRequest,
  onEvent: OperationIpcChannel<SyncStreamFrame>,
  options?: InvokeGuardOptions,
): Promise<TagDeleteRemoteResponse> {
  assertM11Validation(
    validateTagDeleteRemoteRequest(request),
    IPC_COMMANDS.REPO_TAG_DELETE_REMOTE,
  );
  const frozenRequest = freezeConfirmedRequest<TagDeleteRemoteRequest>({
    repoId: request.repoId,
    remoteName: request.remoteName,
    expectedPushUrl: request.expectedPushUrl,
    tagName: request.tagName,
    expectedRemoteObjectOid: request.expectedRemoteObjectOid,
    authMode: request.authMode,
    operationId: request.operationId,
    expectedStateVersion: request.expectedStateVersion,
  });
  const unwrappedChannel = validateAndUnwrapM12ForcePushChannel(
    onEvent,
    frozenRequest.operationId,
    IPC_COMMANDS.REPO_TAG_DELETE_REMOTE,
  );
  const userBeforeInvoke = options?.beforeInvoke;
  const guardedOptions: InvokeGuardOptions = {
    beforeInvoke: () => {
      if (userBeforeInvoke && !userBeforeInvoke()) {
        return false;
      }
      return isOperationChannelActiveFor(
        onEvent,
        frozenRequest.operationId,
        unwrappedChannel.rawChannel,
        unwrappedChannel.initialOnMessage,
      );
    },
  };
  return await invokeCommandWithGuard(
    IPC_COMMANDS.REPO_TAG_DELETE_REMOTE,
    {
      request: frozenRequest,
      onEvent: unwrappedChannel.rawChannel,
    },
    guardedOptions,
  );
}
