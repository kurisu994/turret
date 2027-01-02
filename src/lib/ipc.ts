// IPC 运行时适配器、事件/Channel 入口与原生窗口桥接（全仓唯一引用 @tauri-apps/api 的单入口）
// 纯类型契约、通道状态机、AI 配置解析与参数校验已分别下沉至 ./ipc/* 子模块。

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
  buildPickDirectoryActionId,
  parsePickDirectoryResponse,
  type DirectoryPickerOptions,
  type DirectoryPickerOutcome,
} from './ipc/dialog';
import {
  buildAiSecretStatusFallbackFromError, parseAiSecretStatusResponse,
} from './ipc/ai-config';
import type { AiSecretStatusProbeResult } from './ipc/ai-config';
import { IPC_COMMANDS } from './ipc/protocol';
import type {
  AiGenerateCommitRequest, AppBootstrapResponse, IpcChannelBinding, IpcChannelLike,
  IpcCommandArgs, IpcCommandName, IpcCommandResult, IpcEventHandler, IpcEventEnvelope,
  IpcStreamFrame, IpcTransportAdapter, OperationIpcChannel, PingRequest, PingResponse,
  UnlistenFn,
} from './ipc/protocol';
import {
  NOOP_CHANNEL_HANDLER, buildIpcChannel, buildOperationIpcChannel,
  unregisterTauriCallback,
} from './ipc/channels';
import type { RawChannelHandle } from './ipc/channels';
import {
  parseAppBootstrapResponse,
} from './ipc/bootstrap';
import {
  parseOpenInEditorResult,
  validateOpenInEditorRequest,
  type OpenInEditorRequest,
  type OpenInEditorResult,
} from './ipc/editor';
import {
  assertM11Validation,
  buildRepoOperationExitDispatchArgs,
} from './ipc/validation';
import type { RepoOperationExitActionKind } from './ipc/validation';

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
  NativeFileDropEvent, NativeMonitorInfo, NativeWindowBridge, NativeWindowCloseEvent,
  NativeWindowGeometry, WindowBoundRepoSnapshot,
} from './ipc/window';
export {
  WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX, buildWindowBoundRepoSnapshotActionId,
  parseWindowBoundRepoSnapshotResponse,
} from './ipc/window';
export type {
  DirectoryPickerOptions,
  DirectoryPickerOutcome,
} from './ipc/dialog';
export {
  PICK_DIRECTORY_ACTION_PREFIX,
  buildPickDirectoryActionId,
  parsePickDirectoryResponse,
} from './ipc/dialog';
export { getActiveIpcChannelCount } from './ipc/channels';
export { parseAppBootstrapResponse } from './ipc/bootstrap';
export type { OpenInEditorRequest, OpenInEditorResult } from './ipc/editor';
export {
  parseOpenInEditorResult,
  validateOpenInEditorRequest,
} from './ipc/editor';
export type { RepoOperationExitActionKind } from './ipc/validation';

let customTransportAdapter: IpcTransportAdapter | null = null;
type TauriCoreInvokeFn = typeof import('@tauri-apps/api/core').invoke;
let cachedTauriInvoke: TauriCoreInvokeFn | null = null;
let tauriInvokeLoadPromise: Promise<TauriCoreInvokeFn> | null = null;

/** 可选 IPC 调用前同步门禁选项：在全部异步准备完成后、紧贴底层 invoke() 的同一同步调用栈内执行最终核验（R5-P1-04） */
export interface InvokeGuardOptions {
  /** 返回 true 表示允许立即在同一同步栈内触发底层 invoke()；返回 false 表示中止发送并抛出预取消错误（0 原生 IPC） */
  readonly beforeInvoke?: () => boolean;
}

function createAbortedBeforeInvokeError(command: IpcCommandName): CommandError {
  return {
    code: 'Cancelled',
    message: `IPC 命令 "${command}" 在发送前未通过最终同步门禁核验，已中止调用。`,
    retryable: false,
    details: {
      command,
      abortedBeforeInvoke: true,
    },
  };
}

/** 同步判断底层 IPC 调用器是否已就绪（自定义适配器、非 Tauri 运行时或已缓存 Tauri invoke 均无需额外 await，R5-P1-04） */
export function isTauriInvokeReady(): boolean {
  return (
    customTransportAdapter !== null ||
    !isTauriRuntime() ||
    cachedTauriInvoke !== null
  );
}

/** 预加载并缓存 Tauri 运行时 `@tauri-apps/api/core` 的 `invoke` 函数，避免最终门禁核验后再次产生 `await import` 异步微窗口（R5-P1-04） */
export async function ensureTauriInvokeReady(): Promise<boolean> {
  if (customTransportAdapter !== null) {
    return true;
  }
  if (!isTauriRuntime()) {
    return false;
  }
  if (cachedTauriInvoke !== null) {
    return true;
  }
  if (tauriInvokeLoadPromise === null) {
    tauriInvokeLoadPromise = import('@tauri-apps/api/core')
      .then((mod) => {
        cachedTauriInvoke = mod.invoke;
        return mod.invoke;
      })
      .catch((err) => {
        tauriInvokeLoadPromise = null;
        throw err;
      });
  }
  await tauriInvokeLoadPromise;
  return cachedTauriInvoke !== null;
}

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

/** 执行带可选同步前置门禁的类型安全 Tauri IPC 命令调用（保证 beforeInvoke 与原生 invoke 处于同一同步调用栈、零 await 间隔，R5-P1-04） */
export async function invokeCommandWithGuard<K extends IpcCommandName>(
  command: K,
  args: IpcCommandArgs[K],
  options?: InvokeGuardOptions,
): Promise<IpcCommandResult[K]> {
  const rawArgs = args as Record<string, unknown> | undefined;
  const adapter = customTransportAdapter;
  if (adapter !== null) {
    if (options?.beforeInvoke && !options.beforeInvoke()) {
      throw createAbortedBeforeInvokeError(command);
    }
    try {
      return await adapter.invoke<IpcCommandResult[K]>(command, rawArgs);
    } catch (err) {
      throw normalizeCommandError(err);
    }
  }

  if (isTauriRuntime()) {
    let invokeFn: TauriCoreInvokeFn;
    try {
      if (cachedTauriInvoke !== null) {
        invokeFn = cachedTauriInvoke;
      } else {
        if (tauriInvokeLoadPromise === null) {
          tauriInvokeLoadPromise = import('@tauri-apps/api/core')
            .then((mod) => {
              cachedTauriInvoke = mod.invoke;
              return mod.invoke;
            })
            .catch((err) => {
              tauriInvokeLoadPromise = null;
              throw err;
            });
        }
        invokeFn = await tauriInvokeLoadPromise;
      }
    } catch (err) {
      throw normalizeCommandError(err);
    }

    // 所有异步模块准备已完成，此处与下方原生 invokeFn() 处于同一同步调用栈（零 await 间隔）
    if (options?.beforeInvoke && !options.beforeInvoke()) {
      throw createAbortedBeforeInvokeError(command);
    }
    try {
      return await invokeFn<IpcCommandResult[K]>(command, rawArgs);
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

/** 执行类型安全的 Tauri IPC 命令调用 */
export function invokeCommand<K extends IpcCommandName>(
  command: K,
  ...rest: IpcCommandArgs[K] extends undefined ? [args?: undefined] : [args: IpcCommandArgs[K]]
): Promise<IpcCommandResult[K]> {
  return invokeCommandWithGuard(
    command,
    rest[0] as IpcCommandArgs[K],
  );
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
    return buildAiSecretStatusFallbackFromError(err);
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

/** 构造真实 Tauri Channel 并绑定回调反注册清理逻辑（唯一 Channel SDK 接入点） */
async function createTauriRawChannel<T>(
  deliver: (message: T) => void,
): Promise<RawChannelHandle> {
  const coreMod = await import('@tauri-apps/api/core');
  cachedTauriInvoke = coreMod.invoke;
  const channel = new coreMod.Channel<T>(deliver);
  return {
    rawChannel: channel,
    detach: () => {
      channel.onmessage = NOOP_CHANNEL_HANDLER;
      if (typeof channel.id === 'number') {
        unregisterTauriCallback(channel.id);
      }
    },
  };
}

/** 创建 Tauri Channel 的安全包装器（构造强制绑定双 ID、解绑清理底层回调注册表、忽略乱序/缺 ID/重复终态帧） */
export async function createIpcChannel<T = IpcStreamFrame>(
  onMessage: ((message: T) => void) | undefined,
  binding: IpcChannelBinding,
): Promise<IpcChannelLike<T>> {
  return await buildIpcChannel(
    onMessage,
    binding,
    isTauriRuntime() ? createTauriRawChannel<T> : undefined,
  );
}

/** 创建仅绑定单个 `operationId` 的 M1.1 流式通道安全包装器（P1-01） */
export async function createOperationIpcChannel<
  TFrame extends { operationId: string; seq: number },
>(
  boundOperationId: string,
  onFrame: (frame: TFrame) => void,
): Promise<OperationIpcChannel<TFrame>> {
  return await buildOperationIpcChannel(
    boundOperationId,
    onFrame,
    isTauriRuntime() ? createTauriRawChannel<TFrame> : undefined,
  );
}

/** 高层封装：调用 ping 探测双向 IPC 连通性 */
export function ping(request: PingRequest): Promise<PingResponse> {
  return invokeCommand(IPC_COMMANDS.PING, { request });
}

/** 高层封装：调用 app_bootstrap 获取平台信息与默认阈值，并经生产契约校验（含 isolatedMode 严格布尔校验） */
export async function appBootstrap(): Promise<AppBootstrapResponse> {
  const raw: unknown = await invokeCommand(IPC_COMMANDS.APP_BOOTSTRAP);
  return parseAppBootstrapResponse(raw);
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

/** 高层封装：调用 repo_open_in_editor 使用系统外部编辑器打开工作区文件（严禁裁剪 path 首尾空白，严格校验输入与响应） */
export async function repoOpenInEditor(
  request: OpenInEditorRequest,
): Promise<OpenInEditorResult> {
  assertM11Validation(
    validateOpenInEditorRequest(request),
    IPC_COMMANDS.REPO_OPEN_IN_EDITOR,
  );
  const raw = await invokeCommand(IPC_COMMANDS.REPO_OPEN_IN_EDITOR, {
    request: {
      repoId: request.repoId,
      path: request.path,
    },
  });
  return parseOpenInEditorResult(raw, request);
}

/** 通过冻结 action_dispatch 命令触发后端 git::cli_writer::execute_operation_exit */
export async function invokeRepoOperationExit(params: {
  repoId: string;
  action: RepoOperationExitActionKind;
  operationId: string;
  expectedStateVersion?: number;
  expectedIndexVersion?: number;
}): Promise<void> {
  const dispatchArgs = buildRepoOperationExitDispatchArgs(params);
  await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, dispatchArgs);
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

    async onDragDrop(handler): Promise<UnlistenFn> {
      const { getCurrentWindow } = await import('@tauri-apps/api/window');
      const win = getCurrentWindow();
      if (typeof win.onDragDropEvent !== 'function') {
        return () => {};
      }
      return await win.onDragDropEvent(({ payload }) => {
        if (payload.type === 'enter') {
          handler({ type: 'enter', paths: payload.paths });
        } else if (payload.type === 'over') {
          handler({ type: 'over' });
        } else if (payload.type === 'drop') {
          handler({ type: 'drop', paths: payload.paths });
        } else if (payload.type === 'leave') {
          handler({ type: 'leave' });
        }
      });
    },
  };
}

/**
 * 唤起系统原生单目录选择对话框（macOS NSOpenPanel / Windows IFileOpenDialog）：
 * - 复用冻结 `action_dispatch` 命令（`dialog.pick_directory`），不新增 IPC 命令；
 * - 在非 Tauri 预览环境或未实现原生弹窗的测试桩中安全返回 `{ status: 'unsupported' }`，供调用方优雅回退路径输入。
 */
export async function pickDirectoryDialog(
  options?: DirectoryPickerOptions,
): Promise<DirectoryPickerOutcome> {
  if (!isTauriRuntime() && customTransportAdapter === null) {
    return { status: 'unsupported' };
  }
  try {
    const raw = await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
      actionId: buildPickDirectoryActionId(options),
      repoId: null,
    });
    return parsePickDirectoryResponse(raw);
  } catch (err) {
    const normalized = normalizeCommandError(err);
    if (normalized.code === 'NotImplemented') {
      return { status: 'unsupported' };
    }
    throw normalized;
  }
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

// 统一重导出 M1.1、M1.2 与 M2 冻结契约、常量、运行时守卫与调用辅助
export * from './ipc_m11';
export * from './ipc_m12';
export * from './ipc_m2';
