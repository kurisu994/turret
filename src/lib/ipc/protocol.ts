// IPC 命令注册表、流式帧/事件信封与 Channel 协议类型

import type { CommandError } from './errors';
import type { DiffRequest, DiffResponse, DiffThresholds } from './diff';
import type { OpenInEditorRequest, OpenInEditorResult } from './editor';
import type {
  LayoutSnapshot,
  PlatformTarget,
  RepoSnapshot,
  WindowKind,
} from './models';
import type {
  BookmarkMutationRequest,
  BookmarkStoreSnapshot,
} from './m11-bookmarks';
import type {
  WindowFocusRequest,
  WindowFocusResponse,
} from './window';
import type {
  CloneCancelRequest,
  CloneCancelResponse,
  CloneRepoRequest,
  CloneRepoResponse,
  InitRepoRequest,
  InitRepoResponse,
} from './m11-clone';
import type {
  RepoIdentityRequest,
  RepoIdentitySnapshot,
  RepoIdentityUpdateRequest,
  RepoIdentityUpdateResponse,
} from './m11-identity';
import type {
  BranchCreateRequest,
  BranchDeleteRequest,
  BranchOperationResponse,
  BranchRenameRequest,
  CheckoutRefRequest,
  ListRefsRequest,
  MergeBranchRequest,
  RebaseBranchRequest,
  RefTreeSnapshot,
} from './m11-refs';
import type {
  AmendBaselineRequest,
  AmendBaselineResponse,
  CommitDetailRequest,
  CommitDetailResponse,
  CommitHistoryPage,
  CommitHistoryRequest,
} from './m11-history';
import type {
  FetchRequest,
  PullRequest,
  PushRequest,
  SyncOperationResponse,
} from './m11-sync';
import type {
  AppendGitignoreRequest,
  AppendGitignoreResponse,
  ApplyHunkRequest,
  DiscardFilesRequest,
  DiscardFilesResponse,
  PrepareDiscardFilesRequest,
  PrepareDiscardFilesResponse,
} from './m12-workspace';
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
} from './m12-stash';
import type {
  ForcePushWithLeaseRequest,
  ResetCommitRequest,
  ResetCommitResponse,
  RevertAbortRequest,
  RevertCommitRequest,
  RevertCommitResponse,
  RevertContinueRequest,
} from './m12-history';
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
} from './m12-remotes';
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
  TagPushRequest,
  TagPushResponse,
} from './m12-tags';
import type {
  ExecuteUndoRequest,
  ExecuteUndoResponse,
  UndoPreviewRequest,
  UndoPreviewResponse,
  UndoStateRequest,
  UndoStateResponse,
} from './m2-undo';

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
  /** 是否处于 D0 隔离模式（由 TURRET_ISOLATED_DATA_DIR 启用；可选字段，兼容旧响应） */
  isolatedMode?: boolean;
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
  REPO_OPEN_IN_EDITOR: 'repo_open_in_editor',
  // M1.2 Wave 2A 冻结命令（4 个）
  REPO_APPLY_HUNK: 'repo_apply_hunk',
  REPO_PREPARE_DISCARD_FILES: 'repo_prepare_discard_files',
  REPO_DISCARD_FILES: 'repo_discard_files',
  REPO_APPEND_GITIGNORE: 'repo_append_gitignore',
  // M1.2 Wave 3A 冻结命令（11 个：Stash 读写 + Revert/Reset + 显式租约安全强推）
  REPO_LIST_STASHES: 'repo_list_stashes',
  REPO_GET_STASH_DETAIL: 'repo_get_stash_detail',
  REPO_STASH_SAVE: 'repo_stash_save',
  REPO_STASH_APPLY: 'repo_stash_apply',
  REPO_STASH_POP: 'repo_stash_pop',
  REPO_STASH_DROP: 'repo_stash_drop',
  REPO_REVERT_COMMIT: 'repo_revert_commit',
  REPO_REVERT_CONTINUE: 'repo_revert_continue',
  REPO_REVERT_ABORT: 'repo_revert_abort',
  REPO_RESET_COMMIT: 'repo_reset_commit',
  REPO_FORCE_PUSH_WITH_LEASE: 'repo_force_push_with_lease',
  // M1.2 Wave 4A 冻结命令（12 个：Remotes 读写与 Prune + Tags 元数据与本地/远端管理及删除准备探针）
  REPO_LIST_REMOTES: 'repo_list_remotes',
  REPO_REMOTE_ADD: 'repo_remote_add',
  REPO_REMOTE_SET_URL: 'repo_remote_set_url',
  REPO_REMOTE_RENAME: 'repo_remote_rename',
  REPO_REMOTE_DELETE: 'repo_remote_delete',
  REPO_REMOTE_PRUNE: 'repo_remote_prune',
  REPO_LIST_TAGS: 'repo_list_tags',
  REPO_TAG_CREATE: 'repo_tag_create',
  REPO_TAG_DELETE_LOCAL: 'repo_tag_delete_local',
  REPO_TAG_PUSH: 'repo_tag_push',
  REPO_PREPARE_TAG_DELETE_REMOTE: 'repo_prepare_tag_delete_remote',
  REPO_TAG_DELETE_REMOTE: 'repo_tag_delete_remote',
  // M2 Wave 1A 冻结命令（3 个：仓库级内存撤销栈查询、预览与执行）
  REPO_GET_UNDO_STATE: 'repo_get_undo_state',
  REPO_PREVIEW_UNDO: 'repo_preview_undo',
  REPO_EXECUTE_UNDO: 'repo_execute_undo',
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
  repo_open_in_editor: { request: OpenInEditorRequest };
  // M1.2 Wave 2A 冻结命令参数（4 个）
  repo_apply_hunk: { request: ApplyHunkRequest };
  repo_prepare_discard_files: { request: PrepareDiscardFilesRequest };
  repo_discard_files: { request: DiscardFilesRequest };
  repo_append_gitignore: { request: AppendGitignoreRequest };
  // M1.2 Wave 3A 冻结命令参数（11 个）
  repo_list_stashes: { request: StashListRequest };
  repo_get_stash_detail: { request: StashDetailRequest };
  repo_stash_save: { request: StashSaveRequest };
  repo_stash_apply: { request: StashApplyRequest };
  repo_stash_pop: { request: StashPopRequest };
  repo_stash_drop: { request: StashDropRequest };
  repo_revert_commit: { request: RevertCommitRequest };
  repo_revert_continue: { request: RevertContinueRequest };
  repo_revert_abort: { request: RevertAbortRequest };
  repo_reset_commit: { request: ResetCommitRequest };
  repo_force_push_with_lease: { request: ForcePushWithLeaseRequest; onEvent: unknown };
  // M1.2 Wave 4A 冻结命令参数（12 个）
  repo_list_remotes: { request: RemoteListRequest };
  repo_remote_add: { request: RemoteAddRequest };
  repo_remote_set_url: { request: RemoteSetUrlRequest };
  repo_remote_rename: { request: RemoteRenameRequest };
  repo_remote_delete: { request: RemoteDeleteRequest };
  repo_remote_prune: { request: RemotePruneRequest; onEvent: unknown };
  repo_list_tags: { request: TagListRequest };
  repo_tag_create: { request: TagCreateRequest };
  repo_tag_delete_local: { request: TagDeleteLocalRequest };
  repo_tag_push: { request: TagPushRequest; onEvent: unknown };
  repo_prepare_tag_delete_remote: { request: PrepareTagDeleteRemoteRequest };
  repo_tag_delete_remote: { request: TagDeleteRemoteRequest; onEvent: unknown };
  // M2 Wave 1A 冻结命令参数（3 个）
  repo_get_undo_state: { request: UndoStateRequest };
  repo_preview_undo: { request: UndoPreviewRequest };
  repo_execute_undo: { request: ExecuteUndoRequest };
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
  repo_open_in_editor: OpenInEditorResult;
  // M1.2 Wave 2A 冻结命令返回值（4 个）
  repo_apply_hunk: RepoSnapshot;
  repo_prepare_discard_files: PrepareDiscardFilesResponse;
  repo_discard_files: DiscardFilesResponse;
  repo_append_gitignore: AppendGitignoreResponse;
  // M1.2 Wave 3A 冻结命令返回值（11 个）
  repo_list_stashes: StashListResponse;
  repo_get_stash_detail: StashDetailResponse;
  repo_stash_save: StashSaveResponse;
  repo_stash_apply: StashMutationResponse;
  repo_stash_pop: StashMutationResponse;
  repo_stash_drop: StashMutationResponse;
  repo_revert_commit: RevertCommitResponse;
  repo_revert_continue: RevertCommitResponse;
  repo_revert_abort: RevertCommitResponse;
  repo_reset_commit: ResetCommitResponse;
  repo_force_push_with_lease: SyncOperationResponse;
  // M1.2 Wave 4A 冻结命令返回值（12 个）
  repo_list_remotes: RemoteListResponse;
  repo_remote_add: RemoteMutationResponse;
  repo_remote_set_url: RemoteMutationResponse;
  repo_remote_rename: RemoteMutationResponse;
  repo_remote_delete: RemoteMutationResponse;
  repo_remote_prune: RemotePruneResponse;
  repo_list_tags: TagListResponse;
  repo_tag_create: TagCreateResponse;
  repo_tag_delete_local: TagDeleteLocalResponse;
  repo_tag_push: TagPushResponse;
  repo_prepare_tag_delete_remote: PrepareTagDeleteRemoteResponse;
  repo_tag_delete_remote: TagDeleteRemoteResponse;
  // M2 Wave 1A 冻结命令返回值（3 个）
  repo_get_undo_state: UndoStateResponse;
  repo_preview_undo: UndoPreviewResponse;
  repo_execute_undo: ExecuteUndoResponse;
}

/** 可替换的 IPC 传输适配器（用于单测或集成桩注入） */
export interface IpcTransportAdapter {
  invoke<T>(command: string, args?: Record<string, unknown>): Promise<T>;
}

export type UnlistenFn = () => void;
export type IpcEventHandler<T = unknown> = (envelope: IpcEventEnvelope<T>) => void;

/** 类型安全的跨环境流式 Channel 封装（支持幂等 dispose/cancel、乱序与重复终态过滤） */
export interface IpcChannelLike<T = IpcStreamFrame> {
  readonly isDisposed: boolean;
  readonly isCancelled: boolean;
  readonly rawChannel: unknown;
  cancel(): void;
  dispose(): void;
  emitLocal?: (message: T) => void;
}

/** Channel 双 ID 强制绑定入参 */
export interface IpcChannelBinding {
  requestId: string;
  operationId: string;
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
