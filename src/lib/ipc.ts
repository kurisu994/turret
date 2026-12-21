// 跨边界 IPC 类型契约、命令注册表、安全 Channel 封装与双环境适配器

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
}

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
  action_dispatch: void;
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
