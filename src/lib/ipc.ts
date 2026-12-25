// IPC 运行时适配器、事件/Channel 封装与原生窗口桥接（唯一引用 Tauri SDK 的入口）
// 类型契约按领域拆分至 ./ipc 子模块；因单入口 SDK 边界与运行时状态必须留在本文件，
// 且需显式保留全部公开具名导出，本入口行数略超常规子模块上限。

import { normalizeCommandError } from './ipc/errors';
import type { CommandError } from './ipc/errors';
import {
  buildWindowBoundRepoSnapshotActionId, deriveMonitorDisplayId,
  parseWindowBoundRepoSnapshotResponse, safeScaleFactor, toLogicalPoint,
  toLogicalSize, toNativeMonitorInfo,
} from './ipc/window';
import type {
  NativeMonitorInfo, NativeWindowBridge, NativeWindowGeometry,
  WindowBoundRepoSnapshot,
} from './ipc/window';
import {
  extractActiveAiConfigVersion, extractBoundEndpointFingerprint,
  extractConfirmedAiConfigVersion, extractHasBoundEndpoint,
  parseAiSecretStatusResponse,
} from './ipc/ai-config';
import type { AiSecretStatusProbeResult } from './ipc/ai-config';
import { IPC_COMMANDS } from './ipc/protocol';
import type {
  AiGenerateCommitRequest, AppBootstrapResponse, IpcChannelBinding, IpcChannelLike,
  IpcCommandArgs, IpcCommandName, IpcCommandResult, IpcEventHandler, IpcEventEnvelope,
  IpcStreamFrame, IpcTransportAdapter, OperationIpcChannel, PingRequest, PingResponse,
  UnlistenFn,
} from './ipc/protocol';
import { hasOperationIdControlChar } from './ipc/validation';

export type { CommandError, CommandErrorCode } from './ipc/errors';
export { isCommandError, normalizeCommandError } from './ipc/errors';
export type {
  AllowedActions, FileChangeStatus, FileStatusEntry, HeadKind, LayoutColumnWidths,
  LayoutSnapshot, PlatformTarget, RepoOperationKind, RepoSnapshot, WindowKind,
} from './ipc/models';
export {
  DEFAULT_MAIN_LAYOUT, MIN_MIDDLE_WIDTH, MIN_RIGHT_PANEL_WIDTH, MIN_SIDEBAR_WIDTH,
  MIN_WINDOW_WIDTH, SPLITTER_TOTAL_WIDTH, resolveLayoutColumnWidths,
} from './ipc/models';
export type {
  DiffBasis, DiffChunkSlice, DiffKind, DiffLine, DiffLineKind, DiffRequest,
  DiffResponse, DiffThresholds, DiffTruncatedReason, ImageDiffMetadata,
  ImageSideMetadata,
} from './ipc/diff';
export { DEFAULT_DIFF_THRESHOLDS } from './ipc/diff';
export type {
  ActionDispatchReturnValue, AiCommitMode, AiGenerateCommitRequest,
  AppBootstrapResponse, CommitRequest, IpcChannelBinding, IpcChannelLike,
  IpcCommandArgs, IpcCommandName, IpcCommandResult, IpcEventEnvelope, IpcEventHandler,
  IpcJsonValue, IpcStreamFrame, IpcTransportAdapter, OperationIpcChannel,
  OperationIpcFrameLike, PingRequest, PingResponse, StagePathsRequest, UnlistenFn,
  UnstagePathsRequest,
} from './ipc/protocol';
export { IPC_COMMANDS } from './ipc/protocol';
export type {
  AiConfigAuthorityState, AiConfigConflictKind, AiEndpointBindingErrorKind,
  AiSecretStatusProbeResult,
} from './ipc/ai-config';
export {
  buildAiConfigClearActionId, classifyAiEndpointBindingError,
  extractActiveAiConfigVersion, extractActiveAiConfigVersionInfo,
  extractAiConfigConflictKind, extractConfirmedAiConfigVersion,
  parseAiConfigMutationResponse, parseAiSecretStatusResponse,
} from './ipc/ai-config';
export type {
  TurretPreviewFetchParams, TurretPreviewFetchResult,
} from './ipc/preview';
export {
  buildTurretPreviewUrl, fetchTurretPreviewBytes,
} from './ipc/preview';
export type {
  NativeMonitorInfo, NativeWindowBridge, NativeWindowCloseEvent, NativeWindowGeometry,
  WindowBoundRepoSnapshot,
} from './ipc/window';
export {
  WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX, buildWindowBoundRepoSnapshotActionId,
  parseWindowBoundRepoSnapshotResponse,
} from './ipc/window';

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

const NOOP_CHANNEL_HANDLER = (): void => {};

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
