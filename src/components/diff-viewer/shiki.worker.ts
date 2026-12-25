// Shiki 高亮主线程桥接客户端、Web Worker 实例与自动挂载入口
import {
  PLAIN_TEXT_LANGUAGE,
  createPlainTextTokens,
  type HighlightedToken,
  type HighlightInputLine,
  type HighlightResultPayload,
  type ShikiThemeMode,
  type ShikiWorkerInboundMessage,
  type ShikiWorkerOutboundMessage,
} from './shiki-protocol';
import { createShikiHighlightEngine, type ShikiHighlightEngine } from './shiki-engine';

export {
  DEFAULT_MAX_HIGHLIGHT_LINE_LENGTH,
  DEFAULT_SHIKI_THEMES,
  LANGUAGE_EXTENSION_MAP,
  LANGUAGE_FILENAME_MAP,
  PLAIN_TEXT_LANGUAGE,
  createPlainTextTokens,
  isSupportedBundledLanguage,
  resolveLanguageFromPath,
} from './shiki-protocol';
export type {
  HighlightInputLine,
  HighlightRequestParams,
  HighlightResultPayload,
  HighlightedToken,
  ResolvedHighlightLanguage,
  ShikiHighlighterAdapter,
  ShikiThemeMode,
  ShikiWorkerInboundMessage,
  ShikiWorkerOutboundMessage,
} from './shiki-protocol';
export { createShikiHighlighterAdapter } from './shiki-adapter';
export { createShikiHighlightEngine } from './shiki-engine';
export type {
  ShikiHighlightEngine,
  ShikiHighlightEngineOptions,
} from './shiki-engine';

/** 最小兼容的 Web Worker 接口（同时兼容真实浏览器 Worker 与测试内存桩） */
export interface WorkerLike {
  onmessage: ((event: { data: ShikiWorkerOutboundMessage }) => void) | null;
  onerror: ((event: { message?: string }) => void) | null;
  postMessage(message: ShikiWorkerInboundMessage): void;
  terminate(): void;
}

/** 创建 WorkerLike 的工厂签名 */
export type WorkerFactory = () => WorkerLike;

/** 客户端单次高亮调用的结构化结果 */
export type HighlightClientOutcome =
  | { status: 'ok'; result: HighlightResultPayload }
  | { status: 'cancelled'; requestId: string; epoch: number }
  | { status: 'stale'; requestId: string; epoch: number }
  | { status: 'error'; requestId: string; epoch: number; message: string };

/** 主线程客户端发起高亮的简化参数（requestId 与 epoch 由客户端自动签发管理） */
export interface HighlightClientRequest {
  contextKey: string;
  filePath: string;
  lang?: string;
  theme?: ShikiThemeMode;
  lines: readonly HighlightInputLine[];
  resumeFromCheckpoint?: string | null;
  saveCheckpoint?: string | null;
  resetGrammarState?: boolean;
  maxLineLength?: number;
}

/** 主线程高亮桥接客户端配置项 */
export interface ShikiHighlightClientOptions {
  /** 注入自定义 Worker 工厂（用于测试真实消息协议与异步竞态） */
  workerFactory?: WorkerFactory;
  /** 注入内存高亮引擎（Vitest 无 Worker 环境直接运行） */
  inlineEngine?: ShikiHighlightEngine;
  /** 是否在检测到浏览器 Worker 时自动启用真实 Web Worker（默认 true） */
  preferWorker?: boolean;
  /**
   * 是否允许在 Worker 不可用、创建失败或运行时报错时回退到主线程内联 Shiki 引擎。
   * 默认 false：生产环境优先安全降级为纯文本高亮，不阻塞主线程。
   */
  allowInlineFallback?: boolean;
}

/** 主线程高亮桥接客户端接口 */
export interface ShikiHighlightClient {
  /** 切换文件/基准上下文：递增 epoch、取消所有旧在途高亮并清空过期会话 */
  beginFileSession(contextKey: string | null): number;
  /** 请求高亮指定行批，自动附加当前 epoch 与唯一 requestId 并拦截过期串色结果 */
  highlightLines(request: HighlightClientRequest): Promise<HighlightClientOutcome>;
  /** 主动取消指定请求或当前全部在途请求 */
  cancelActive(requestId?: string): void;
  /** 获取当前活跃代际号 */
  getCurrentEpoch(): number;
  /** 获取当前绑定的文件上下文键 */
  getCurrentContextKey(): string | null;
  /** 销毁客户端与底层 Worker/引擎资源 */
  dispose(): void;
}

interface PendingClientEntry {
  requestId: string;
  epoch: number;
  contextKey: string;
  theme: ShikiThemeMode;
  lines: readonly HighlightInputLine[];
  resolve: (outcome: HighlightClientOutcome) => void;
}

type ClientTransport =
  | { kind: 'worker'; worker: WorkerLike }
  | { kind: 'inline'; engine: ShikiHighlightEngine }
  | { kind: 'plaintext' };

function buildPlainTextClientPayload(params: {
  requestId: string;
  epoch: number;
  contextKey: string;
  theme: ShikiThemeMode;
  lines: readonly HighlightInputLine[];
}): HighlightResultPayload {
  const output: Record<string, HighlightedToken[]> = {};
  for (const line of params.lines) {
    output[line.lineKey] = createPlainTextTokens(line.content);
  }
  return {
    requestId: params.requestId,
    epoch: params.epoch,
    contextKey: params.contextKey,
    language: PLAIN_TEXT_LANGUAGE,
    theme: params.theme,
    fallbackPlainText: true,
    lines: output,
    finalScopes: [],
  };
}

/** 创建默认浏览器 Module Worker 实例 */
function createDefaultBrowserWorker(): WorkerLike | null {
  if (typeof Worker === 'undefined') {
    return null;
  }
  try {
    const worker = new Worker(new URL('./shiki.worker.ts', import.meta.url), {
      type: 'module',
    });
    let currentOnMessage: ((event: { data: ShikiWorkerOutboundMessage }) => void) | null = null;
    let currentOnError: ((event: { message?: string }) => void) | null = null;

    return {
      get onmessage() {
        return currentOnMessage;
      },
      set onmessage(handler) {
        currentOnMessage = handler;
        worker.onmessage = handler
          ? (event: MessageEvent<ShikiWorkerOutboundMessage>) => {
              handler({ data: event.data });
            }
          : null;
      },
      get onerror() {
        return currentOnError;
      },
      set onerror(handler) {
        currentOnError = handler;
        worker.onerror = handler
          ? (event: ErrorEvent) => {
              handler({ message: event.message });
            }
          : null;
      },
      postMessage(message: ShikiWorkerInboundMessage) {
        worker.postMessage(message);
      },
      terminate() {
        currentOnMessage = null;
        currentOnError = null;
        worker.terminate();
      },
    };
  } catch {
    return null;
  }
}

/** 创建主线程 Shiki 高亮桥接客户端（支持真实 Worker、自定义 Worker 桩及 Worker 失败时安全纯文本降级） */
export function createShikiHighlightClient(
  options: ShikiHighlightClientOptions = {},
): ShikiHighlightClient {
  let currentEpoch = 1;
  let currentContextKey: string | null = null;
  let requestSeq = 0;
  let disposed = false;

  const pending = new Map<string, PendingClientEntry>();
  const allowInlineFallback =
    options.allowInlineFallback === true ||
    (options.preferWorker === false && options.allowInlineFallback !== false);

  let worker: WorkerLike | null = null;
  let workerDegraded = false;
  let ownedInlineEngine: ShikiHighlightEngine | null = null;
  let inlineEngine: ShikiHighlightEngine | null = options.inlineEngine ?? null;

  function teardownWorkerInstance(target: WorkerLike | null): void {
    if (target === null) {
      return;
    }
    if (worker === target) {
      worker = null;
    }
    try {
      target.onmessage = null;
    } catch {
      // 忽略损坏 Worker 的事件解绑异常
    }
    try {
      target.onerror = null;
    } catch {
      // 忽略损坏 Worker 的事件解绑异常
    }
    try {
      target.terminate();
    } catch {
      // 忽略损坏 Worker 的终止异常
    }
  }

  function settlePendingOnWorkerFailure(): void {
    const entries = [...pending.values()];
    pending.clear();
    for (const entry of entries) {
      if (disposed) {
        entry.resolve({
          status: 'cancelled',
          requestId: entry.requestId,
          epoch: entry.epoch,
        });
        continue;
      }
      if (
        entry.epoch !== currentEpoch ||
        (currentContextKey !== null && entry.contextKey !== currentContextKey)
      ) {
        entry.resolve({
          status: 'stale',
          requestId: entry.requestId,
          epoch: entry.epoch,
        });
        continue;
      }
      // Worker 报错或不可用时立即安全降级为纯文本结果，绝不遗留悬空 Promise
      entry.resolve({
        status: 'ok',
        result: buildPlainTextClientPayload({
          requestId: entry.requestId,
          epoch: entry.epoch,
          contextKey: entry.contextKey,
          theme: entry.theme,
          lines: entry.lines,
        }),
      });
    }
  }

  function handleWorkerFailure(failedWorker: WorkerLike | null): void {
    if (failedWorker !== null && worker !== null && worker !== failedWorker) {
      return;
    }
    teardownWorkerInstance(failedWorker ?? worker);
    workerDegraded = true;
    settlePendingOnWorkerFailure();
  }

  function safePostToWorker(target: WorkerLike, message: ShikiWorkerInboundMessage): boolean {
    try {
      target.postMessage(message);
      return true;
    } catch {
      handleWorkerFailure(target);
      return false;
    }
  }

  function ensureTransport(): ClientTransport {
    if (worker !== null) {
      return { kind: 'worker', worker };
    }
    if (inlineEngine !== null) {
      return { kind: 'inline', engine: inlineEngine };
    }

    if (!workerDegraded) {
      if (options.workerFactory) {
        try {
          const created = options.workerFactory();
          worker = created;
          attachWorkerListeners(created);
          return { kind: 'worker', worker: created };
        } catch {
          worker = null;
          workerDegraded = true;
        }
      } else if (options.preferWorker !== false) {
        const browserWorker = createDefaultBrowserWorker();
        if (browserWorker !== null) {
          worker = browserWorker;
          attachWorkerListeners(browserWorker);
          return { kind: 'worker', worker: browserWorker };
        }
        workerDegraded = true;
      }
    }

    // 仅在显式允许主线程内联回退（如测试或显式关闭 Worker）时才实例化主线程 Shiki；
    // 生产默认安全降级为纯文本，绝不在主线程跑重型高亮阻塞交互。
    if (allowInlineFallback) {
      ownedInlineEngine = createShikiHighlightEngine();
      inlineEngine = ownedInlineEngine;
      return { kind: 'inline', engine: inlineEngine };
    }

    return { kind: 'plaintext' };
  }

  function settleWorkerMessage(message: ShikiWorkerOutboundMessage): void {
    const entry = pending.get(message.requestId);
    if (entry === undefined) {
      return;
    }
    pending.delete(message.requestId);

    // 严格防串色三重校验：代际、上下文键与销毁态任一失配一律判为 stale 丢弃
    if (
      disposed ||
      entry.epoch !== currentEpoch ||
      message.epoch !== currentEpoch ||
      (currentContextKey !== null && message.contextKey !== currentContextKey) ||
      message.contextKey !== entry.contextKey
    ) {
      entry.resolve({
        status: 'stale',
        requestId: entry.requestId,
        epoch: entry.epoch,
      });
      return;
    }

    if (message.type === 'cancelled') {
      entry.resolve({
        status: 'cancelled',
        requestId: entry.requestId,
        epoch: entry.epoch,
      });
      return;
    }

    if (message.type === 'error') {
      entry.resolve({
        status: 'error',
        requestId: entry.requestId,
        epoch: entry.epoch,
        message: message.message,
      });
      return;
    }

    entry.resolve({
      status: 'ok',
      result: message,
    });
  }

  function attachWorkerListeners(target: WorkerLike): void {
    target.onmessage = (event) => {
      if (worker !== target) {
        return;
      }
      if (event && event.data) {
        settleWorkerMessage(event.data);
      }
    };
    target.onerror = () => {
      if (worker !== target) {
        return;
      }
      // 运行时 Worker 报错：立即释放并清空失败实例、结算所有在途请求并降级，避免保留坏实例导致后续悬空
      handleWorkerFailure(target);
    };
  }

  function cancelPendingEntries(targetRequestId?: string): void {
    if (targetRequestId !== undefined) {
      const entry = pending.get(targetRequestId);
      if (entry !== undefined) {
        pending.delete(targetRequestId);
        entry.resolve({
          status: 'cancelled',
          requestId: entry.requestId,
          epoch: entry.epoch,
        });
      }
      return;
    }

    const entries = [...pending.values()];
    pending.clear();
    for (const entry of entries) {
      entry.resolve({
        status: 'cancelled',
        requestId: entry.requestId,
        epoch: entry.epoch,
      });
    }
  }

  function beginFileSession(contextKey: string | null): number {
    if (disposed) {
      return currentEpoch;
    }
    const previousContext = currentContextKey;
    currentEpoch += 1;
    currentContextKey = contextKey;

    cancelPendingEntries();

    if (worker !== null) {
      const currentWorker = worker;
      if (safePostToWorker(currentWorker, { type: 'cancel', minEpoch: currentEpoch })) {
        if (previousContext !== null && previousContext !== contextKey && worker === currentWorker) {
          safePostToWorker(currentWorker, { type: 'clear_context', contextKey: previousContext });
        }
      }
    } else if (inlineEngine !== null) {
      inlineEngine.cancel({ minEpoch: currentEpoch });
      if (previousContext !== null && previousContext !== contextKey) {
        inlineEngine.clearContext(previousContext);
      }
    }

    return currentEpoch;
  }

  function cancelActive(requestId?: string): void {
    if (disposed) {
      return;
    }
    if (requestId !== undefined) {
      cancelPendingEntries(requestId);
      if (worker !== null) {
        safePostToWorker(worker, { type: 'cancel', requestId });
      } else if (inlineEngine !== null) {
        inlineEngine.cancel({ requestId });
      }
      return;
    }

    currentEpoch += 1;
    cancelPendingEntries();
    if (worker !== null) {
      safePostToWorker(worker, { type: 'cancel', minEpoch: currentEpoch });
    } else if (inlineEngine !== null) {
      inlineEngine.cancel({ minEpoch: currentEpoch });
    }
  }

  async function highlightLines(
    request: HighlightClientRequest,
  ): Promise<HighlightClientOutcome> {
    if (disposed) {
      return {
        status: 'cancelled',
        requestId: 'disposed',
        epoch: currentEpoch,
      };
    }

    if (currentContextKey === null) {
      currentContextKey = request.contextKey;
    } else if (currentContextKey !== request.contextKey) {
      beginFileSession(request.contextKey);
    }

    requestSeq += 1;
    const requestId = `shiki-${currentEpoch}-${requestSeq}`;
    const capturedEpoch = currentEpoch;
    const themeMode: ShikiThemeMode = request.theme ?? 'light';
    const copiedLines = [...request.lines];
    const inbound: ShikiWorkerInboundMessage = {
      type: 'highlight',
      requestId,
      epoch: capturedEpoch,
      contextKey: request.contextKey,
      filePath: request.filePath,
      lang: request.lang,
      theme: themeMode,
      lines: copiedLines,
      resumeFromCheckpoint: request.resumeFromCheckpoint,
      saveCheckpoint: request.saveCheckpoint,
      resetGrammarState: request.resetGrammarState,
      maxLineLength: request.maxLineLength,
    };

    const transport = ensureTransport();
    if (transport.kind === 'plaintext') {
      return {
        status: 'ok',
        result: buildPlainTextClientPayload({
          requestId,
          epoch: capturedEpoch,
          contextKey: request.contextKey,
          theme: themeMode,
          lines: copiedLines,
        }),
      };
    }

    if (transport.kind === 'worker') {
      return await new Promise<HighlightClientOutcome>((resolve) => {
        pending.set(requestId, {
          requestId,
          epoch: capturedEpoch,
          contextKey: request.contextKey,
          theme: themeMode,
          lines: copiedLines,
          resolve,
        });
        safePostToWorker(transport.worker, inbound);
      });
    }

    return await new Promise<HighlightClientOutcome>((resolve) => {
      pending.set(requestId, {
        requestId,
        epoch: capturedEpoch,
        contextKey: request.contextKey,
        theme: themeMode,
        lines: copiedLines,
        resolve,
      });

      void transport.engine
        .handleMessage(inbound)
        .then((response) => {
          if (response !== null) {
            settleWorkerMessage(response);
          } else {
            cancelPendingEntries(requestId);
          }
        })
        .catch((err: unknown) => {
          const message = err instanceof Error ? err.message : String(err);
          settleWorkerMessage({
            type: 'error',
            requestId,
            epoch: capturedEpoch,
            contextKey: request.contextKey,
            message,
          });
        });
    });
  }

  function dispose(): void {
    if (disposed) {
      return;
    }
    disposed = true;
    currentEpoch += 1;
    cancelPendingEntries();

    if (worker !== null) {
      const currentWorker = worker;
      try {
        currentWorker.postMessage({ type: 'dispose' });
      } catch {
        // 忽略销毁阶段向失效 Worker 发送消息的异常
      }
      teardownWorkerInstance(currentWorker);
    }
    if (ownedInlineEngine !== null) {
      ownedInlineEngine.dispose();
      ownedInlineEngine = null;
    }
    inlineEngine = null;
  }

  return {
    beginFileSession,
    highlightLines,
    cancelActive,
    getCurrentEpoch: () => currentEpoch,
    getCurrentContextKey: () => currentContextKey,
    dispose,
  };
}

/** 仅在真实 Web Worker 全局作用域中自动挂载消息监听（Vitest / SSR / 主线程导入时绝对不执行） */
function isDedicatedWorkerGlobalScope(): boolean {
  if (typeof globalThis === 'undefined' || typeof window !== 'undefined') {
    return false;
  }
  const workerScopeCtor: unknown = Reflect.get(globalThis, 'WorkerGlobalScope');
  if (typeof workerScopeCtor !== 'function') {
    return false;
  }
  return globalThis instanceof workerScopeCtor;
}

if (isDedicatedWorkerGlobalScope()) {
  const workerEngine = createShikiHighlightEngine();
  const postMessageFn: unknown = Reflect.get(globalThis, 'postMessage');
  const sendOutbound = (payload: ShikiWorkerOutboundMessage): void => {
    if (typeof postMessageFn === 'function') {
      Reflect.apply(postMessageFn, globalThis, [payload]);
    }
  };

  Reflect.set(globalThis, 'onmessage', (event: { data?: ShikiWorkerInboundMessage }) => {
    const message = event?.data;
    if (!message || typeof message !== 'object') {
      return;
    }
    void workerEngine
      .handleMessage(message)
      .then((response) => {
        if (response !== null) {
          sendOutbound(response);
        }
      })
      .catch((err: unknown) => {
        if (message.type === 'highlight') {
          sendOutbound({
            type: 'error',
            requestId: message.requestId,
            epoch: message.epoch,
            contextKey: message.contextKey,
            message: err instanceof Error ? err.message : String(err),
          });
        }
      });
  });
}
