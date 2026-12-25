// Shiki 高亮核心状态机与跨行 GrammarState 缓存
import type { GrammarState } from 'shiki';
import {
  DEFAULT_MAX_HIGHLIGHT_LINE_LENGTH,
  DEFAULT_SHIKI_THEMES,
  PLAIN_TEXT_LANGUAGE,
  createPlainTextTokens,
  resolveLanguageFromPath,
  type HighlightRequestParams,
  type HighlightedToken,
  type ResolvedHighlightLanguage,
  type ShikiHighlighterAdapter,
  type ShikiThemeMode,
  type ShikiWorkerInboundMessage,
  type ShikiWorkerOutboundMessage,
} from './shiki-protocol';
import { createShikiHighlighterAdapter } from './shiki-adapter';

/** Worker 内存缓存的最大文件上下文数量上限 */
const MAX_CONTEXT_CACHE_SIZE = 32;

/** 单文件上下文内保留的最大语法状态检查点数量 */
const MAX_CHECKPOINTS_PER_CONTEXT = 256;

/** 双轨跨行语法状态检查点（分别维护旧侧 Context+Deletion 与新侧 Context+Addition） */
interface DualTrackGrammarCheckpoint {
  oldState?: GrammarState;
  newState?: GrammarState;
  lastScopes: string[];
}

interface ContextGrammarStore {
  language: ResolvedHighlightLanguage;
  theme: ShikiThemeMode;
  latest: DualTrackGrammarCheckpoint;
  latestHunkId: string | null;
  checkpoints: Map<string, DualTrackGrammarCheckpoint>;
}

/** 高亮引擎创建参数 */
export interface ShikiHighlightEngineOptions {
  adapter?: ShikiHighlighterAdapter;
  maxLineLength?: number;
}

/** 具备跨行语法状态与取消/代际保护的高亮引擎接口 */
export interface ShikiHighlightEngine {
  highlight(params: HighlightRequestParams): Promise<ShikiWorkerOutboundMessage>;
  handleMessage(message: ShikiWorkerInboundMessage): Promise<ShikiWorkerOutboundMessage | null>;
  cancel(options: { requestId?: string; minEpoch?: number }): void;
  clearContext(contextKey?: string): void;
  hasCheckpoint(contextKey: string, checkpointKey: string): boolean;
  getLoadedLanguages(): readonly string[];
  getMinValidEpoch(): number;
  dispose(): void;
}

/** 创建 Shiki 高亮核心状态机（支持按需语言加载、上下文隔离跨行 GrammarState 检查点与取消/代际防串色） */
export function createShikiHighlightEngine(
  options: ShikiHighlightEngineOptions = {},
): ShikiHighlightEngine {
  const adapter = options.adapter ?? createShikiHighlighterAdapter();
  const defaultMaxLineLength = options.maxLineLength ?? DEFAULT_MAX_HIGHLIGHT_LINE_LENGTH;

  let minValidEpoch = 0;
  let disposed = false;
  const cancelledRequestIds = new Set<string>();
  const contextCache = new Map<string, ContextGrammarStore>();

  function isStaleOrCancelled(requestId: string, epoch: number): boolean {
    return disposed || epoch < minValidEpoch || cancelledRequestIds.has(requestId);
  }

  function trimCancelledIds(): void {
    if (cancelledRequestIds.size <= 512) {
      return;
    }
    const items = [...cancelledRequestIds];
    cancelledRequestIds.clear();
    for (const id of items.slice(-256)) {
      cancelledRequestIds.add(id);
    }
  }

  function getOrCreateContextStore(
    contextKey: string,
    language: ResolvedHighlightLanguage,
    theme: ShikiThemeMode,
    resetGrammarState: boolean,
  ): ContextGrammarStore {
    const existing = contextCache.get(contextKey);
    if (
      existing !== undefined &&
      !resetGrammarState &&
      existing.language === language &&
      existing.theme === theme
    ) {
      // 刷新 LRU 顺序
      contextCache.delete(contextKey);
      contextCache.set(contextKey, existing);
      return existing;
    }

    const fresh: ContextGrammarStore = {
      language,
      theme,
      latest: { oldState: undefined, newState: undefined, lastScopes: [] },
      latestHunkId: null,
      checkpoints: new Map(),
    };

    if (contextCache.has(contextKey)) {
      contextCache.delete(contextKey);
    } else if (contextCache.size >= MAX_CONTEXT_CACHE_SIZE) {
      const oldestKey = contextCache.keys().next().value;
      if (oldestKey !== undefined) {
        contextCache.delete(oldestKey);
      }
    }
    contextCache.set(contextKey, fresh);
    return fresh;
  }

  function saveContextCheckpoint(
    store: ContextGrammarStore,
    checkpointKey: string,
    checkpoint: DualTrackGrammarCheckpoint,
  ): void {
    if (store.checkpoints.has(checkpointKey)) {
      store.checkpoints.delete(checkpointKey);
    } else if (store.checkpoints.size >= MAX_CHECKPOINTS_PER_CONTEXT) {
      const oldest = store.checkpoints.keys().next().value;
      if (oldest !== undefined) {
        store.checkpoints.delete(oldest);
      }
    }
    store.checkpoints.set(checkpointKey, checkpoint);
  }

  function cancel(cancelOptions: { requestId?: string; minEpoch?: number }): void {
    if (typeof cancelOptions.requestId === 'string' && cancelOptions.requestId.length > 0) {
      cancelledRequestIds.add(cancelOptions.requestId);
      trimCancelledIds();
    }
    if (
      typeof cancelOptions.minEpoch === 'number' &&
      Number.isFinite(cancelOptions.minEpoch) &&
      cancelOptions.minEpoch > minValidEpoch
    ) {
      minValidEpoch = cancelOptions.minEpoch;
    }
  }

  function clearContext(contextKey?: string): void {
    if (contextKey === undefined) {
      contextCache.clear();
      return;
    }
    contextCache.delete(contextKey);
  }

  function buildPlainTextResponse(
    params: HighlightRequestParams,
    themeMode: ShikiThemeMode,
  ): ShikiWorkerOutboundMessage {
    const output: Record<string, HighlightedToken[]> = {};
    for (const line of params.lines) {
      output[line.lineKey] = createPlainTextTokens(line.content);
    }
    return {
      type: 'result',
      requestId: params.requestId,
      epoch: params.epoch,
      contextKey: params.contextKey,
      language: PLAIN_TEXT_LANGUAGE,
      theme: themeMode,
      fallbackPlainText: true,
      lines: output,
      finalScopes: [],
    };
  }

  async function highlight(params: HighlightRequestParams): Promise<ShikiWorkerOutboundMessage> {
    const themeMode: ShikiThemeMode = params.theme ?? 'light';
    const maxLineLength = params.maxLineLength ?? defaultMaxLineLength;

    if (isStaleOrCancelled(params.requestId, params.epoch)) {
      return {
        type: 'cancelled',
        requestId: params.requestId,
        epoch: params.epoch,
        contextKey: params.contextKey,
      };
    }

    const resolvedLang = resolveLanguageFromPath(params.filePath, params.lang);
    if (resolvedLang === PLAIN_TEXT_LANGUAGE) {
      return buildPlainTextResponse(params, themeMode);
    }

    const bundledTheme = DEFAULT_SHIKI_THEMES[themeMode];

    // 并发按需加载目标主题与目标语言；任意一步完成后均复核取消/代际状态，避免旧文件回写新上下文
    const [themeLoaded, langLoaded] = await Promise.all([
      adapter.ensureTheme(bundledTheme),
      adapter.ensureLanguage(resolvedLang),
    ]);

    if (isStaleOrCancelled(params.requestId, params.epoch)) {
      return {
        type: 'cancelled',
        requestId: params.requestId,
        epoch: params.epoch,
        contextKey: params.contextKey,
      };
    }

    if (!themeLoaded || !langLoaded) {
      return buildPlainTextResponse(params, themeMode);
    }

    const store = getOrCreateContextStore(
      params.contextKey,
      resolvedLang,
      themeMode,
      params.resetGrammarState === true,
    );

    const firstLineHunkId = params.lines[0]?.hunkId ?? null;

    let initialTrack: DualTrackGrammarCheckpoint;
    if (params.resetGrammarState === true) {
      initialTrack = { oldState: undefined, newState: undefined, lastScopes: [] };
    } else if (
      typeof params.resumeFromCheckpoint === 'string' &&
      params.resumeFromCheckpoint.length > 0
    ) {
      const saved = store.checkpoints.get(params.resumeFromCheckpoint);
      // 显式指定 resumeFromCheckpoint 但未命中时回退至干净初始态，严禁误用其他 Hunk 的 store.latest 导致跨 Hunk 串态
      initialTrack = saved
        ? {
            oldState: saved.oldState,
            newState: saved.newState,
            lastScopes: [...saved.lastScopes],
          }
        : { oldState: undefined, newState: undefined, lastScopes: [] };
    } else if (params.resumeFromCheckpoint === null) {
      initialTrack = { oldState: undefined, newState: undefined, lastScopes: [] };
    } else if (firstLineHunkId !== null && store.latestHunkId !== firstLineHunkId) {
      // 未指定检查点但进入不同 Hunk 时强制隔离，禁止跨 Hunk 延续未闭合注释/字符串
      initialTrack = { oldState: undefined, newState: undefined, lastScopes: [] };
    } else {
      initialTrack = {
        oldState: store.latest.oldState,
        newState: store.latest.newState,
        lastScopes: [...store.latest.lastScopes],
      };
    }

    let oldState = initialTrack.oldState;
    let newState = initialTrack.newState;
    let lastScopes = initialTrack.lastScopes;
    let activeHunkId: string | null = firstLineHunkId;
    const tokenizedLines: Record<string, HighlightedToken[]> = {};

    try {
      for (let i = 0; i < params.lines.length; i += 1) {
        // 每 256 行检查一次取消/代际，兼顾大块响应速度与零微任务开销
        if ((i & 255) === 0 && isStaleOrCancelled(params.requestId, params.epoch)) {
          return {
            type: 'cancelled',
            requestId: params.requestId,
            epoch: params.epoch,
            contextKey: params.contextKey,
          };
        }

        const line = params.lines[i];
        const lineHunkId = line.hunkId ?? null;
        if (lineHunkId !== null && activeHunkId !== null && lineHunkId !== activeHunkId) {
          // 跨 Hunk 边界时清空新旧双轨语法状态，确保前一个 Hunk 的未闭合注释或字符串不串色
          oldState = undefined;
          newState = undefined;
          lastScopes = [];
        }
        if (lineHunkId !== null) {
          activeHunkId = lineHunkId;
        }

        if (line.kind === 'NoNewline' || line.content.length > maxLineLength) {
          tokenizedLines[line.lineKey] = createPlainTextTokens(line.content);
          continue;
        }

        if (line.kind === 'Deletion') {
          // 删除行只沿旧侧语法轨推进，不污染新侧语法状态
          const res = adapter.tokenizeLine({
            code: line.content,
            lang: resolvedLang,
            theme: bundledTheme,
            grammarState: oldState,
          });
          tokenizedLines[line.lineKey] = res.tokens;
          oldState = res.grammarState;
          if (newState === undefined && lastScopes.length === 0) {
            lastScopes = res.scopes;
          }
          continue;
        }

        if (line.kind === 'Addition') {
          // 新增行只沿新侧语法轨推进，不污染旧侧语法状态
          const res = adapter.tokenizeLine({
            code: line.content,
            lang: resolvedLang,
            theme: bundledTheme,
            grammarState: newState,
          });
          tokenizedLines[line.lineKey] = res.tokens;
          newState = res.grammarState;
          lastScopes = res.scopes;
          continue;
        }

        // Context 行（或未标注 kind 的连续行）：以新侧为准输出；双轨同态时共享结果零重复分词，分叉时独立推进旧侧防跨轨泄漏
        const prevNewState = newState;
        const res = adapter.tokenizeLine({
          code: line.content,
          lang: resolvedLang,
          theme: bundledTheme,
          grammarState: newState,
        });
        tokenizedLines[line.lineKey] = res.tokens;
        newState = res.grammarState;
        lastScopes = res.scopes;

        if (oldState === prevNewState) {
          oldState = newState;
        } else {
          const oldRes = adapter.tokenizeLine({
            code: line.content,
            lang: resolvedLang,
            theme: bundledTheme,
            grammarState: oldState,
          });
          oldState = oldRes.grammarState;
        }
      }
    } catch {
      // 任何未知语法边界异常均安全降级为纯文本，绝不导致 Diff 视图崩溃
      return buildPlainTextResponse(params, themeMode);
    }

    if (isStaleOrCancelled(params.requestId, params.epoch)) {
      return {
        type: 'cancelled',
        requestId: params.requestId,
        epoch: params.epoch,
        contextKey: params.contextKey,
      };
    }

    const nextCheckpoint: DualTrackGrammarCheckpoint = {
      oldState,
      newState,
      lastScopes: [...lastScopes],
    };
    store.latest = nextCheckpoint;
    store.latestHunkId = activeHunkId;
    if (typeof params.saveCheckpoint === 'string' && params.saveCheckpoint.length > 0) {
      saveContextCheckpoint(store, params.saveCheckpoint, nextCheckpoint);
    }

    return {
      type: 'result',
      requestId: params.requestId,
      epoch: params.epoch,
      contextKey: params.contextKey,
      language: resolvedLang,
      theme: themeMode,
      fallbackPlainText: false,
      lines: tokenizedLines,
      finalScopes: [...lastScopes],
    };
  }

  async function handleMessage(
    message: ShikiWorkerInboundMessage,
  ): Promise<ShikiWorkerOutboundMessage | null> {
    switch (message.type) {
      case 'highlight':
        return await highlight(message);
      case 'cancel':
        cancel({ requestId: message.requestId, minEpoch: message.minEpoch });
        return null;
      case 'clear_context':
        clearContext(message.contextKey);
        return null;
      case 'dispose':
        dispose();
        return null;
    }
  }

  function hasCheckpoint(contextKey: string, checkpointKey: string): boolean {
    const store = contextCache.get(contextKey);
    return store !== undefined && store.checkpoints.has(checkpointKey);
  }

  function dispose(): void {
    if (disposed) {
      return;
    }
    disposed = true;
    contextCache.clear();
    cancelledRequestIds.clear();
    adapter.dispose();
  }

  return {
    highlight,
    handleMessage,
    cancel,
    clearContext,
    hasCheckpoint,
    getLoadedLanguages: () => adapter.getLoadedLanguages(),
    getMinValidEpoch: () => minValidEpoch,
    dispose,
  };
}
