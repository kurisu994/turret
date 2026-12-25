// Shiki 高亮共享协议、语言识别规则与公共类型定义
import {
  bundledLanguages,
  type BundledLanguage,
  type BundledTheme,
  type GrammarState,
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
