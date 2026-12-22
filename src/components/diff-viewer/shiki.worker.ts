// Shiki v3 语法高亮 Web Worker、按需语言加载器、跨行 GrammarState 状态机与主线程桥接客户端
import {
  bundledLanguages,
  createHighlighter,
  createJavaScriptRegexEngine,
  type BundledLanguage,
  type BundledTheme,
  type GrammarState,
  type Highlighter,
  type ThemedToken,
} from 'shiki';
import type { DiffLineKind } from '$lib/ipc';

/** 纯文本回退语言标识 */
export const PLAIN_TEXT_LANGUAGE = 'text' as const;

/** 高亮结果允许的语言标识（已捆绑语言或纯文本回退） */
export type ResolvedHighlightLanguage = BundledLanguage | typeof PLAIN_TEXT_LANGUAGE;

/** 高亮明暗主题模式 */
export type ShikiThemeMode = 'light' | 'dark';

/** 明暗模式对应的默认 Shiki 主题名称 */
export const DEFAULT_SHIKI_THEMES: Readonly<Record<ShikiThemeMode, BundledTheme>> = {
  light: 'github-light',
  dark: 'github-dark',
};

/** 单行语法高亮最大字符长度保护阈值（超长行直接安全回退纯文本，避免阻塞 Worker） */
export const DEFAULT_MAX_HIGHLIGHT_LINE_LENGTH = 2_000;

/** Worker 内存缓存的最大文件上下文数量上限 */
const MAX_CONTEXT_CACHE_SIZE = 32;

/** 单文件上下文内保留的最大语法状态检查点数量 */
const MAX_CHECKPOINTS_PER_CONTEXT = 256;

/** 常见扩展名到 Shiki BundledLanguage 的静态映射表 */
export const LANGUAGE_EXTENSION_MAP: Readonly<Record<string, BundledLanguage>> = {
  ts: 'typescript',
  mts: 'typescript',
  cts: 'typescript',
  tsx: 'tsx',
  js: 'javascript',
  mjs: 'javascript',
  cjs: 'javascript',
  jsx: 'jsx',
  svelte: 'svelte',
  vue: 'vue',
  rs: 'rust',
  json: 'json',
  jsonc: 'jsonc',
  json5: 'json5',
  md: 'markdown',
  markdown: 'markdown',
  mdx: 'mdx',
  css: 'css',
  scss: 'scss',
  sass: 'sass',
  less: 'less',
  html: 'html',
  htm: 'html',
  xml: 'xml',
  svg: 'xml',
  plist: 'xml',
  toml: 'toml',
  yaml: 'yaml',
  yml: 'yaml',
  sh: 'bash',
  bash: 'bash',
  zsh: 'bash',
  fish: 'fish',
  ps1: 'powershell',
  bat: 'batch',
  cmd: 'batch',
  py: 'python',
  pyi: 'python',
  go: 'go',
  sql: 'sql',
  c: 'c',
  h: 'c',
  cc: 'cpp',
  cpp: 'cpp',
  cxx: 'cpp',
  hpp: 'cpp',
  hxx: 'cpp',
  cs: 'csharp',
  java: 'java',
  kt: 'kotlin',
  kts: 'kotlin',
  swift: 'swift',
  rb: 'ruby',
  php: 'php',
  lua: 'lua',
  zig: 'zig',
  dart: 'dart',
  r: 'r',
  graphql: 'graphql',
  gql: 'graphql',
  prisma: 'prisma',
  proto: 'protobuf',
  ini: 'ini',
  cfg: 'ini',
  conf: 'ini',
  diff: 'diff',
  patch: 'diff',
  dockerfile: 'dockerfile',
  makefile: 'makefile',
  mk: 'makefile',
  env: 'dotenv',
};

/** 特殊无扩展名或固定文件名到 Shiki BundledLanguage 的映射表 */
export const LANGUAGE_FILENAME_MAP: Readonly<Record<string, BundledLanguage>> = {
  dockerfile: 'dockerfile',
  makefile: 'makefile',
  gnumakefile: 'makefile',
  justfile: 'just',
  'cargo.lock': 'toml',
  '.bashrc': 'bash',
  '.zshrc': 'bash',
  '.bash_profile': 'bash',
  '.profile': 'bash',
  '.env': 'dotenv',
  '.env.local': 'dotenv',
  '.env.development': 'dotenv',
  '.env.production': 'dotenv',
  '.env.test': 'dotenv',
  '.npmrc': 'ini',
  '.editorconfig': 'ini',
  '.gitconfig': 'ini',
};

/** 单条待高亮的 Diff 行输入 */
export interface HighlightInputLine {
  /** 行唯一键（用于结果映射与缓存） */
  lineKey: string;
  /** 行原始文本内容（不含 +/- 前缀） */
  content: string;
  /** 可选 Diff 行类型；用于驱动双轨 GrammarState 演进并跳过 NoNewline */
  kind?: DiffLineKind;
  /** 可选所属 Hunk 标识；同批次跨 Hunk 时强制重置双轨语法状态防串色 */
  hunkId?: string;
}

/** 序列化后的单个高亮 Token（可安全跨 Worker postMessage 传递） */
export interface HighlightedToken {
  content: string;
  offset: number;
  color?: string;
  fontStyle?: number;
}

/** 语法高亮请求入参 */
export interface HighlightRequestParams {
  requestId: string;
  epoch: number;
  contextKey: string;
  filePath: string;
  lang?: string;
  theme?: ShikiThemeMode;
  lines: readonly HighlightInputLine[];
  /** 可选续接的上一分块/上一 Hunk 语法状态检查点键 */
  resumeFromCheckpoint?: string | null;
  /** 可选保存本次末尾语法状态的检查点键 */
  saveCheckpoint?: string | null;
  /** 显式重置当前上下文的语法状态，从文件起始态重新开始 */
  resetGrammarState?: boolean;
  /** 单行最大高亮字符保护上限 */
  maxLineLength?: number;
}

/** 单次高亮成功返回载荷 */
export interface HighlightResultPayload {
  requestId: string;
  epoch: number;
  contextKey: string;
  language: ResolvedHighlightLanguage;
  theme: ShikiThemeMode;
  fallbackPlainText: boolean;
  lines: Record<string, HighlightedToken[]>;
  /** 本次批次结束时的新侧 TextMate 作用域栈（用于调试与验证跨行语法状态延续） */
  finalScopes: string[];
}

/** 主线程发往 Worker 的协议消息 */
export type ShikiWorkerInboundMessage =
  | ({ type: 'highlight' } & HighlightRequestParams)
  | {
      type: 'cancel';
      requestId?: string;
      minEpoch?: number;
    }
  | {
      type: 'clear_context';
      contextKey?: string;
    }
  | {
      type: 'dispose';
    };

/** Worker 发回主线程的协议消息 */
export type ShikiWorkerOutboundMessage =
  | ({ type: 'result' } & HighlightResultPayload)
  | {
      type: 'cancelled';
      requestId: string;
      epoch: number;
      contextKey: string;
    }
  | {
      type: 'error';
      requestId: string;
      epoch: number;
      contextKey: string;
      message: string;
    };

/** 可注入的高亮后端适配器接口（默认封装 Shiki v3，测试时亦可注入可控桩） */
export interface ShikiHighlighterAdapter {
  ensureLanguage(lang: BundledLanguage): Promise<boolean>;
  ensureTheme(theme: BundledTheme): Promise<boolean>;
  tokenizeLine(params: {
    code: string;
    lang: BundledLanguage;
    theme: BundledTheme;
    grammarState?: GrammarState;
  }): {
    tokens: HighlightedToken[];
    grammarState?: GrammarState;
    scopes: string[];
  };
  getLoadedLanguages(): readonly string[];
  dispose(): void;
}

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

/** 判断语言标识是否存在于 Shiki 捆绑语言表中 */
export function isSupportedBundledLanguage(lang: string): lang is BundledLanguage {
  return Object.prototype.hasOwnProperty.call(bundledLanguages, lang);
}

/** 根据文件路径/扩展名映射 Shiki 语言标识；未知扩展名或空路径安全回退为纯文本 'text' */
export function resolveLanguageFromPath(
  filePath: string,
  explicitLang?: string,
): ResolvedHighlightLanguage {
  if (typeof explicitLang === 'string') {
    const normalizedExplicit = explicitLang.trim().toLowerCase();
    if (
      normalizedExplicit === 'text' ||
      normalizedExplicit === 'plaintext' ||
      normalizedExplicit === 'txt' ||
      normalizedExplicit === 'plain'
    ) {
      return PLAIN_TEXT_LANGUAGE;
    }
    if (normalizedExplicit.length > 0 && isSupportedBundledLanguage(normalizedExplicit)) {
      return normalizedExplicit;
    }
  }

  const trimmed = filePath.trim();
  if (trimmed.length === 0) {
    return PLAIN_TEXT_LANGUAGE;
  }

  const normalized = trimmed.replace(/\\/g, '/');
  const slashIdx = normalized.lastIndexOf('/');
  const baseName = (slashIdx >= 0 ? normalized.slice(slashIdx + 1) : normalized).trim();
  if (baseName.length === 0) {
    return PLAIN_TEXT_LANGUAGE;
  }

  const lowerBase = baseName.toLowerCase();
  const exactMatch = LANGUAGE_FILENAME_MAP[lowerBase];
  if (exactMatch && isSupportedBundledLanguage(exactMatch)) {
    return exactMatch;
  }

  // 处理形如 .env.staging 的前缀文件名
  if (lowerBase.startsWith('.env.')) {
    return 'dotenv';
  }
  if (lowerBase.startsWith('dockerfile.')) {
    return 'dockerfile';
  }

  const dotIdx = lowerBase.lastIndexOf('.');
  if (dotIdx <= 0 || dotIdx === lowerBase.length - 1) {
    return PLAIN_TEXT_LANGUAGE;
  }

  const ext = lowerBase.slice(dotIdx + 1);
  const mapped = LANGUAGE_EXTENSION_MAP[ext];
  if (mapped && isSupportedBundledLanguage(mapped)) {
    return mapped;
  }

  return PLAIN_TEXT_LANGUAGE;
}

/** 构造纯文本单 Token 数组（保证空行与普通文本均有确定输出） */
export function createPlainTextTokens(content: string): HighlightedToken[] {
  return [{ content, offset: 0 }];
}

function toSerializableTokens(rawTokens: readonly ThemedToken[] | undefined, fallbackText: string): HighlightedToken[] {
  if (!rawTokens || rawTokens.length === 0) {
    return createPlainTextTokens(fallbackText);
  }
  return rawTokens.map((token) => {
    const item: HighlightedToken = {
      content: token.content,
      offset: token.offset,
    };
    if (typeof token.color === 'string' && token.color.length > 0) {
      item.color = token.color;
    }
    if (typeof token.fontStyle === 'number' && token.fontStyle !== 0) {
      item.fontStyle = token.fontStyle;
    }
    return item;
  });
}

/** 创建基于 Shiki v3 + 纯 JS 正则引擎的按需高亮适配器（零 WASM 依赖，兼容 Web Worker 与 Vitest Node） */
export function createShikiHighlighterAdapter(): ShikiHighlighterAdapter {
  let highlighterPromise: Promise<Highlighter> | null = null;
  let highlighterInstance: Highlighter | null = null;
  let disposed = false;

  const loadedLanguages = new Set<string>();
  const loadingLanguages = new Map<string, Promise<boolean>>();
  const loadedThemes = new Set<string>();
  const loadingThemes = new Map<string, Promise<boolean>>();

  async function getHighlighter(): Promise<Highlighter> {
    if (disposed) {
      throw new Error('Shiki highlighter adapter has been disposed');
    }
    if (highlighterInstance !== null) {
      return highlighterInstance;
    }
    if (highlighterPromise === null) {
      highlighterPromise = createHighlighter({
        themes: [],
        langs: [],
        engine: createJavaScriptRegexEngine({ forgiving: true }),
      }).then((instance) => {
        if (disposed) {
          instance.dispose();
          throw new Error('Shiki highlighter adapter was disposed during initialization');
        }
        highlighterInstance = instance;
        return instance;
      });
    }
    return await highlighterPromise;
  }

  async function ensureTheme(theme: BundledTheme): Promise<boolean> {
    if (disposed) {
      return false;
    }
    if (loadedThemes.has(theme)) {
      return true;
    }
    const existing = loadingThemes.get(theme);
    if (existing !== undefined) {
      return await existing;
    }

    const task = (async () => {
      try {
        const instance = await getHighlighter();
        await instance.loadTheme(theme);
        loadedThemes.add(theme);
        return true;
      } catch {
        return false;
      } finally {
        loadingThemes.delete(theme);
      }
    })();

    loadingThemes.set(theme, task);
    return await task;
  }

  async function ensureLanguage(lang: BundledLanguage): Promise<boolean> {
    if (disposed || !isSupportedBundledLanguage(lang)) {
      return false;
    }
    if (loadedLanguages.has(lang)) {
      return true;
    }
    const existing = loadingLanguages.get(lang);
    if (existing !== undefined) {
      return await existing;
    }

    const task = (async () => {
      try {
        const instance = await getHighlighter();
        await instance.loadLanguage(lang);
        loadedLanguages.add(lang);
        return true;
      } catch {
        return false;
      } finally {
        loadingLanguages.delete(lang);
      }
    })();

    loadingLanguages.set(lang, task);
    return await task;
  }

  function tokenizeLine(params: {
    code: string;
    lang: BundledLanguage;
    theme: BundledTheme;
    grammarState?: GrammarState;
  }): {
    tokens: HighlightedToken[];
    grammarState?: GrammarState;
    scopes: string[];
  } {
    if (disposed || highlighterInstance === null) {
      return {
        tokens: createPlainTextTokens(params.code),
        grammarState: params.grammarState,
        scopes: [],
      };
    }

    const result = highlighterInstance.codeToTokens(params.code, {
      lang: params.lang,
      theme: params.theme,
      grammarState: params.grammarState,
    });
    const nextState = result.grammarState;
    const scopes = nextState?.getScopes(params.theme) ?? nextState?.getScopes() ?? [];
    return {
      tokens: toSerializableTokens(result.tokens[0], params.code),
      grammarState: nextState,
      scopes: [...scopes],
    };
  }

  function dispose(): void {
    if (disposed) {
      return;
    }
    disposed = true;
    loadedLanguages.clear();
    loadingLanguages.clear();
    loadedThemes.clear();
    loadingThemes.clear();
    if (highlighterInstance !== null) {
      highlighterInstance.dispose();
      highlighterInstance = null;
    }
    highlighterPromise = null;
  }

  return {
    ensureLanguage,
    ensureTheme,
    tokenizeLine,
    getLoadedLanguages: () => [...loadedLanguages],
    dispose,
  };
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
