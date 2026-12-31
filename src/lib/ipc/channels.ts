// IPC 流式通道安全包装器、活跃通道计数、帧身份与单调序守卫（纯逻辑层，不直接依赖桌面端 SDK）

import type { CommandError } from './errors';
import type {
  IpcChannelBinding,
  IpcChannelLike,
  IpcStreamFrame,
  OperationIpcChannel,
} from './protocol';
import {
  hasBomChar,
  hasOperationIdControlChar,
  isBlankUnicodeOrBom,
} from './validation';

/** 解绑底层流式通道后用于吞掉晚到回调的空处理器 */
export const NOOP_CHANNEL_HANDLER = (): void => {};

/** 底层原始流式通道句柄（由 src/lib/ipc.ts 注入真实运行时实例） */
export interface RawChannelHandle {
  readonly rawChannel: unknown;
  readonly detach: () => void;
}

/** 构造底层原始流式通道的异步工厂函数签名 */
export type RawChannelFactory<T> = (
  deliver: (message: T) => void,
) => Promise<RawChannelHandle>;

interface TauriInternalsCallbackRegistry {
  unregisterCallback?: (id: number) => void;
}

const activeIpcChannelTokens = new Set<symbol>();

/** 获取当前尚未释放的活跃 IpcChannel 数量 */
export function getActiveIpcChannelCount(): number {
  return activeIpcChannelTokens.size;
}

/** 从运行时全局内部对象读取回调反注册句柄 */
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

/** 注销底层通道在 WebView 运行时注册表中的回调条目，防止重复建通道导致回调泄漏 */
export function unregisterTauriCallback(callbackId: number): void {
  getTauriCallbackRegistry()?.unregisterCallback?.(callbackId);
}

/** 判断未知帧值是否具备基础 `kind` 与有限 `seq` 结构 */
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

/**
 * 构造绑定双 ID（`requestId` + `operationId`）的流式通道安全包装器：
 * - 构造阶段强制校验 `binding.requestId` 与 `binding.operationId` 均为非空字符串；
 * - 忽略异 ID、乱序/重复 `seq` 及终态之后的任何帧；
 * - 支持传入底层原生通道工厂（桌面运行时）或省略工厂（Node/Vitest 本地降级通道）；
 * - 统一登记 `activeIpcChannelTokens`，`dispose()` / `cancel()` 幂等释放计数与回调。
 */
export async function buildIpcChannel<T = IpcStreamFrame>(
  onMessage: ((message: T) => void) | undefined,
  binding: IpcChannelBinding,
  createRawChannel?: RawChannelFactory<T>,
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

  if (createRawChannel !== undefined) {
    const rawHandle = await createRawChannel(deliver);
    activeIpcChannelTokens.add(channelToken);
    detachRawHandler = rawHandle.detach;

    return {
      get isDisposed() {
        return disposed;
      },
      get isCancelled() {
        return cancelled;
      },
      rawChannel: rawHandle.rawChannel,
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
 * 构造仅绑定单个 `operationId` 的 M1.1 流式通道安全包装器（P1-01）：
 * - 构造强制校验 `boundOperationId` 为非空且无控制字符的字符串、`onFrame` 为函数；
 * - 严格按 `frame.operationId === boundOperationId` 过滤，忽略异 ID 帧；
 * - 严格校验 `frame.seq` 为 `>= 1` 的安全整数且严格递增（`frame.seq > lastSeq`），丢弃乱序/重复/非法 `seq`；
 * - 收到终态帧（`completed` / `failed` / `cancelled`）交付一次 `onFrame` 后立即锁定终止态，拒绝后续任何重复终态或迟到进度帧；
 * - 沿用 `activeIpcChannelTokens` 活跃通道计数，支持幂等 `close()`（与 `dispose()` / `cancel()` 等价释放计数并解绑底层回调）。
 */
export async function buildOperationIpcChannel<
  TFrame extends { operationId: string; seq: number },
>(
  boundOperationId: string,
  onFrame: (frame: TFrame) => void,
  createRawChannel?: RawChannelFactory<TFrame>,
): Promise<OperationIpcChannel<TFrame>> {
  if (
    typeof boundOperationId !== 'string' ||
    isBlankUnicodeOrBom(boundOperationId) ||
    hasOperationIdControlChar(boundOperationId) ||
    hasBomChar(boundOperationId)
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

  if (createRawChannel !== undefined) {
    const rawHandle = await createRawChannel(deliver);
    activeIpcChannelTokens.add(channelToken);
    detachRawHandler = rawHandle.detach;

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
      rawChannel: rawHandle.rawChannel,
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
