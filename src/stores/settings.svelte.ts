// 基于 Svelte 5 Runes 的 General 与 AI 设置状态库：安全持久化、严格校验与零明文密钥回显（a10 / Q10）

import {
  IPC_COMMANDS,
  extractConfirmedAiConfigVersion,
  invokeAiSecretStatus,
  invokeCommand,
  isCommandError,
  normalizeCommandError,
  type CommandError,
  type CommandErrorCode,
} from '$lib/ipc';

/** 持久化配置结构版本号 */
export const SETTINGS_SCHEMA_VERSION = 1;

/** 默认本地存储键名 */
export const DEFAULT_SETTINGS_STORAGE_KEY = 'turret.settings.v1';

/** 默认系统钥匙串账号名（与后端 keychain.rs 规范化口径一致） */
export const DEFAULT_AI_KEYCHAIN_ACCOUNT = 'default';

/** 固定系统钥匙串服务名（与 src-tauri/src/ai/keychain.rs 保持一致） */
export const KEYCHAIN_SERVICE_ID = 'cn.turret.desktop.ai';

/** AI 上下文字符预算允许下限 */
export const MIN_AI_CHAR_BUDGET = 1_000;

/** AI 上下文字符预算允许上限 */
export const MAX_AI_CHAR_BUDGET = 200_000;

/** AI 上下文字符预算默认值 */
export const DEFAULT_AI_CHAR_BUDGET = 24_000;

/** 近期提交标题条数允许下限 */
export const MIN_RECENT_TITLE_LIMIT = 0;

/** 近期提交标题条数允许上限 */
export const MAX_RECENT_TITLE_LIMIT = 50;

/** 近期提交标题条数默认值 */
export const DEFAULT_RECENT_TITLE_LIMIT = 5;

/** 钥匙串账号名最大 UTF-8 字节长度（与后端 keychain.rs 对齐） */
const MAX_KEYCHAIN_ACCOUNT_BYTES = 256;

/** 常规设置状态 */
export interface GeneralSettingsState {
  gitPath: string;
  externalEditor: string;
  externalDiffTool: string;
}

/** AI 设置运行时状态（仅保存密钥是否已配置的布尔状态，绝不保存明文密钥） */
export interface AiSettingsState {
  baseUrl: string;
  model: string;
  systemPrompt: string;
  charBudget: number;
  includeRecentTitles: boolean;
  recentTitleLimit: number;
  apiKeyConfigured: boolean;
}

/** 可安全持久化的 AI 非敏感配置字段（严格排除任何密钥与配置状态字段） */
export type PersistedAiSettings = Omit<AiSettingsState, 'apiKeyConfigured'>;

/** 可安全持久化的设置载荷（绝不包含任何 apiKey / secret / token 字段） */
export interface PersistedSettingsPayload {
  version: number;
  general: GeneralSettingsState;
  ai: PersistedAiSettings;
}

/** 键值持久化存储适配器接口 */
export interface StorageAdapter {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem?(key: string): void;
}

/** 内存存储适配器扩展接口（便于回退与单元测试校验原始落盘内容） */
export interface MemoryStorageAdapter extends StorageAdapter {
  removeItem(key: string): void;
  snapshot(): Record<string, string>;
}

/** 写入系统凭据时的可选上下文（用于绑定已确认端点指纹，R2-NEW-P0-01） */
export interface SecretSetOptions {
  baseUrl?: string;
}

/** 系统凭据非敏感元数据快照（零明文密钥读取，R2-NEW-P0-01 / R2-NEW-P1-01 / P0-07） */
export interface SecretMetadataSnapshot {
  configured: boolean;
  confirmedConfigVersion: number | null;
  activeConfigVersion?: number | null;
  boundEndpointFingerprint: string | null;
  hasBoundEndpoint: boolean;
  endpointBindingRequired?: boolean;
}

/**
 * 系统凭据适配器接口：
 * 故意不提供任何读取明文密钥的 getApiKey 方法，启动与打开设置页仅可查询布尔配置状态，
 * 从类型与接口契约层彻底阻断明文回显。
 */
export interface SecretAdapter {
  setApiKey(
    account: string,
    apiKey: string,
    options?: SecretSetOptions,
  ): Promise<void> | void;
  clearApiKey(account: string): Promise<void> | void;
  hasApiKey(account: string): Promise<boolean> | boolean;
  /** 可选读取最近一次 `ai.secret.status` 探测回报的后端 `details.confirmedConfigVersion` 水位（10I P0-07） */
  getLastConfirmedConfigVersion?(): number | null;
  /** 可选读取最近一次 `ai.secret.status` 探测回报的非敏感元数据快照（R2-NEW-P0-01 / P1-01） */
  getLastSecretMetadata?(): SecretMetadataSnapshot | null;
}

/** 常规设置字段联合类型 */
export type GeneralSettingsField =
  | 'gitPath'
  | 'externalEditor'
  | 'externalDiffTool';

/** AI 设置字段联合类型 */
export type AiSettingsField =
  | 'baseUrl'
  | 'model'
  | 'systemPrompt'
  | 'charBudget'
  | 'includeRecentTitles'
  | 'recentTitleLimit'
  | 'apiKey';

/** 常规设置字段级校验错误映射 */
export type GeneralValidationErrors = Partial<Record<GeneralSettingsField, string>>;

/** AI 设置字段级校验错误映射 */
export type AiValidationErrors = Partial<Record<AiSettingsField, string>>;

/** 通用纯校验结果 */
export interface ValidationResult<TFields extends string> {
  valid: boolean;
  errors: Partial<Record<TFields, string>>;
}

/** 设置保存操作结果 */
export interface SettingsSaveResult<TFields extends string> {
  ok: boolean;
  errors: Partial<Record<TFields, string>>;
  storageError: string | null;
}

/** API Key 写入或清除操作结果（绝不回传明文密钥） */
export interface ApiKeyActionResult {
  ok: boolean;
  configured: boolean;
  error: string | null;
  code?: CommandErrorCode;
}

/** Base URL 校验可选项（默认拒绝非回环主机明文 http://，与后端 client.rs 对齐） */
export interface ValidateBaseUrlOptions {
  allowInsecureRemoteHttp?: boolean;
}

/** 系统凭据适配器受控错误（兼容 CommandError 结构与标准 Error） */
export class SecretAdapterError extends Error implements CommandError {
  readonly code: CommandErrorCode;
  readonly retryable: boolean;
  readonly details: unknown | null;

  constructor(
    code: CommandErrorCode,
    message: string,
    options?: { retryable?: boolean; details?: unknown | null },
  ) {
    super(message);
    this.name = 'SecretAdapterError';
    this.code = code;
    this.retryable = options?.retryable ?? false;
    this.details = options?.details ?? null;
  }
}

/** 设置恢复阻断原因代码（R2-NEW-P0-01：防止配置异常回落默认端点或旧未绑定凭据外发私有密钥与代码上下文） */
export type SettingsRecoveryBlockReasonCode =
  | 'storage_read_failed'
  | 'json_corrupted'
  | 'base_url_sanitized'
  | 'missing_settings_with_credentials'
  | 'bound_endpoint_mismatch'
  | 'unbound_endpoint_credential';

/** 设置加载结果 */
export interface SettingsLoadResult {
  ok: boolean;
  error: string | null;
  endpointConfirmationRequired: boolean;
  recoveryBlocked: boolean;
  recoveryBlockReason: string | null;
  recoveryBlockCode: SettingsRecoveryBlockReasonCode | null;
}

/** 重置范围 */
export type SettingsResetScope = 'all' | 'general' | 'ai';

/** 最近一次成功保存的分区标识 */
export type SettingsSavedSection = 'general' | 'ai' | 'apiKey' | 'reset';

/** 创建设置 Store 的可注入选项 */
export interface CreateSettingsStoreOptions {
  storage?: StorageAdapter;
  secrets?: SecretAdapter;
  storageKey?: string;
  keychainAccount?: string;
}

/** 常规设置默认常量 */
export const DEFAULT_GENERAL_SETTINGS: Readonly<GeneralSettingsState> = Object.freeze({
  gitPath: '',
  externalEditor: '',
  externalDiffTool: '',
});

/** AI 设置默认常量 */
export const DEFAULT_AI_SETTINGS: Readonly<AiSettingsState> = Object.freeze({
  baseUrl: 'https://api.openai.com/v1',
  model: 'gpt-4o-mini',
  systemPrompt:
    'You are a concise Git commit message assistant. Write a clear subject line and optional body strictly matching the staged diff.',
  charBudget: DEFAULT_AI_CHAR_BUDGET,
  includeRecentTitles: false,
  recentTitleLimit: DEFAULT_RECENT_TITLE_LIMIT,
  apiKeyConfigured: false,
});

/** 检查单行字符串是否包含控制字符（含 ASCII C0、DEL 与 C1 控制字符，与后端 char::is_control 对齐） */
export function hasControlCharacters(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      return true;
    }
  }
  return false;
}

/** 检查多行文本是否包含除常规换行/制表符以外的非法控制字符（如 NUL、DEL、C1 控制字符） */
export function hasDisallowedMultilineControlChars(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code === 0x09 || code === 0x0a || code === 0x0d) {
      continue;
    }
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      return true;
    }
  }
  return false;
}

/** 规范化系统钥匙串账号名：去首尾空白并转小写，异常时安全回退默认账号 */
export function normalizeKeychainAccount(rawAccount?: string): string {
  if (typeof rawAccount !== 'string') {
    return DEFAULT_AI_KEYCHAIN_ACCOUNT;
  }
  const trimmed = rawAccount.trim();
  if (trimmed.length === 0 || hasControlCharacters(trimmed)) {
    return DEFAULT_AI_KEYCHAIN_ACCOUNT;
  }
  const byteLength = new TextEncoder().encode(trimmed).length;
  if (byteLength > MAX_KEYCHAIN_ACCOUNT_BYTES) {
    return DEFAULT_AI_KEYCHAIN_ACCOUNT;
  }
  return trimmed.toLowerCase();
}

/** 严格解析整数输入框值：拒绝空串、小数与非法字符，避免 Number('') === 0 误判 */
export function parseStrictIntegerInput(raw: string | number): number {
  if (typeof raw === 'number') {
    return raw;
  }
  const trimmed = raw.trim();
  if (trimmed.length === 0 || !/^-?\d+$/.test(trimmed)) {
    return Number.NaN;
  }
  return Number.parseInt(trimmed, 10);
}

/** 校验 Git 可执行路径：允许空串自动探测与包含空格的合法路径，禁止控制字符与 NUL */
export function validateGitPath(rawPath: string): string | null {
  if (typeof rawPath !== 'string') {
    return 'Git 路径必须为文本字符串';
  }
  if (hasControlCharacters(rawPath)) {
    return 'Git 路径不能包含控制字符或 NUL 字符';
  }
  return null;
}

/** 校验外部工具路径/命令：允许空串与带空格路径/参数，禁止控制字符与 NUL */
export function validateExternalToolPath(rawValue: string, label: string): string | null {
  if (typeof rawValue !== 'string') {
    return `${label}必须为文本字符串`;
  }
  if (hasControlCharacters(rawValue)) {
    return `${label}不能包含控制字符或 NUL 字符`;
  }
  return null;
}

/** 校验完整常规设置对象 */
export function validateGeneralSettings(
  input: GeneralSettingsState,
): ValidationResult<GeneralSettingsField> {
  const errors: GeneralValidationErrors = {};

  const gitPathError = validateGitPath(input.gitPath);
  if (gitPathError !== null) {
    errors.gitPath = gitPathError;
  }

  const editorError = validateExternalToolPath(input.externalEditor, '外部编辑器路径');
  if (editorError !== null) {
    errors.externalEditor = editorError;
  }

  const diffToolError = validateExternalToolPath(
    input.externalDiffTool,
    '外部 Diff 工具路径',
  );
  if (diffToolError !== null) {
    errors.externalDiffTool = diffToolError;
  }

  return {
    valid: Object.keys(errors).length === 0,
    errors,
  };
}

const STRICT_IPV4_LOOPBACK_RE =
  /^127\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)\.(?:25[0-5]|2[0-4]\d|1\d\d|[1-9]?\d)$/;

function isValidPortString(portStr: string): boolean {
  if (portStr.length === 0 || !/^\d+$/.test(portStr)) {
    return false;
  }
  const port = Number(portStr);
  return Number.isInteger(port) && port >= 1 && port <= 65535;
}

/** 判定主机是否为允许明文 http:// 的本地回环地址（localhost / 127.0.0.0/8 / [::1]） */
export function isLoopbackHostname(
  rawHost: string,
  parsedHostname: string,
  isBracketedIpv6: boolean,
): boolean {
  if (isBracketedIpv6) {
    return parsedHostname === '[::1]';
  }
  const lowerRaw = rawHost.toLowerCase();
  if (lowerRaw === 'localhost' && parsedHostname === 'localhost') {
    return true;
  }
  if (STRICT_IPV4_LOOPBACK_RE.test(rawHost) && parsedHostname === rawHost) {
    return true;
  }
  return false;
}

/** Base URL 迭代百分号解码最大轮次（10I P0-04，与后端 client.rs `MAX_BASE_URL_PERCENT_DECODE_ROUNDS = 16` 严格对齐） */
export const MAX_BASE_URL_PERCENT_DECODE_PASSES = 16;

/** Base URL 路径参数与凭据赋值拦截敏感键集合（25 项 ASCII 小写，与后端 client.rs `BASE_URL_CREDENTIAL_KEYS` 100% 一致） */
export const BASE_URL_CREDENTIAL_KEYS: readonly string[] = Object.freeze([
  'api_key',
  'api-key',
  'apikey',
  'access_token',
  'access-token',
  'accesstoken',
  'refresh_token',
  'refresh-token',
  'refreshtoken',
  'auth_token',
  'auth-token',
  'authtoken',
  'client_secret',
  'client-secret',
  'clientsecret',
  'token',
  'secret',
  'password',
  'passwd',
  'pwd',
  'key',
  'authorization',
  'auth',
  'credentials',
  'credential',
]);

function isHexDigitCharCode(code: number): boolean {
  return (
    (code >= 0x30 && code <= 0x39) ||
    (code >= 0x41 && code <= 0x46) ||
    (code >= 0x61 && code <= 0x66)
  );
}

/** 校验字符串中全部百分号序列均合法且完整（`%` 后必须紧跟两位十六进制字符 `[0-9a-fA-F]{2}`，与后端 client.rs 对齐） */
function validatePercentEncodingSyntax(input: string): string | null {
  let i = 0;
  while (i < input.length) {
    if (input.charCodeAt(i) === 0x25) {
      if (i + 2 >= input.length) {
        return 'Base URL 包含不完整的百分号编码序列';
      }
      if (
        !isHexDigitCharCode(input.charCodeAt(i + 1)) ||
        !isHexDigitCharCode(input.charCodeAt(i + 2))
      ) {
        return 'Base URL 包含非法的百分号编码序列';
      }
      i += 3;
      continue;
    }
    i += 1;
  }
  return null;
}

/**
 * 仅对单字节 ASCII 百分号转义（%00–%7F）执行单轮安全解码，避免畸形序列抛错或破坏多字节 UTF-8。
 */
function decodeAsciiPercentOnce(input: string): string {
  return input.replace(/%([0-9a-fA-F]{2})/g, (match, hex: string) => {
    const code = Number.parseInt(hex, 16);
    return code >= 0x00 && code <= 0x7f ? String.fromCharCode(code) : match;
  });
}

/** 检查字符串是否仍包含任何可解码的 `%[0-9a-fA-F]{2}` 百分号编码序列 */
function containsPercentHexSequence(input: string): boolean {
  for (let i = 0; i + 2 < input.length; i += 1) {
    if (
      input.charCodeAt(i) === 0x25 &&
      isHexDigitCharCode(input.charCodeAt(i + 1)) &&
      isHexDigitCharCode(input.charCodeAt(i + 2))
    ) {
      return true;
    }
  }
  return false;
}

/** 检查路径段中是否存在 `;...=` 形式的矩阵参数赋值 */
function pathHasMatrixAssignment(path: string): boolean {
  let offset = 0;
  while (offset < path.length) {
    const semiIdx = path.indexOf(';', offset);
    if (semiIdx === -1) {
      return false;
    }
    const afterSemi = path.slice(semiIdx + 1);
    const slashIdx = afterSemi.indexOf('/');
    const segment = slashIdx === -1 ? afterSemi : afterSemi.slice(0, slashIdx);
    if (segment.includes('=')) {
      return true;
    }
    offset = semiIdx + 1;
  }
  return false;
}

function pathContainsCredentialKeywordCi(path: string): boolean {
  const lowered = path.toLowerCase();
  return BASE_URL_CREDENTIAL_KEYS.some((key) => lowered.includes(key));
}

/** 检查路径中是否存在 `(/|;|&|,|%|^)<凭据键>=` 赋值结构（大小写不敏感，与后端 client.rs 逐项一致） */
function pathHasCredentialAssignment(path: string): boolean {
  const lowered = path.toLowerCase();
  for (let idx = 0; idx < lowered.length; idx += 1) {
    const prev = idx === 0 ? '' : lowered[idx - 1];
    const validPrefix =
      idx === 0 ||
      prev === '/' ||
      prev === ';' ||
      prev === '&' ||
      prev === ',' ||
      prev === '%';
    if (!validPrefix) {
      continue;
    }
    const tail = lowered.slice(idx);
    for (const key of BASE_URL_CREDENTIAL_KEYS) {
      if (tail.startsWith(key)) {
        const afterKey = tail.slice(key.length).replace(/^[ \t\r\n]+/, '');
        if (afterKey.startsWith('=')) {
          return true;
        }
      }
    }
  }
  return false;
}

/** 校验单层（原始或任一解码轮次）Base URL 是否包含敏感分隔符或路径参数凭据注入结构 */
function checkBaseUrlLayerInjection(
  wholeLayer: string,
  pathLayer: string,
): string | null {
  if (hasControlCharacters(wholeLayer)) {
    return 'Base URL 不允许包含百分号编码的控制字符';
  }
  if (wholeLayer.includes('?')) {
    return 'Base URL 不允许包含查询参数或编码后的查询分隔符 (? / %3F)，请勿在 URL 中携带 API Key 或查询参数';
  }
  if (wholeLayer.includes('#')) {
    return 'Base URL 不允许包含片段标识符或编码后的片段分隔符 (# / %23)';
  }
  if (wholeLayer.includes('@')) {
    return 'Base URL 不允许内嵌或编码用户名/凭据 (@ / %40)，请通过下方 API Key 区域配置凭据';
  }
  if (wholeLayer.includes('{') || wholeLayer.includes('}')) {
    return 'Base URL 不允许包含花括号 ({})';
  }
  if (wholeLayer.includes('\\')) {
    return 'Base URL 不允许包含反斜杠 (\\)';
  }
  if (pathLayer.includes('[') || pathLayer.includes(']')) {
    return 'Base URL 路径不允许包含方括号 ([])';
  }

  // 检查路径参数（;param=value、;api_key=...、;credentials=...、;token=... 等，大小写不敏感）
  if (
    pathLayer.includes(';') &&
    (pathHasMatrixAssignment(pathLayer) || pathContainsCredentialKeywordCi(pathLayer))
  ) {
    return 'Base URL 路径不允许包含路径参数或凭据赋值结构 (; / %3B)，请通过下方 API Key 区域配置凭据';
  }

  if (pathHasCredentialAssignment(pathLayer)) {
    return 'Base URL 路径不允许包含凭据键值对赋值（含 %3D 编码赋值），请通过下方 API Key 区域配置凭据';
  }

  return null;
}

/**
 * 检测 Base URL 中的路径参数凭据赋值与多层百分号编码敏感分隔/凭据结构（10D P0-01 / 10I P0-04）：
 * - 迭代执行 ASCII 百分号解码直至不动点（上限 16 轮）；
 * - 第 0 轮（解码前）及每轮解码后均执行百分号语法完整性校验（任意非法/不完整 `%` 立即拒绝）与敏感参数/凭据键/userinfo/query/fragment 检查；
 * - 达到 16 轮上限仍未收敛到不动点且仍包含任何 `%[0-9a-fA-F]{2}` 时立即拒绝。
 */
function detectBaseUrlCredentialInjection(
  trimmed: string,
  rawPath: string,
): string | null {
  const initialWholeSyntaxErr = validatePercentEncodingSyntax(trimmed);
  if (initialWholeSyntaxErr !== null) {
    return initialWholeSyntaxErr;
  }
  const initialPathSyntaxErr = validatePercentEncodingSyntax(rawPath);
  if (initialPathSyntaxErr !== null) {
    return initialPathSyntaxErr;
  }

  let currentWhole = trimmed;
  let currentPath = rawPath;

  const initialError = checkBaseUrlLayerInjection(currentWhole, currentPath);
  if (initialError !== null) {
    return initialError;
  }

  let converged = false;
  for (let pass = 0; pass < MAX_BASE_URL_PERCENT_DECODE_PASSES; pass += 1) {
    const nextWhole = decodeAsciiPercentOnce(currentWhole);
    const nextPath = decodeAsciiPercentOnce(currentPath);
    if (nextWhole === currentWhole && nextPath === currentPath) {
      converged = true;
      break;
    }
    currentWhole = nextWhole;
    currentPath = nextPath;

    const wholeSyntaxErr = validatePercentEncodingSyntax(currentWhole);
    if (wholeSyntaxErr !== null) {
      return wholeSyntaxErr;
    }
    const pathSyntaxErr = validatePercentEncodingSyntax(currentPath);
    if (pathSyntaxErr !== null) {
      return pathSyntaxErr;
    }

    const layerError = checkBaseUrlLayerInjection(currentWhole, currentPath);
    if (layerError !== null) {
      return layerError;
    }
  }

  if (
    !converged &&
    (containsPercentHexSequence(currentWhole) ||
      containsPercentHexSequence(currentPath))
  ) {
    return 'Base URL 达到最大百分号解码轮次（16 轮）后仍未收敛，仍包含可解码的百分号编码序列，已拒绝以防凭据注入绕过';
  }

  return null;
}

/**
 * 计算 AI Base URL 的权威规范化端点指纹（与后端 client.rs `normalize_endpoint_fingerprint` 逐字符一致）：
 * - 先经过完整 Base URL 安全校验，非法输入返回 null；
 * - scheme 与 host 转小写、IPv6 采用标准压缩形式、省略协议默认端口（http:80 / https:443）、
 *   合并连续斜杠去尾斜杠并补齐标准 Chat Completions 路径。
 */
export function normalizeAiEndpointFingerprint(
  rawUrl: string,
  options?: ValidateBaseUrlOptions,
): string | null {
  if (validateBaseUrl(rawUrl, options) !== null) {
    return null;
  }
  const trimmed = rawUrl.trim();
  const parsed = new URL(trimmed);
  const scheme = parsed.protocol === 'http:' ? 'http' : 'https';
  const defaultPort = scheme === 'http' ? '80' : '443';
  const canonicalHost = parsed.hostname.toLowerCase();
  const portSuffix =
    parsed.port.length > 0 && parsed.port !== defaultPort ? `:${parsed.port}` : '';

  const schemeSepIdx = trimmed.indexOf('://');
  const rest = trimmed.slice(schemeSepIdx + 3);
  const slashIdx = rest.indexOf('/');
  const rawPath = slashIdx === -1 ? '' : rest.slice(slashIdx);

  let collapsed = '';
  let prevSlash = false;
  for (let i = 0; i < rawPath.length; i += 1) {
    const ch = rawPath[i];
    if (ch === '/') {
      if (!prevSlash) {
        collapsed += '/';
        prevSlash = true;
      }
    } else {
      collapsed += ch;
      prevSlash = false;
    }
  }
  while (collapsed.endsWith('/')) {
    collapsed = collapsed.slice(0, -1);
  }

  const normalizedPath = collapsed.endsWith('/chat/completions')
    ? collapsed
    : collapsed.endsWith('/v1')
      ? `${collapsed}/chat/completions`
      : `${collapsed}/v1/chat/completions`;

  return `${scheme}://${canonicalHost}${portSuffix}${normalizedPath}`;
}

/**
 * 校验 AI Base URL（与后端 client.rs 规则严格对齐，含 10D P0-01 凭据注入加固）：
 * - 拒绝空值、控制字符与内部空白；
 * - 拒绝任何 query (?)、fragment (#)、userinfo (@)、花括号 ({})、反斜杠 (\)、非 IPv6 方括号 ([]) 与端口 0；
 * - 拒绝路径参数凭据赋值（如 `;api_key=...`、`;token=...` 等）及百分号编码敏感分隔与凭据结构（`%3F` / `%23` / `%40` / `%3B` / `%3D`）；
 * - 仅允许 https:// 与 http://，且默认拒绝非回环主机（localhost / 127.0.0.0/8 / [::1]）的 http:// 地址。
 */
export function validateBaseUrl(
  rawUrl: string,
  options?: ValidateBaseUrlOptions,
): string | null {
  if (typeof rawUrl !== 'string') {
    return 'Base URL 必须为文本字符串';
  }
  if (hasControlCharacters(rawUrl)) {
    return 'Base URL 不能包含控制字符或换行符';
  }
  const trimmed = rawUrl.trim();
  if (trimmed.length === 0) {
    return 'Base URL 不能为空';
  }
  if (/\s/.test(trimmed)) {
    return 'Base URL 不能包含空白字符';
  }
  if (trimmed.includes('?')) {
    return 'Base URL 不允许包含查询参数 (?)，请勿在 URL 中携带 API Key 或任何查询参数';
  }
  if (trimmed.includes('#')) {
    return 'Base URL 不允许包含片段标识符 (#)';
  }
  if (trimmed.includes('@')) {
    return 'Base URL 不允许内嵌用户名、密码或凭据 (@)，请通过下方 API Key 区域配置凭据';
  }
  if (trimmed.includes('{') || trimmed.includes('}')) {
    return 'Base URL 不允许包含花括号 ({})';
  }
  if (trimmed.includes('\\')) {
    return 'Base URL 不允许包含反斜杠 (\\)';
  }

  const schemeSepIdx = trimmed.indexOf('://');
  if (schemeSepIdx <= 0) {
    return 'Base URL 必须包含 http:// 或 https:// 协议前缀';
  }
  const rawScheme = trimmed.slice(0, schemeSepIdx).toLowerCase();
  if (rawScheme !== 'http' && rawScheme !== 'https') {
    return 'Base URL 仅支持 http:// 或 https:// 协议';
  }

  const rest = trimmed.slice(schemeSepIdx + 3);
  const slashIdx = rest.indexOf('/');
  const authority = slashIdx === -1 ? rest : rest.slice(0, slashIdx);
  const rawPath = slashIdx === -1 ? '' : rest.slice(slashIdx);

  const injectionError = detectBaseUrlCredentialInjection(trimmed, rawPath);
  if (injectionError !== null) {
    return injectionError;
  }

  if (authority.length === 0) {
    return 'Base URL 必须包含有效主机名 (host)';
  }
  if (authority.includes('@')) {
    return 'Base URL 不允许内嵌用户名或密码，请通过下方 API Key 区域配置凭据';
  }
  if (rawPath.includes('[') || rawPath.includes(']')) {
    return 'Base URL 路径不允许包含方括号 ([])';
  }

  let rawHost: string;
  let isBracketedIpv6 = false;

  if (authority.startsWith('[')) {
    isBracketedIpv6 = true;
    const closeIdx = authority.indexOf(']');
    if (closeIdx === -1) {
      return 'Base URL 的 IPv6 主机地址缺少闭合方括号';
    }
    const ipv6Host = authority.slice(1, closeIdx);
    if (
      ipv6Host.length === 0 ||
      !ipv6Host.includes(':') ||
      !/^[0-9a-fA-F:.]+$/.test(ipv6Host)
    ) {
      return 'Base URL 包含非法的 IPv6 主机地址';
    }
    const afterClose = authority.slice(closeIdx + 1);
    if (afterClose.length > 0) {
      if (!afterClose.startsWith(':')) {
        return 'Base URL 的 IPv6 主机后包含非法字符或端口格式';
      }
      if (!isValidPortString(afterClose.slice(1))) {
        return 'Base URL 端口号无效（必须为 1–65535 之间的整数，禁止端口 0）';
      }
    }
    rawHost = ipv6Host;
  } else {
    if (authority.includes('[') || authority.includes(']')) {
      return 'Base URL 非 IPv6 主机不允许包含方括号 ([])';
    }
    const firstColon = authority.indexOf(':');
    if (firstColon !== -1) {
      if (authority.indexOf(':', firstColon + 1) !== -1) {
        return 'Base URL 主机段包含多个冒号（IPv6 地址须使用方括号包裹）';
      }
      rawHost = authority.slice(0, firstColon);
      if (!isValidPortString(authority.slice(firstColon + 1))) {
        return 'Base URL 端口号无效（必须为 1–65535 之间的整数，禁止端口 0）';
      }
    } else {
      rawHost = authority;
    }

    if (
      rawHost.length === 0 ||
      rawHost === '.' ||
      rawHost === '..' ||
      rawHost.startsWith('.')
    ) {
      return 'Base URL 主机名格式无效';
    }
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return 'Base URL 格式无效，请输入合法的 http:// 或 https:// 地址';
  }

  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    return 'Base URL 仅支持 http:// 或 https:// 协议';
  }
  if (parsed.hostname.trim().length === 0) {
    return 'Base URL 必须包含有效主机名 (host)';
  }
  if (parsed.username.length > 0 || parsed.password.length > 0) {
    return 'Base URL 不允许内嵌用户名或密码，请通过下方 API Key 区域配置凭据';
  }
  if (parsed.search.length > 0) {
    return 'Base URL 不允许包含查询参数 (?)';
  }
  if (parsed.hash.length > 0) {
    return 'Base URL 不允许包含片段标识符 (#)';
  }
  if (parsed.port === '0') {
    return 'Base URL 端口号不能为 0';
  }

  const allowInsecureRemoteHttp = options?.allowInsecureRemoteHttp === true;
  if (
    parsed.protocol === 'http:' &&
    !allowInsecureRemoteHttp &&
    !isLoopbackHostname(rawHost, parsed.hostname, isBracketedIpv6)
  ) {
    return '非本地回环地址仅允许使用 https:// 协议（本地服务支持 http://localhost、http://127.0.0.0/8 或 http://[::1]）';
  }

  return null;
}

/** 校验模型名称（拒绝空值与控制字符，与后端 client.rs 规则对齐） */
export function validateModel(rawModel: string): string | null {
  if (typeof rawModel !== 'string') {
    return '模型名称必须为文本字符串';
  }
  if (hasControlCharacters(rawModel)) {
    return '模型名称不能包含控制字符或换行符';
  }
  if (rawModel.trim().length === 0) {
    return '模型名称不能为空';
  }
  return null;
}

/** 校验自定义 System Prompt（允许多行换行与制表符，禁止 NUL 等非法控制字符） */
export function validateSystemPrompt(rawPrompt: string): string | null {
  if (typeof rawPrompt !== 'string') {
    return 'System Prompt 必须为文本字符串';
  }
  if (hasDisallowedMultilineControlChars(rawPrompt)) {
    return 'System Prompt 不能包含 NUL 或非法控制字符';
  }
  return null;
}

/** 校验上下文字符预算：必须为 1000..=200000 范围内的正整数 */
export function validateCharBudget(value: number): string | null {
  if (
    typeof value !== 'number' ||
    !Number.isFinite(value) ||
    !Number.isInteger(value) ||
    value < MIN_AI_CHAR_BUDGET ||
    value > MAX_AI_CHAR_BUDGET
  ) {
    return `上下文字符预算必须为 ${MIN_AI_CHAR_BUDGET} 至 ${MAX_AI_CHAR_BUDGET} 之间的整数`;
  }
  return null;
}

/** 校验近期提交标题参考条数：必须为 0..=50 范围内的整数 */
export function validateRecentTitleLimit(value: number): string | null {
  if (
    typeof value !== 'number' ||
    !Number.isFinite(value) ||
    !Number.isInteger(value) ||
    value < MIN_RECENT_TITLE_LIMIT ||
    value > MAX_RECENT_TITLE_LIMIT
  ) {
    return `近期提交标题条数必须为 ${MIN_RECENT_TITLE_LIMIT} 至 ${MAX_RECENT_TITLE_LIMIT} 之间的整数`;
  }
  return null;
}

/** 校验待写入系统钥匙串的 API Key 原文（校验通过后绝不落盘或保留在前端状态中） */
export function validateApiKeyInput(rawKey: string): string | null {
  if (typeof rawKey !== 'string') {
    return 'API Key 必须为文本字符串';
  }
  if (rawKey.trim().length === 0) {
    return 'API Key 不能为空或仅包含空白字符';
  }
  if (hasControlCharacters(rawKey)) {
    return 'API Key 不能包含控制字符或换行符';
  }
  return null;
}

/** 校验 AI 非敏感配置字段 */
export function validateAiSettings(
  input: PersistedAiSettings,
): ValidationResult<AiSettingsField> {
  const errors: AiValidationErrors = {};

  const baseUrlError = validateBaseUrl(input.baseUrl);
  if (baseUrlError !== null) {
    errors.baseUrl = baseUrlError;
  }

  const modelError = validateModel(input.model);
  if (modelError !== null) {
    errors.model = modelError;
  }

  const promptError = validateSystemPrompt(input.systemPrompt);
  if (promptError !== null) {
    errors.systemPrompt = promptError;
  }

  const budgetError = validateCharBudget(input.charBudget);
  if (budgetError !== null) {
    errors.charBudget = budgetError;
  }

  if (typeof input.includeRecentTitles !== 'boolean') {
    errors.includeRecentTitles = '近期提交标题开关必须为布尔值';
  }

  const limitError = validateRecentTitleLimit(input.recentTitleLimit);
  if (limitError !== null) {
    errors.recentTitleLimit = limitError;
  }

  return {
    valid: Object.keys(errors).length === 0,
    errors,
  };
}

/** 对完整持久化配置（general 与 ai 全部字段）执行统一重验（10D P0-01） */
export function validatePersistedSettingsPayload(
  payload: PersistedSettingsPayload,
): {
  valid: boolean;
  generalErrors: GeneralValidationErrors;
  aiErrors: AiValidationErrors;
} {
  const generalValidation = validateGeneralSettings(payload.general);
  const aiValidation = validateAiSettings(payload.ai);
  return {
    valid: generalValidation.valid && aiValidation.valid,
    generalErrors: generalValidation.errors,
    aiErrors: aiValidation.errors,
  };
}

/** 仅按白名单提取非敏感字段，构造可安全持久化的设置载荷（彻底剥离任何未知或密钥字段） */
export function toPersistedSettingsPayload(
  general: GeneralSettingsState,
  ai: PersistedAiSettings,
): PersistedSettingsPayload {
  return {
    version: SETTINGS_SCHEMA_VERSION,
    general: {
      gitPath: general.gitPath.trim(),
      externalEditor: general.externalEditor.trim(),
      externalDiffTool: general.externalDiffTool.trim(),
    },
    ai: {
      baseUrl: ai.baseUrl.trim(),
      model: ai.model.trim(),
      systemPrompt: ai.systemPrompt,
      charBudget: ai.charBudget,
      includeRecentTitles: Boolean(ai.includeRecentTitles),
      recentTitleLimit: ai.recentTitleLimit,
    },
  };
}

/** 序列化持久化载荷（序列化前再次执行白名单投影，确保零敏感字段落盘） */
export function serializePersistedSettings(payload: PersistedSettingsPayload): string {
  const sanitized = toPersistedSettingsPayload(payload.general, payload.ai);
  return JSON.stringify(sanitized);
}

function isPlainRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

const ALLOWED_ROOT_KEYS: ReadonlySet<string> = new Set<string>([
  'version',
  'general',
  'ai',
]);

const ALLOWED_GENERAL_KEYS: ReadonlySet<string> = new Set<string>([
  'gitPath',
  'externalEditor',
  'externalDiffTool',
]);

const ALLOWED_AI_KEYS: ReadonlySet<string> = new Set<string>([
  'baseUrl',
  'model',
  'systemPrompt',
  'charBudget',
  'includeRecentTitles',
  'recentTitleLimit',
]);

function hasUnknownKeys(
  record: Record<string, unknown>,
  allowed: ReadonlySet<string>,
): boolean {
  for (const key of Object.keys(record)) {
    if (!allowed.has(key)) {
      return true;
    }
  }
  return false;
}

interface ParsedSettingsAuditResult {
  payload: PersistedSettingsPayload;
  sanitized: boolean;
  storageMissing: boolean;
  jsonCorrupted: boolean;
  baseUrlSanitized: boolean;
}

/**
 * 解析持久化 JSON 并标记是否触发脏数据净化与端点回落审计（R2-NEW-P0-01）：
 * 若存在损坏结构、未知/敏感字段或任何未通过当前安全校验的字段（如含 query/fragment/userinfo/非回环 http 的 baseUrl），
 * 均回退至安全默认值并记录精确审计标记，供 load() 尽力回写净化结果并阻断未经确认的默认端点同步。
 */
function parsePersistedSettingsWithAudit(raw: string | null): ParsedSettingsAuditResult {
  const defaults = toPersistedSettingsPayload(
    DEFAULT_GENERAL_SETTINGS,
    DEFAULT_AI_SETTINGS,
  );
  if (raw === null) {
    return {
      payload: defaults,
      sanitized: false,
      storageMissing: true,
      jsonCorrupted: false,
      baseUrlSanitized: false,
    };
  }
  if (typeof raw !== 'string' || raw.trim().length === 0) {
    return {
      payload: defaults,
      sanitized: true,
      storageMissing: false,
      jsonCorrupted: true,
      baseUrlSanitized: true,
    };
  }

  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return {
      payload: defaults,
      sanitized: true,
      storageMissing: false,
      jsonCorrupted: true,
      baseUrlSanitized: true,
    };
  }

  if (!isPlainRecord(parsed)) {
    return {
      payload: defaults,
      sanitized: true,
      storageMissing: false,
      jsonCorrupted: true,
      baseUrlSanitized: true,
    };
  }

  let sanitized =
    parsed.version !== SETTINGS_SCHEMA_VERSION ||
    hasUnknownKeys(parsed, ALLOWED_ROOT_KEYS);
  let jsonCorrupted = false;

  const rawGeneral = isPlainRecord(parsed.general) ? parsed.general : null;
  if (rawGeneral === null) {
    sanitized = true;
  } else if (hasUnknownKeys(rawGeneral, ALLOWED_GENERAL_KEYS)) {
    sanitized = true;
  }

  const rawAi = isPlainRecord(parsed.ai) ? parsed.ai : null;
  if (rawAi === null) {
    sanitized = true;
    jsonCorrupted = true;
  } else if (hasUnknownKeys(rawAi, ALLOWED_AI_KEYS)) {
    sanitized = true;
  }

  let gitPath = defaults.general.gitPath;
  if (
    rawGeneral !== null &&
    typeof rawGeneral.gitPath === 'string' &&
    validateGitPath(rawGeneral.gitPath) === null
  ) {
    gitPath = rawGeneral.gitPath.trim();
  } else {
    sanitized = true;
  }

  let externalEditor = defaults.general.externalEditor;
  if (
    rawGeneral !== null &&
    typeof rawGeneral.externalEditor === 'string' &&
    validateExternalToolPath(rawGeneral.externalEditor, '外部编辑器路径') === null
  ) {
    externalEditor = rawGeneral.externalEditor.trim();
  } else {
    sanitized = true;
  }

  let externalDiffTool = defaults.general.externalDiffTool;
  if (
    rawGeneral !== null &&
    typeof rawGeneral.externalDiffTool === 'string' &&
    validateExternalToolPath(rawGeneral.externalDiffTool, '外部 Diff 工具路径') === null
  ) {
    externalDiffTool = rawGeneral.externalDiffTool.trim();
  } else {
    sanitized = true;
  }

  let baseUrl = defaults.ai.baseUrl;
  let baseUrlSanitized = false;
  if (
    rawAi !== null &&
    typeof rawAi.baseUrl === 'string' &&
    validateBaseUrl(rawAi.baseUrl) === null
  ) {
    baseUrl = rawAi.baseUrl.trim();
  } else {
    sanitized = true;
    baseUrlSanitized = true;
  }

  let model = defaults.ai.model;
  if (
    rawAi !== null &&
    typeof rawAi.model === 'string' &&
    validateModel(rawAi.model) === null
  ) {
    model = rawAi.model.trim();
  } else {
    sanitized = true;
  }

  let systemPrompt = defaults.ai.systemPrompt;
  if (
    rawAi !== null &&
    typeof rawAi.systemPrompt === 'string' &&
    validateSystemPrompt(rawAi.systemPrompt) === null
  ) {
    systemPrompt = rawAi.systemPrompt;
  } else {
    sanitized = true;
  }

  let charBudget = defaults.ai.charBudget;
  if (
    rawAi !== null &&
    typeof rawAi.charBudget === 'number' &&
    validateCharBudget(rawAi.charBudget) === null
  ) {
    charBudget = rawAi.charBudget;
  } else {
    sanitized = true;
  }

  let includeRecentTitles = defaults.ai.includeRecentTitles;
  if (rawAi !== null && typeof rawAi.includeRecentTitles === 'boolean') {
    includeRecentTitles = rawAi.includeRecentTitles;
  } else {
    sanitized = true;
  }

  let recentTitleLimit = defaults.ai.recentTitleLimit;
  if (
    rawAi !== null &&
    typeof rawAi.recentTitleLimit === 'number' &&
    validateRecentTitleLimit(rawAi.recentTitleLimit) === null
  ) {
    recentTitleLimit = rawAi.recentTitleLimit;
  } else {
    sanitized = true;
  }

  return {
    payload: {
      version: SETTINGS_SCHEMA_VERSION,
      general: {
        gitPath,
        externalEditor,
        externalDiffTool,
      },
      ai: {
        baseUrl,
        model,
        systemPrompt,
        charBudget,
        includeRecentTitles,
        recentTitleLimit,
      },
    },
    sanitized,
    storageMissing: false,
    jsonCorrupted,
    baseUrlSanitized,
  };
}

/** 安全解析并逐项校验持久化 JSON；对损坏、缺失或非法字段回退默认值，并彻底丢弃任意未知/敏感键 */
export function parsePersistedSettingsPayload(raw: string | null): PersistedSettingsPayload {
  return parsePersistedSettingsWithAudit(raw).payload;
}

const KV_SECRET_KEY_PATTERN =
  'access_token|accesstoken|refresh_token|refreshtoken|client_secret|clientsecret|api_key|apikey|authorization|password|passwd|secret|token|key';

const ESCAPED_QUOTED_KV_SECRET_RE = new RegExp(
  `((?:\\\\"|"|')?(?:${KV_SECRET_KEY_PATTERN})(?:\\\\"|"|')?[ \\t]*[:=][ \\t]*)\\\\"(?:[^\\\\"\\r\\n]|\\\\.)*\\\\"`,
  'gi',
);

const QUOTED_KV_SECRET_RE = new RegExp(
  `((?:\\b|["'])(?:${KV_SECRET_KEY_PATTERN})["']?[ \\t]*[:=][ \\t]*)(["'])(?:(?!\\2)[^\\r\\n\\\\]|\\\\.)*\\2`,
  'gi',
);

const UNQUOTED_KV_SECRET_RE = new RegExp(
  `(\\b(?:${KV_SECRET_KEY_PATTERN})[ \\t]*[:=][ \\t]*)(?:\\[REDACTED\\]|(?:(?:Bearer|Basic)[ \\t]+)?[^\\s&;,}\\])"']+)`,
  'gi',
);

const URL_USERINFO_RE = /([a-zA-Z][a-zA-Z0-9+.-]*:\/\/)([^\s/@"'<>?#]+)@/g;
const AUTH_SCHEME_RE = /\b(Bearer|Basic)([ \t]+)([^\s"',;]+)/gi;
const KNOWN_TOKEN_PREFIX_RE =
  /\b(?:sk-[A-Za-z0-9_-]{4,}|(?:github_pat_|ghp_|gho_|ghu_|ghs_|ghr_|glpat-|xox[bpoas]-)[A-Za-z0-9_-]{6,})/g;

/** 擦除异常信息中可能意外回显的明文密钥与常见敏感凭据模式（sk- / Bearer / Basic / password / token / key= / URL 凭据） */
export function redactSecretFromMessage(
  message: string,
  secretsToScrub: readonly string[] = [],
): string {
  let scrubbed = message;
  for (const candidate of secretsToScrub) {
    if (candidate.length > 0) {
      scrubbed = scrubbed.split(candidate).join('[REDACTED]');
    }
    const trimmed = candidate.trim();
    if (trimmed.length > 0 && trimmed !== candidate) {
      scrubbed = scrubbed.split(trimmed).join('[REDACTED]');
    }
  }

  scrubbed = scrubbed.replace(
    URL_USERINFO_RE,
    (_match, scheme: string, userinfo: string) =>
      userinfo.includes(':') ? `${scheme}***:***@` : `${scheme}***@`,
  );
  scrubbed = scrubbed.replace(
    AUTH_SCHEME_RE,
    (_match, scheme: string, space: string) => `${scheme}${space}[REDACTED]`,
  );
  scrubbed = scrubbed.replace(ESCAPED_QUOTED_KV_SECRET_RE, '$1\\"[REDACTED]\\"');
  scrubbed = scrubbed.replace(QUOTED_KV_SECRET_RE, '$1$2[REDACTED]$2');
  scrubbed = scrubbed.replace(UNQUOTED_KV_SECRET_RE, '$1[REDACTED]');
  scrubbed = scrubbed.replace(KNOWN_TOKEN_PREFIX_RE, '[REDACTED]');

  return scrubbed;
}

type SecretOperationKind = 'save' | 'clear' | 'check';

/** 受控凭据错误分类结果（绝不透传底层原始异常正文） */
export interface SecretErrorClassification {
  code: CommandErrorCode;
  message: string;
}

const SECRET_ERROR_MESSAGES: Readonly<
  Record<
    | 'NotImplemented'
    | 'AuthFailed'
    | 'InvalidInput'
    | 'Cancelled'
    | 'IoError'
    | 'SerializationError'
    | 'Internal',
    Readonly<Record<SecretOperationKind, string>>
  >
> = {
  NotImplemented: {
    save: '当前环境尚未接入系统凭据库，无法保存 API Key（NotImplemented）',
    clear: '当前环境尚未接入系统凭据库，无法清除 API Key（NotImplemented）',
    check: '当前环境尚未接入系统凭据库，无法查询 API Key 配置状态（NotImplemented）',
  },
  AuthFailed: {
    save: '系统凭据库访问被拒绝或已锁定，无法保存 API Key',
    clear: '系统凭据库访问被拒绝或已锁定，无法清除 API Key',
    check: '系统凭据库访问被拒绝或已锁定，无法查询 API Key 配置状态',
  },
  InvalidInput: {
    save: '凭据参数校验未通过，无法保存 API Key',
    clear: '凭据参数无效，无法清除 API Key',
    check: '凭据参数无效，无法查询 API Key 配置状态',
  },
  Cancelled: {
    save: '已取消保存 API Key',
    clear: '已取消清除 API Key',
    check: '已取消查询 API Key 配置状态',
  },
  IoError: {
    save: '系统凭据库通信失败或暂时不可用，无法保存 API Key，请稍后重试',
    clear: '系统凭据库通信失败或暂时不可用，无法清除 API Key，请稍后重试',
    check: '系统凭据库通信失败或暂时不可用，无法查询 API Key 配置状态，请稍后重试',
  },
  SerializationError: {
    save: '系统凭据库响应格式异常，无法确认保存 API Key',
    clear: '系统凭据库响应格式异常，无法确认清除 API Key',
    check: '系统凭据状态响应格式异常（缺少有效布尔 configured 字段），已按未配置阻断',
  },
  Internal: {
    save: '保存 API Key 到系统凭据库失败（原始异常详情已脱敏隐藏）',
    clear: '从系统凭据库清除 API Key 失败（原始异常详情已脱敏隐藏）',
    check: '查询系统凭据库 API Key 配置状态失败（原始异常详情已脱敏隐藏）',
  },
};

function extractRawErrorTextForClassification(err: unknown): string {
  if (err instanceof Error) {
    return `${err.name} ${err.message}`;
  }
  if (typeof err === 'string') {
    return err;
  }
  if (isPlainRecord(err)) {
    const name = typeof err.name === 'string' ? err.name : '';
    const msg = typeof err.message === 'string' ? err.message : '';
    return `${name} ${msg}`;
  }
  return '';
}

/**
 * 将凭据适配器抛出的任意异常映射为固定受控错误分类：
 * 仅用于内部判别错误码，绝不将原始异常中的任何文本或敏感内容回显到 Store 或 UI。
 */
export function classifySecretAdapterError(
  err: unknown,
  action: SecretOperationKind,
): SecretErrorClassification {
  let code: CommandErrorCode | null = null;

  if (isCommandError(err)) {
    code = err.code;
  } else if (isPlainRecord(err) && typeof err.code === 'string') {
    if (
      err.code === 'NotImplemented' ||
      err.code === 'AuthFailed' ||
      err.code === 'InvalidInput' ||
      err.code === 'Cancelled' ||
      err.code === 'IoError' ||
      err.code === 'SerializationError' ||
      err.code === 'Internal'
    ) {
      code = err.code;
    }
  }

  if (code === null) {
    const raw = extractRawErrorTextForClassification(err);
    if (/not\s*implemented|unsupported|unavailable|未接入|不可用/i.test(raw)) {
      code = 'NotImplemented';
    } else if (/denied|permission|locked|unauthori[sz]ed|auth|拒绝|锁定|权限/i.test(raw)) {
      code = 'AuthFailed';
    } else if (/cancel/i.test(raw)) {
      code = 'Cancelled';
    } else if (/invalid|empty|control/i.test(raw)) {
      code = 'InvalidInput';
    } else if (/io|timeout|timed\s*out|ipc|daemon|keychain\s*service|bus/i.test(raw)) {
      code = 'IoError';
    } else {
      code = 'Internal';
    }
  }

  const bucket =
    code === 'NotImplemented' ||
    code === 'AuthFailed' ||
    code === 'InvalidInput' ||
    code === 'Cancelled' ||
    code === 'IoError' ||
    code === 'SerializationError'
      ? code
      : 'Internal';

  return {
    code,
    message: SECRET_ERROR_MESSAGES[bucket][action],
  };
}

function formatUnknownError(
  err: unknown,
  fallback: string,
  secretsToScrub: readonly string[] = [],
): string {
  let rawMessage = fallback;
  if (err instanceof Error && err.message.trim().length > 0) {
    rawMessage = err.message;
  } else if (typeof err === 'string' && err.trim().length > 0) {
    rawMessage = err;
  } else if (
    isPlainRecord(err) &&
    typeof err.message === 'string' &&
    err.message.trim().length > 0
  ) {
    rawMessage = err.message;
  }
  return redactSecretFromMessage(rawMessage, secretsToScrub);
}

/** 创建基于 Map 的内存存储适配器 */
export function createMemoryStorageAdapter(
  initial?: Record<string, string>,
): MemoryStorageAdapter {
  const store = new Map<string, string>();
  if (initial !== undefined) {
    for (const [key, value] of Object.entries(initial)) {
      store.set(key, value);
    }
  }

  return {
    getItem(key: string): string | null {
      return store.has(key) ? (store.get(key) ?? null) : null;
    },
    setItem(key: string, value: string): void {
      store.set(key, value);
    },
    removeItem(key: string): void {
      store.delete(key);
    },
    snapshot(): Record<string, string> {
      const result: Record<string, string> = {};
      for (const [key, value] of store.entries()) {
        result[key] = value;
      }
      return result;
    },
  };
}

type BrowserStorageResolution =
  | { kind: 'available'; storage: Storage }
  | { kind: 'absent' }
  | { kind: 'blocked'; error: unknown };

function resolveBrowserLocalStorage(): BrowserStorageResolution {
  if (typeof globalThis === 'undefined') {
    return { kind: 'absent' };
  }
  try {
    const candidate: unknown = Reflect.get(globalThis, 'localStorage');
    if (
      candidate !== null &&
      typeof candidate === 'object' &&
      typeof Reflect.get(candidate, 'getItem') === 'function' &&
      typeof Reflect.get(candidate, 'setItem') === 'function'
    ) {
      return { kind: 'available', storage: candidate as Storage };
    }
    return { kind: 'absent' };
  } catch (err) {
    if (typeof window !== 'undefined') {
      return { kind: 'blocked', error: err };
    }
    return { kind: 'absent' };
  }
}

function buildStoragePersistenceError(
  err: unknown,
  action: 'read' | 'write' | 'remove',
): Error {
  const errName =
    err instanceof Error
      ? err.name
      : isPlainRecord(err) && typeof err.name === 'string'
        ? err.name
        : '';
  const detail = formatUnknownError(err, errName || '未知本地存储错误');
  const isQuotaError =
    errName === 'QuotaExceededError' || /quota/i.test(detail);

  if (action === 'write') {
    if (isQuotaError) {
      return new Error(
        '无法持久化保存配置：本地存储空间已满（QuotaExceededError），草稿已保留但尚未写入磁盘',
      );
    }
    return new Error(
      `无法持久化保存配置：本地存储写入失败（${detail}），草稿已保留但尚未写入磁盘`,
    );
  }
  if (action === 'read') {
    return new Error(`无法读取本地存储配置（${detail}）`);
  }
  return new Error(`无法清理本地存储配置（${detail}）`);
}

/**
 * 创建默认持久化适配器：
 * - 当浏览器 localStorage 存在时直接读写，任何写入/配额异常（如 QuotaExceededError）均如实上抛，绝不静默吞错误报成功；
 * - 仅在无浏览器 DOM（如 Node 无头环境）下使用内存 Map。
 */
export function createDefaultStorageAdapter(): StorageAdapter {
  const fallback = createMemoryStorageAdapter();

  return {
    getItem(key: string): string | null {
      const resolved = resolveBrowserLocalStorage();
      if (resolved.kind === 'available') {
        try {
          return resolved.storage.getItem(key);
        } catch (err) {
          throw buildStoragePersistenceError(err, 'read');
        }
      }
      if (resolved.kind === 'blocked') {
        throw buildStoragePersistenceError(resolved.error, 'read');
      }
      return fallback.getItem(key);
    },
    setItem(key: string, value: string): void {
      const resolved = resolveBrowserLocalStorage();
      if (resolved.kind === 'available') {
        try {
          resolved.storage.setItem(key, value);
          return;
        } catch (err) {
          throw buildStoragePersistenceError(err, 'write');
        }
      }
      if (resolved.kind === 'blocked') {
        throw buildStoragePersistenceError(resolved.error, 'write');
      }
      fallback.setItem(key, value);
    },
    removeItem(key: string): void {
      const resolved = resolveBrowserLocalStorage();
      if (resolved.kind === 'available') {
        try {
          resolved.storage.removeItem(key);
          return;
        } catch (err) {
          throw buildStoragePersistenceError(err, 'remove');
        }
      }
      if (resolved.kind === 'blocked') {
        throw buildStoragePersistenceError(resolved.error, 'remove');
      }
      fallback.removeItem(key);
    },
  };
}

/**
 * 创建正式生产系统凭据 IPC 适配器（10E P0-04 / 10I P0-07 / R2-NEW-P0-01 / R2-NEW-P1-01 / R2-NEW-P2-02）：
 * - 经冻结 IPC_COMMANDS.ACTION_DISPATCH 路由对接后端钥匙串命令（ai.secret.set / ai.secret.clear / ai.secret.status）；
 * - `ai.secret.status` 走后端零密钥读取非敏感元数据契约并严格校验布尔 `configured`，同步记录 `confirmedConfigVersion` 与 `boundEndpointFingerprint`；
 * - 绝不提供读取明文密钥的接口，全部异常归一化为脱敏 SecretAdapterError。
 */
export function createIpcSecretAdapter(): SecretAdapter {
  let lastConfirmedConfigVersion: number | null = null;
  let lastSecretMetadata: SecretMetadataSnapshot | null = null;

  return {
    async setApiKey(
      account: string,
      apiKey: string,
      options?: SecretSetOptions,
    ): Promise<void> {
      const normalizedAccount = normalizeKeychainAccount(account);
      const validationErr = validateApiKeyInput(apiKey);
      if (validationErr !== null) {
        throw new SecretAdapterError('InvalidInput', validationErr, {
          retryable: false,
          details: {
            action: 'setApiKey',
            service: KEYCHAIN_SERVICE_ID,
            account: normalizedAccount,
          },
        });
      }
      const trimmedBaseUrl =
        typeof options?.baseUrl === 'string' && validateBaseUrl(options.baseUrl) === null
          ? options.baseUrl.trim()
          : undefined;
      const payload: { apiKey: string; baseUrl?: string } = {
        apiKey: apiKey.trim(),
        ...(trimmedBaseUrl !== undefined ? { baseUrl: trimmedBaseUrl } : {}),
      };
      try {
        await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
          actionId: `ai.secret.set:${JSON.stringify(payload)}`,
          repoId: null,
        });
        const boundFingerprint =
          trimmedBaseUrl !== undefined
            ? normalizeAiEndpointFingerprint(trimmedBaseUrl)
            : null;
        const nextHasBound = boundFingerprint !== null;
        lastSecretMetadata = {
          configured: true,
          confirmedConfigVersion: lastConfirmedConfigVersion,
          activeConfigVersion: lastSecretMetadata?.activeConfigVersion ?? null,
          boundEndpointFingerprint: boundFingerprint,
          hasBoundEndpoint: nextHasBound,
          endpointBindingRequired: !nextHasBound,
        };
      } catch (err) {
        const normalized = normalizeCommandError(err);
        const classified = classifySecretAdapterError(normalized, 'save');
        // R2-NEW-P0-01：后端凭据更新任一步失败均 fail-closed 失效磁盘与内存旧绑定，前端同步清除缓存绑定状态
        lastSecretMetadata = {
          configured: false,
          confirmedConfigVersion: lastConfirmedConfigVersion,
          activeConfigVersion: lastSecretMetadata?.activeConfigVersion ?? null,
          boundEndpointFingerprint: null,
          hasBoundEndpoint: false,
          endpointBindingRequired: false,
        };
        throw new SecretAdapterError(classified.code, classified.message, {
          retryable: normalized.retryable,
          details: {
            action: 'setApiKey',
            service: KEYCHAIN_SERVICE_ID,
            account: normalizedAccount,
          },
        });
      }
    },

    async clearApiKey(account: string): Promise<void> {
      const normalizedAccount = normalizeKeychainAccount(account);
      try {
        await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
          actionId: 'ai.secret.clear',
          repoId: null,
        });
        lastSecretMetadata = {
          configured: false,
          confirmedConfigVersion: lastConfirmedConfigVersion,
          activeConfigVersion: lastSecretMetadata?.activeConfigVersion ?? null,
          boundEndpointFingerprint: null,
          hasBoundEndpoint: false,
          endpointBindingRequired: false,
        };
      } catch (err) {
        const normalized = normalizeCommandError(err);
        const classified = classifySecretAdapterError(normalized, 'clear');
        throw new SecretAdapterError(classified.code, classified.message, {
          retryable: normalized.retryable,
          details: {
            action: 'clearApiKey',
            service: KEYCHAIN_SERVICE_ID,
            account: normalizedAccount,
          },
        });
      }
    },

    async hasApiKey(account: string): Promise<boolean> {
      const normalizedAccount = normalizeKeychainAccount(account);
      const probe = await invokeAiSecretStatus();
      lastConfirmedConfigVersion = probe.confirmedConfigVersion;
      lastSecretMetadata = {
        configured: probe.configured,
        confirmedConfigVersion: probe.confirmedConfigVersion,
        activeConfigVersion: probe.activeConfigVersion,
        boundEndpointFingerprint: probe.boundEndpointFingerprint,
        hasBoundEndpoint: probe.hasBoundEndpoint,
        endpointBindingRequired: probe.endpointBindingRequired,
      };
      if (probe.error === null) {
        return probe.configured;
      }
      const classified = classifySecretAdapterError(probe.error, 'check');
      throw new SecretAdapterError(classified.code, classified.message, {
        retryable: probe.error.retryable,
        details: {
          action: 'hasApiKey',
          service: KEYCHAIN_SERVICE_ID,
          account: normalizedAccount,
          ...(probe.confirmedConfigVersion !== null
            ? { confirmedConfigVersion: probe.confirmedConfigVersion }
            : {}),
          ...(probe.activeConfigVersion !== null
            ? { activeConfigVersion: probe.activeConfigVersion }
            : {}),
          ...(probe.boundEndpointFingerprint !== null
            ? { boundEndpointFingerprint: probe.boundEndpointFingerprint }
            : {}),
          hasBoundEndpoint: probe.hasBoundEndpoint,
          endpointBindingRequired: probe.endpointBindingRequired,
        },
      });
    },

    getLastConfirmedConfigVersion(): number | null {
      return lastConfirmedConfigVersion;
    },

    getLastSecretMetadata(): SecretMetadataSnapshot | null {
      return lastSecretMetadata ? { ...lastSecretMetadata } : null;
    },
  };
}

/**
 * 创建不可用系统凭据适配器（保留导出兼容既有测试）：
 * 对 setApiKey / clearApiKey / hasApiKey 一律显式抛出 NotImplemented 错误，
 * 严禁在未落盘至系统钥匙串时伪造保存成功或返回 configured=true。
 */
export function createUnavailableSecretAdapter(): SecretAdapter {
  return {
    setApiKey(account: string, _apiKey: string): never {
      throw new SecretAdapterError(
        'NotImplemented',
        SECRET_ERROR_MESSAGES.NotImplemented.save,
        {
          retryable: false,
          details: {
            action: 'setApiKey',
            service: KEYCHAIN_SERVICE_ID,
            account: normalizeKeychainAccount(account),
          },
        },
      );
    },
    clearApiKey(account: string): never {
      throw new SecretAdapterError(
        'NotImplemented',
        SECRET_ERROR_MESSAGES.NotImplemented.clear,
        {
          retryable: false,
          details: {
            action: 'clearApiKey',
            service: KEYCHAIN_SERVICE_ID,
            account: normalizeKeychainAccount(account),
          },
        },
      );
    },
    hasApiKey(account: string): never {
      throw new SecretAdapterError(
        'NotImplemented',
        SECRET_ERROR_MESSAGES.NotImplemented.check,
        {
          retryable: false,
          details: {
            action: 'hasApiKey',
            service: KEYCHAIN_SERVICE_ID,
            account: normalizeKeychainAccount(account),
          },
        },
      );
    },
  };
}

/** 生产默认系统凭据适配器（经 IPC_COMMANDS.ACTION_DISPATCH 对接系统钥匙串，非 Tauri 预览自动显式报告 NotImplemented） */
export const defaultSecretAdapter: SecretAdapter = createIpcSecretAdapter();

/** 创建基于 Svelte 5 Runes 的 General 与 AI 设置 Store 实例 */
export function createSettingsStore(options: CreateSettingsStoreOptions = {}) {
  const storage: StorageAdapter = options.storage ?? createDefaultStorageAdapter();
  const secrets: SecretAdapter = options.secrets ?? defaultSecretAdapter;
  const storageKey =
    typeof options.storageKey === 'string' && options.storageKey.trim().length > 0
      ? options.storageKey.trim()
      : DEFAULT_SETTINGS_STORAGE_KEY;
  const keychainAccount = normalizeKeychainAccount(options.keychainAccount);

  let general = $state<GeneralSettingsState>({ ...DEFAULT_GENERAL_SETTINGS });
  let ai = $state<AiSettingsState>({ ...DEFAULT_AI_SETTINGS });
  let generalErrors = $state<GeneralValidationErrors>({});
  let aiErrors = $state<AiValidationErrors>({});
  let apiKeyError = $state<string | null>(null);
  let apiKeyErrorCode = $state<CommandErrorCode | null>(null);
  let storageError = $state<string | null>(null);
  let isLoaded = $state<boolean>(false);
  let isBusy = $state<boolean>(false);
  let inFlightKeyOps = $state<number>(0);
  let lastSavedSection = $state<SettingsSavedSection | null>(null);
  let lastSavedAt = $state<number | null>(null);
  let aiSaveRevision = $state<number>(0);
  let confirmedConfigVersion = $state<number>(0);
  let activeConfigVersion = $state<number | null>(null);
  let hasConfirmedConfigVersionProbe = $state<boolean>(false);
  let hasSecretMetadataProbe = $state<boolean>(false);
  let endpointConfirmationRequired = $state<boolean>(false);
  let recoveryBlocked = $state<boolean>(false);
  let recoveryBlockReason = $state<string | null>(null);
  let recoveryBlockCode = $state<SettingsRecoveryBlockReasonCode | null>(null);
  let boundEndpointFingerprint = $state<string | null>(null);
  let hasBoundEndpoint = $state<boolean>(false);
  let endpointBindingRequiredMeta = $state<boolean>(false);

  // 凭据变更序号与共享单调代际计数器：保存/清除在启动与完成时均递增代际，彻底阻断正向与反向竞态
  let secretMutationSeq = 0;
  let secretGeneration = 0;
  let refreshStatusSeq = 0;

  const generalView = $derived<Readonly<GeneralSettingsState>>(
    Object.freeze({
      gitPath: general.gitPath,
      externalEditor: general.externalEditor,
      externalDiffTool: general.externalDiffTool,
    }),
  );
  const aiView = $derived<Readonly<AiSettingsState>>(
    Object.freeze({
      baseUrl: ai.baseUrl,
      model: ai.model,
      systemPrompt: ai.systemPrompt,
      charBudget: ai.charBudget,
      includeRecentTitles: ai.includeRecentTitles,
      recentTitleLimit: ai.recentTitleLimit,
      apiKeyConfigured: ai.apiKeyConfigured,
    }),
  );
  const generalErrorsView = $derived<Readonly<GeneralValidationErrors>>(
    Object.freeze({ ...generalErrors }),
  );
  const aiErrorsView = $derived<Readonly<AiValidationErrors>>(
    Object.freeze({ ...aiErrors }),
  );

  const isKeyOperationPending = $derived<boolean>(inFlightKeyOps > 0);
  const apiKeyUnavailable = $derived<boolean>(apiKeyErrorCode === 'NotImplemented');
  const hasGeneralErrors = $derived<boolean>(Object.keys(generalErrors).length > 0);
  const hasAiErrors = $derived<boolean>(Object.keys(aiErrors).length > 0);
  const endpointBindingMismatch = $derived.by<boolean>(() => {
    if (boundEndpointFingerprint === null) {
      return false;
    }
    const currentFingerprint = normalizeAiEndpointFingerprint(ai.baseUrl);
    return currentFingerprint === null || currentFingerprint !== boundEndpointFingerprint;
  });
  const endpointBindingRequired = $derived.by<boolean>(() => {
    if (!ai.apiKeyConfigured || !hasSecretMetadataProbe) {
      return false;
    }
    return (
      endpointBindingRequiredMeta ||
      !hasBoundEndpoint ||
      boundEndpointFingerprint === null
    );
  });

  /**
   * 统一安全落盘入口（10D P0-01）：
   * 写盘前对完整配置（general 与 ai 全部字段，含输入原文与投影归一化结果）执行重验，
   * 任一字段不合法立即拦截落盘并返回明确校验错误。
   */
  function persistSafePayload(
    nextGeneral: GeneralSettingsState,
    nextAi: PersistedAiSettings,
  ):
    | { ok: true; payload: PersistedSettingsPayload }
    | {
        ok: false;
        error: string;
        generalErrors?: GeneralValidationErrors;
        aiErrors?: AiValidationErrors;
      } {
    const rawGeneralValidation = validateGeneralSettings(nextGeneral);
    const rawAiValidation = validateAiSettings(nextAi);
    if (!rawGeneralValidation.valid || !rawAiValidation.valid) {
      const firstError =
        Object.values(rawGeneralValidation.errors)[0] ??
        Object.values(rawAiValidation.errors)[0] ??
        '配置存在未通过安全校验的字段，已阻止持久化写入';
      return {
        ok: false,
        error: firstError,
        generalErrors: rawGeneralValidation.errors,
        aiErrors: rawAiValidation.errors,
      };
    }

    const payload = toPersistedSettingsPayload(nextGeneral, nextAi);
    const fullValidation = validatePersistedSettingsPayload(payload);
    if (!fullValidation.valid) {
      const firstError =
        Object.values(fullValidation.generalErrors)[0] ??
        Object.values(fullValidation.aiErrors)[0] ??
        '规范化后的配置存在非法字段，已阻止持久化写入';
      return {
        ok: false,
        error: firstError,
        generalErrors: fullValidation.generalErrors,
        aiErrors: fullValidation.aiErrors,
      };
    }

    try {
      storage.setItem(storageKey, serializePersistedSettings(payload));
      storageError = null;
      return { ok: true, payload };
    } catch (err) {
      const message = formatUnknownError(err, '保存配置到本地存储失败');
      storageError = message;
      return { ok: false, error: message };
    }
  }

  /** 仅查询系统凭据库非敏感元数据配置态（零明文密钥读取，受单调代际防护，并同步记录 confirmedConfigVersion 与绑定端点指纹） */
  async function refreshApiKeyStatus(): Promise<boolean> {
    const observedGeneration = secretGeneration;
    const currentRefreshSeq = ++refreshStatusSeq;
    const supportsVersionProbe =
      typeof secrets.getLastConfirmedConfigVersion === 'function';
    const supportsMetadataProbe =
      typeof secrets.getLastSecretMetadata === 'function';
    try {
      const configured = Boolean(await secrets.hasApiKey(keychainAccount));
      const observedVersion = supportsVersionProbe
        ? (secrets.getLastConfirmedConfigVersion?.() ?? null)
        : null;
      const observedMetadata = supportsMetadataProbe
        ? (secrets.getLastSecretMetadata?.() ?? null)
        : null;
      if (supportsVersionProbe) {
        hasConfirmedConfigVersionProbe = true;
        if (observedVersion !== null && observedVersion > confirmedConfigVersion) {
          confirmedConfigVersion = observedVersion;
        }
      }
      if (
        observedGeneration === secretGeneration &&
        currentRefreshSeq === refreshStatusSeq &&
        inFlightKeyOps === 0
      ) {
        ai = {
          ...ai,
          apiKeyConfigured: configured,
        };
        if (observedMetadata !== null) {
          hasSecretMetadataProbe = true;
          boundEndpointFingerprint = observedMetadata.boundEndpointFingerprint;
          hasBoundEndpoint = observedMetadata.hasBoundEndpoint;
          activeConfigVersion = observedMetadata.activeConfigVersion ?? null;
          endpointBindingRequiredMeta =
            observedMetadata.endpointBindingRequired ??
            (observedMetadata.configured && !observedMetadata.hasBoundEndpoint);
        }
        apiKeyError = null;
        apiKeyErrorCode = null;
      }
      return ai.apiKeyConfigured;
    } catch (err) {
      const observedVersion =
        (supportsVersionProbe
          ? (secrets.getLastConfirmedConfigVersion?.() ?? null)
          : null) ?? extractConfirmedAiConfigVersion(err);
      const observedMetadata = supportsMetadataProbe
        ? (secrets.getLastSecretMetadata?.() ?? null)
        : null;
      if (supportsVersionProbe) {
        hasConfirmedConfigVersionProbe = true;
      }
      if (observedVersion !== null && observedVersion > confirmedConfigVersion) {
        confirmedConfigVersion = observedVersion;
      }
      if (
        observedGeneration === secretGeneration &&
        currentRefreshSeq === refreshStatusSeq &&
        inFlightKeyOps === 0
      ) {
        const classified = classifySecretAdapterError(err, 'check');
        if (
          classified.code === 'NotImplemented' ||
          classified.code === 'SerializationError'
        ) {
          ai = {
            ...ai,
            apiKeyConfigured: false,
          };
        }
        if (observedMetadata !== null) {
          hasSecretMetadataProbe = true;
          boundEndpointFingerprint = observedMetadata.boundEndpointFingerprint;
          hasBoundEndpoint = observedMetadata.hasBoundEndpoint;
          activeConfigVersion = observedMetadata.activeConfigVersion ?? null;
          endpointBindingRequiredMeta =
            observedMetadata.endpointBindingRequired ??
            (observedMetadata.configured && !observedMetadata.hasBoundEndpoint);
        }
        apiKeyError = classified.message;
        apiKeyErrorCode = classified.code;
      }
      return ai.apiKeyConfigured;
    }
  }

  /**
   * 加载持久化非敏感设置（含历史脏数据安全净化、R2-NEW-P0-01 恢复异常端点未确认阻断与零密钥读取元数据探测）：
   * - 当本地存储读取失败、JSON 损坏、原 Base URL 被校验拒绝回退默认端点、配置缺失但存在历史凭据元数据，
   *   或当前恢复端点与历史凭据绑定端点不一致时，强制置 `endpointConfirmationRequired = true` 与 `recoveryBlocked = true`；
   * - 仅在用户在设置中显式保存并重新确认端点（必要时重新保存凭据）后才解除阻断。
   */
  async function load(): Promise<SettingsLoadResult> {
    isBusy = true;
    let loadError: string | null = null;
    try {
      let raw: string | null = null;
      try {
        raw = storage.getItem(storageKey);
        storageError = null;
      } catch (err) {
        loadError = formatUnknownError(err, '读取本地设置失败');
        storageError = loadError;
      }

      const {
        payload: parsedRestored,
        sanitized,
        storageMissing,
        jsonCorrupted,
        baseUrlSanitized,
      } = parsePersistedSettingsWithAudit(raw);
      const restoredValidation = validatePersistedSettingsPayload(parsedRestored);
      const restored = restoredValidation.valid
        ? parsedRestored
        : toPersistedSettingsPayload(DEFAULT_GENERAL_SETTINGS, DEFAULT_AI_SETTINGS);
      const effectiveBaseUrlSanitized = baseUrlSanitized || !restoredValidation.valid;
      const shouldWriteBack = sanitized || !restoredValidation.valid;
      if (shouldWriteBack && loadError === null) {
        try {
          storage.setItem(storageKey, serializePersistedSettings(restored));
        } catch {
          // 历史脏数据写回净化失败时仍以内存中的安全默认值为准，绝不在 UI 回显脏 URL
        }
      }
      general = { ...restored.general };
      ai = {
        ...restored.ai,
        apiKeyConfigured: ai.apiKeyConfigured,
      };
      generalErrors = {};
      aiErrors = {};

      await refreshApiKeyStatus();

      const hasHistoricalCredentials =
        ai.apiKeyConfigured || hasBoundEndpoint || boundEndpointFingerprint !== null;
      const loadedEndpointFingerprint = normalizeAiEndpointFingerprint(restored.ai.baseUrl);
      const hasBoundEndpointMismatch =
        boundEndpointFingerprint !== null &&
        (loadedEndpointFingerprint === null ||
          loadedEndpointFingerprint !== boundEndpointFingerprint);

      let nextBlockCode: SettingsRecoveryBlockReasonCode | null = null;
      let nextBlockReason: string | null = null;

      if (loadError !== null) {
        nextBlockCode = 'storage_read_failed';
        nextBlockReason = `本地设置读取失败（${loadError}），为防止将私有凭据与代码上下文外发至未经确认的默认端点，已阻断自动同步与 AI 生成，请在设置中核对 Base URL 并显式保存确认。`;
      } else if (jsonCorrupted) {
        nextBlockCode = 'json_corrupted';
        nextBlockReason =
          '本地设置 JSON 已损坏或缺少 AI 配置段并已回退默认端点，为防止私有凭据外发至未经确认的默认端点，已阻断自动同步与 AI 生成，请在设置中核对 Base URL 并显式保存确认。';
      } else if (effectiveBaseUrlSanitized) {
        nextBlockCode = 'base_url_sanitized';
        nextBlockReason =
          '原有 AI Base URL 未通过安全校验并已净化回退至默认端点，为防止私有凭据外发至未经确认的默认端点，已阻断自动同步与 AI 生成，请在设置中重新输入有效 Base URL 并显式保存确认。';
      } else if (storageMissing && hasHistoricalCredentials) {
        nextBlockCode = 'missing_settings_with_credentials';
        nextBlockReason =
          '本地 AI 设置缺失但检测到历史凭据元数据，当前仅回退默认端点，为防止私有凭据外发至未经确认的默认端点，已阻断自动同步与 AI 生成，请在设置中核对 Base URL（必要时重新保存凭据）并显式保存确认。';
      } else if (hasBoundEndpointMismatch) {
        nextBlockCode = 'bound_endpoint_mismatch';
        nextBlockReason =
          '当前恢复的 AI Base URL 与历史凭据绑定的端点不一致，已阻断自动同步与 AI 生成，请在设置中核对端点并重新保存配置与凭据。';
      } else if (endpointBindingRequired) {
        nextBlockCode = 'unbound_endpoint_credential';
        nextBlockReason =
          '检测到已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点）。请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定。';
      }

      // 仅本地端点恢复异常时要求先保存 AI 配置确认 Base URL；旧未绑定凭据场景允许在核对当前 Base URL 后直接重新保存 API Key 建立绑定
      endpointConfirmationRequired =
        nextBlockCode !== null && nextBlockCode !== 'unbound_endpoint_credential';
      recoveryBlocked = nextBlockCode !== null;
      recoveryBlockCode = nextBlockCode;
      recoveryBlockReason = nextBlockReason;

      isLoaded = true;
      const ok = loadError === null && apiKeyError === null;
      return {
        ok,
        error: loadError ?? apiKeyError,
        endpointConfirmationRequired,
        recoveryBlocked,
        recoveryBlockReason,
        recoveryBlockCode,
      };
    } finally {
      isBusy = false;
    }
  }

  /** 校验并持久化 General 常规设置（仅写入非敏感字段） */
  function saveGeneral(
    next: GeneralSettingsState,
  ): SettingsSaveResult<GeneralSettingsField> {
    const validation = validateGeneralSettings(next);
    if (!validation.valid) {
      generalErrors = { ...validation.errors };
      return {
        ok: false,
        errors: { ...validation.errors },
        storageError: null,
      };
    }

    const persisted = persistSafePayload(next, ai);
    if (!persisted.ok) {
      if (persisted.generalErrors && Object.keys(persisted.generalErrors).length > 0) {
        generalErrors = { ...persisted.generalErrors };
      }
      if (persisted.aiErrors && Object.keys(persisted.aiErrors).length > 0) {
        aiErrors = { ...persisted.aiErrors };
      }
      return {
        ok: false,
        errors: persisted.generalErrors ? { ...persisted.generalErrors } : {},
        storageError: persisted.error,
      };
    }

    general = { ...persisted.payload.general };
    generalErrors = {};
    lastSavedSection = 'general';
    lastSavedAt = Date.now();
    return {
      ok: true,
      errors: {},
      storageError: null,
    };
  }

  /** 校验并持久化 AI 非敏感设置（严格剥离任何敏感字段，并保持实时 apiKeyConfigured 状态） */
  function saveAi(
    next: PersistedAiSettings,
  ): SettingsSaveResult<AiSettingsField> {
    const validation = validateAiSettings(next);
    if (!validation.valid) {
      aiErrors = { ...validation.errors };
      return {
        ok: false,
        errors: { ...validation.errors },
        storageError: null,
      };
    }

    const persisted = persistSafePayload(general, next);
    if (!persisted.ok) {
      if (persisted.aiErrors && Object.keys(persisted.aiErrors).length > 0) {
        aiErrors = { ...persisted.aiErrors };
      }
      if (persisted.generalErrors && Object.keys(persisted.generalErrors).length > 0) {
        generalErrors = { ...persisted.generalErrors };
      }
      return {
        ok: false,
        errors: persisted.aiErrors ? { ...persisted.aiErrors } : {},
        storageError: persisted.error,
      };
    }

    ai = {
      ...persisted.payload.ai,
      apiKeyConfigured: ai.apiKeyConfigured,
    };
    aiErrors = {};
    // 仅当用户在设置中显式保存并重新确认有效端点后，才解除端点未确认阻断；
    // 若系统凭据仍处于未绑定端点状态（R2-NEW-P0-01），继续保持未绑定阻断直至用户重新保存 API Key 建立绑定
    endpointConfirmationRequired = false;
    if (endpointBindingRequired) {
      recoveryBlocked = true;
      recoveryBlockCode = 'unbound_endpoint_credential';
      recoveryBlockReason =
        '检测到已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点）。请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定。';
    } else {
      recoveryBlocked = false;
      recoveryBlockCode = null;
      recoveryBlockReason = null;
    }
    aiSaveRevision += 1;
    lastSavedSection = 'ai';
    lastSavedAt = Date.now();
    return {
      ok: true,
      errors: {},
      storageError: null,
    };
  }

  /** 校验并将 API Key 写入系统凭据适配器；Store 内绝不保留明文密钥，异常统一受控脱敏 */
  async function saveApiKey(rawKey: string): Promise<ApiKeyActionResult> {
    const validationError = validateApiKeyInput(rawKey);
    if (validationError !== null) {
      apiKeyError = validationError;
      apiKeyErrorCode = 'InvalidInput';
      return {
        ok: false,
        configured: ai.apiKeyConfigured,
        error: validationError,
        code: 'InvalidInput',
      };
    }

    const myMutationSeq = ++secretMutationSeq;
    secretGeneration += 1;
    inFlightKeyOps += 1;
    apiKeyError = null;
    apiKeyErrorCode = null;
    // 端点尚未确认时严禁把默认端点绑定写入密钥元数据（R2-NEW-P0-01）；
    // 仅当本地端点已确认（或仅因旧凭据未绑定端点触发阻断）且当前 Base URL 合法时允许携带当前 Base URL 建立绑定
    const canBindCurrentEndpoint =
      !endpointConfirmationRequired &&
      (!recoveryBlocked || recoveryBlockCode === 'unbound_endpoint_credential') &&
      validateBaseUrl(ai.baseUrl) === null;
    const confirmedBaseUrl = canBindCurrentEndpoint ? ai.baseUrl.trim() : undefined;
    const supportsMetadataProbe = typeof secrets.getLastSecretMetadata === 'function';
    try {
      await secrets.setApiKey(
        keychainAccount,
        rawKey.trim(),
        confirmedBaseUrl !== undefined ? { baseUrl: confirmedBaseUrl } : undefined,
      );
      secretGeneration += 1;
      if (myMutationSeq === secretMutationSeq) {
        ai = {
          ...ai,
          apiKeyConfigured: true,
        };
        if (confirmedBaseUrl !== undefined) {
          const nextFingerprint = normalizeAiEndpointFingerprint(confirmedBaseUrl);
          boundEndpointFingerprint = nextFingerprint;
          hasBoundEndpoint = nextFingerprint !== null;
          endpointBindingRequiredMeta = !hasBoundEndpoint;
          if (hasBoundEndpoint && recoveryBlockCode === 'unbound_endpoint_credential') {
            recoveryBlocked = false;
            recoveryBlockCode = null;
            recoveryBlockReason = null;
          }
        } else if (supportsMetadataProbe) {
          boundEndpointFingerprint = null;
          hasBoundEndpoint = false;
          endpointBindingRequiredMeta = true;
        }
        apiKeyError = null;
        apiKeyErrorCode = null;
        lastSavedSection = 'apiKey';
        lastSavedAt = Date.now();
      }
      return {
        ok: true,
        configured: ai.apiKeyConfigured,
        error: null,
      };
    } catch (err) {
      secretGeneration += 1;
      const classified = classifySecretAdapterError(err, 'save');
      if (myMutationSeq === secretMutationSeq) {
        if (classified.code === 'NotImplemented') {
          ai = {
            ...ai,
            apiKeyConfigured: false,
          };
        } else if (supportsMetadataProbe) {
          // 同步后端 fail-closed 状态：凭据更新异常后失效旧绑定，防止陈旧前端状态误判已就绪
          const observedMeta = secrets.getLastSecretMetadata?.() ?? null;
          if (observedMeta !== null) {
            hasSecretMetadataProbe = true;
            ai = {
              ...ai,
              apiKeyConfigured: observedMeta.configured,
            };
            boundEndpointFingerprint = observedMeta.boundEndpointFingerprint;
            hasBoundEndpoint = observedMeta.hasBoundEndpoint;
            endpointBindingRequiredMeta =
              observedMeta.endpointBindingRequired ??
              (observedMeta.configured && !observedMeta.hasBoundEndpoint);
          } else {
            ai = {
              ...ai,
              apiKeyConfigured: false,
            };
            boundEndpointFingerprint = null;
            hasBoundEndpoint = false;
            endpointBindingRequiredMeta = false;
          }
        }
        apiKeyError = classified.message;
        apiKeyErrorCode = classified.code;
      }
      return {
        ok: false,
        configured: ai.apiKeyConfigured,
        error: classified.message,
        code: classified.code,
      };
    } finally {
      inFlightKeyOps = Math.max(0, inFlightKeyOps - 1);
    }
  }

  /** 从系统凭据适配器清除 API Key 并更新配置状态为未配置（异常统一受控脱敏） */
  async function clearApiKey(): Promise<ApiKeyActionResult> {
    const myMutationSeq = ++secretMutationSeq;
    secretGeneration += 1;
    inFlightKeyOps += 1;
    apiKeyError = null;
    apiKeyErrorCode = null;
    try {
      await secrets.clearApiKey(keychainAccount);
      secretGeneration += 1;
      if (myMutationSeq === secretMutationSeq) {
        ai = {
          ...ai,
          apiKeyConfigured: false,
        };
        boundEndpointFingerprint = null;
        hasBoundEndpoint = false;
        endpointBindingRequiredMeta = false;
        if (recoveryBlockCode === 'unbound_endpoint_credential') {
          recoveryBlocked = false;
          recoveryBlockCode = null;
          recoveryBlockReason = null;
        }
        apiKeyError = null;
        apiKeyErrorCode = null;
        lastSavedSection = 'apiKey';
        lastSavedAt = Date.now();
      }
      return {
        ok: true,
        configured: ai.apiKeyConfigured,
        error: null,
      };
    } catch (err) {
      secretGeneration += 1;
      const classified = classifySecretAdapterError(err, 'clear');
      if (myMutationSeq === secretMutationSeq) {
        if (classified.code === 'NotImplemented') {
          ai = {
            ...ai,
            apiKeyConfigured: false,
          };
        }
        apiKeyError = classified.message;
        apiKeyErrorCode = classified.code;
      }
      return {
        ok: false,
        configured: ai.apiKeyConfigured,
        error: classified.message,
        code: classified.code,
      };
    } finally {
      inFlightKeyOps = Math.max(0, inFlightKeyOps - 1);
    }
  }

  /** 恢复 General 与/或 AI 默认非敏感配置（不写入、不泄露也不静默篡改明文密钥） */
  function resetDefaults(
    scope: SettingsResetScope = 'all',
  ): SettingsSaveResult<GeneralSettingsField | AiSettingsField> {
    const nextGeneral: GeneralSettingsState =
      scope === 'ai' ? { ...general } : { ...DEFAULT_GENERAL_SETTINGS };
    const nextAiPersisted: PersistedAiSettings =
      scope === 'general'
        ? toPersistedSettingsPayload(general, ai).ai
        : toPersistedSettingsPayload(DEFAULT_GENERAL_SETTINGS, DEFAULT_AI_SETTINGS).ai;

    const persisted = persistSafePayload(nextGeneral, nextAiPersisted);
    if (!persisted.ok) {
      const combinedErrors: Partial<Record<GeneralSettingsField | AiSettingsField, string>> = {
        ...(persisted.generalErrors ?? {}),
        ...(persisted.aiErrors ?? {}),
      };
      if (persisted.generalErrors && Object.keys(persisted.generalErrors).length > 0) {
        generalErrors = { ...persisted.generalErrors };
      }
      if (persisted.aiErrors && Object.keys(persisted.aiErrors).length > 0) {
        aiErrors = { ...persisted.aiErrors };
      }
      return {
        ok: false,
        errors: combinedErrors,
        storageError: persisted.error,
      };
    }

    general = { ...persisted.payload.general };
    ai = {
      ...persisted.payload.ai,
      apiKeyConfigured: ai.apiKeyConfigured,
    };

    if (scope === 'all' || scope === 'general') {
      generalErrors = {};
    }
    if (scope === 'all' || scope === 'ai') {
      aiErrors = {};
    }

    lastSavedSection = 'reset';
    lastSavedAt = Date.now();
    return {
      ok: true,
      errors: {},
      storageError: null,
    };
  }

  /** 导出当前可安全持久化的纯数据快照（保证零密钥字段） */
  function getPersistedSnapshot(): PersistedSettingsPayload {
    return toPersistedSettingsPayload(general, ai);
  }

  /** 清除指定分区的校验错误提示 */
  function clearValidationErrors(
    scope: 'all' | 'general' | 'ai' | 'apiKey' = 'all',
  ): void {
    if (scope === 'all' || scope === 'general') {
      generalErrors = {};
    }
    if (scope === 'all' || scope === 'ai') {
      aiErrors = {};
    }
    if (scope === 'all' || scope === 'apiKey') {
      apiKeyError = null;
      apiKeyErrorCode = null;
    }
  }

  return {
    get general(): Readonly<GeneralSettingsState> {
      return generalView;
    },
    get ai(): Readonly<AiSettingsState> {
      return aiView;
    },
    get generalErrors(): Readonly<GeneralValidationErrors> {
      return generalErrorsView;
    },
    get aiErrors(): Readonly<AiValidationErrors> {
      return aiErrorsView;
    },
    get apiKeyError() {
      return apiKeyError;
    },
    get apiKeyErrorCode() {
      return apiKeyErrorCode;
    },
    get apiKeyUnavailable() {
      return apiKeyUnavailable;
    },
    get storageError() {
      return storageError;
    },
    get isLoaded() {
      return isLoaded;
    },
    get isBusy() {
      return isBusy;
    },
    get isKeyOperationPending() {
      return isKeyOperationPending;
    },
    get hasGeneralErrors() {
      return hasGeneralErrors;
    },
    get hasAiErrors() {
      return hasAiErrors;
    },
    get lastSavedSection() {
      return lastSavedSection;
    },
    get lastSavedAt() {
      return lastSavedAt;
    },
    get aiSaveRevision() {
      return aiSaveRevision;
    },
    get confirmedConfigVersion() {
      return confirmedConfigVersion;
    },
    get activeConfigVersion() {
      return activeConfigVersion;
    },
    get hasConfirmedConfigVersionProbe() {
      return hasConfirmedConfigVersionProbe;
    },
    get endpointConfirmationRequired() {
      return endpointConfirmationRequired;
    },
    get recoveryBlocked() {
      return recoveryBlocked;
    },
    get recoveryBlockReason() {
      return recoveryBlockReason;
    },
    get recoveryBlockCode() {
      return recoveryBlockCode;
    },
    get boundEndpointFingerprint() {
      return boundEndpointFingerprint;
    },
    get hasBoundEndpoint() {
      return hasBoundEndpoint;
    },
    get endpointBindingRequired() {
      return endpointBindingRequired;
    },
    get endpointBindingMismatch() {
      return endpointBindingMismatch;
    },
    get keychainAccount() {
      return keychainAccount;
    },
    get storageKey() {
      return storageKey;
    },
    load,
    refreshApiKeyStatus,
    saveGeneral,
    saveAi,
    saveApiKey,
    clearApiKey,
    resetDefaults,
    getPersistedSnapshot,
    clearValidationErrors,
  };
}

export type SettingsStore = ReturnType<typeof createSettingsStore>;

/** 全局设置状态 Store 单例 */
export const settingsStore: SettingsStore = createSettingsStore();

function omitValidationKey<K extends string>(
  source: Partial<Record<K, string>>,
  keyToRemove: K,
): Partial<Record<K, string>> {
  const next: Partial<Record<K, string>> = {};
  for (const [key, value] of Object.entries(source)) {
    if (key !== keyToRemove && typeof value === 'string') {
      next[key as K] = value;
    }
  }
  return next;
}

/** 反馈提示状态 */
export interface SettingsFeedbackState {
  kind: 'success' | 'error';
  message: string;
}

/**
 * 创建 GeneralSettings 表单交互控制器（供组件与无头测试共用同一份草稿、校验、保存与重置逻辑）
 */
export function createGeneralSettingsFormController(getStore: () => SettingsStore) {
  let draft = $state<Partial<GeneralSettingsState>>({});
  let localErrors = $state<GeneralValidationErrors>({});
  let feedback = $state<SettingsFeedbackState | null>(null);

  const gitPath = $derived<string>(draft.gitPath ?? getStore().general.gitPath);
  const externalEditor = $derived<string>(
    draft.externalEditor ?? getStore().general.externalEditor,
  );
  const externalDiffTool = $derived<string>(
    draft.externalDiffTool ?? getStore().general.externalDiffTool,
  );

  const errors = $derived<GeneralValidationErrors>({
    ...getStore().generalErrors,
    ...localErrors,
  });

  const isDirty = $derived<boolean>(
    gitPath !== getStore().general.gitPath ||
      externalEditor !== getStore().general.externalEditor ||
      externalDiffTool !== getStore().general.externalDiffTool,
  );

  function setField(field: GeneralSettingsField, value: string): void {
    draft = {
      ...draft,
      [field]: value,
    };
    if (localErrors[field] !== undefined) {
      localErrors = omitValidationKey(localErrors, field);
    }
    if (getStore().generalErrors[field] !== undefined) {
      getStore().clearValidationErrors('general');
    }
    feedback = null;
  }

  function submit(): SettingsSaveResult<GeneralSettingsField> {
    const store = getStore();
    const result = store.saveGeneral({
      gitPath,
      externalEditor,
      externalDiffTool,
    });
    if (!result.ok) {
      localErrors = { ...result.errors };
      feedback = {
        kind: 'error',
        message: result.storageError ?? '请修正表单中的常规设置校验错误后再保存',
      };
      return result;
    }
    draft = {};
    localErrors = {};
    feedback = {
      kind: 'success',
      message: '常规设置已保存',
    };
    return result;
  }

  function resetToDefaults(): SettingsSaveResult<GeneralSettingsField | AiSettingsField> {
    const store = getStore();
    const result = store.resetDefaults('general');
    if (!result.ok) {
      feedback = {
        kind: 'error',
        message: result.storageError ?? '重置常规设置失败',
      };
      return result;
    }
    draft = {};
    localErrors = {};
    feedback = {
      kind: 'success',
      message: '已恢复默认常规设置',
    };
    return result;
  }

  function clearDraft(): void {
    draft = {};
    localErrors = {};
    feedback = null;
  }

  return {
    get gitPath() {
      return gitPath;
    },
    get externalEditor() {
      return externalEditor;
    },
    get externalDiffTool() {
      return externalDiffTool;
    },
    get errors() {
      return errors;
    },
    get feedback() {
      return feedback;
    },
    get isDirty() {
      return isDirty;
    },
    setField,
    submit,
    resetToDefaults,
    clearDraft,
  };
}

export type GeneralSettingsFormController = ReturnType<
  typeof createGeneralSettingsFormController
>;

interface AiDraftOverrides {
  baseUrl?: string;
  model?: string;
  systemPrompt?: string;
  charBudgetText?: string;
  includeRecentTitles?: boolean;
  recentTitleLimitText?: string;
}

/**
 * 创建 AiSettings 表单交互控制器：
 * - apiKeyDraft 始终以空字符串初始化且绝不从 Store 回填；
 * - 保存密钥成功后立即清空 apiKeyDraft；
 * - 卸载或销毁控制器时强制擦除本地草稿。
 */
export function createAiSettingsFormController(getStore: () => SettingsStore) {
  let draft = $state<AiDraftOverrides>({});
  let apiKeyDraft = $state<string>('');
  let localErrors = $state<AiValidationErrors>({});
  let localApiKeyError = $state<string | null>(null);
  let feedback = $state<SettingsFeedbackState | null>(null);
  let apiKeyFeedback = $state<SettingsFeedbackState | null>(null);

  const baseUrl = $derived<string>(draft.baseUrl ?? getStore().ai.baseUrl);
  const model = $derived<string>(draft.model ?? getStore().ai.model);
  const systemPrompt = $derived<string>(
    draft.systemPrompt ?? getStore().ai.systemPrompt,
  );
  const charBudgetText = $derived<string>(
    draft.charBudgetText ?? String(getStore().ai.charBudget),
  );
  const includeRecentTitles = $derived<boolean>(
    draft.includeRecentTitles ?? getStore().ai.includeRecentTitles,
  );
  const recentTitleLimitText = $derived<string>(
    draft.recentTitleLimitText ?? String(getStore().ai.recentTitleLimit),
  );

  const errors = $derived<AiValidationErrors>({
    ...getStore().aiErrors,
    ...localErrors,
  });

  const effectiveApiKeyError = $derived<string | null>(
    localApiKeyError ?? getStore().apiKeyError,
  );

  const apiKeyErrorCode = $derived<CommandErrorCode | null>(
    getStore().apiKeyErrorCode,
  );

  const apiKeyUnavailable = $derived<boolean>(getStore().apiKeyUnavailable);

  const apiKeyConfigured = $derived<boolean>(getStore().ai.apiKeyConfigured);

  const isDirty = $derived<boolean>(
    baseUrl !== getStore().ai.baseUrl ||
      model !== getStore().ai.model ||
      systemPrompt !== getStore().ai.systemPrompt ||
      charBudgetText !== String(getStore().ai.charBudget) ||
      includeRecentTitles !== getStore().ai.includeRecentTitles ||
      recentTitleLimitText !== String(getStore().ai.recentTitleLimit),
  );

  function clearFieldError(field: Exclude<AiSettingsField, 'apiKey'>): void {
    if (localErrors[field] !== undefined) {
      localErrors = omitValidationKey(localErrors, field);
    }
    if (getStore().aiErrors[field] !== undefined) {
      getStore().clearValidationErrors('ai');
    }
  }

  function setBaseUrl(value: string): void {
    draft = { ...draft, baseUrl: value };
    clearFieldError('baseUrl');
    feedback = null;
  }

  function setModel(value: string): void {
    draft = { ...draft, model: value };
    clearFieldError('model');
    feedback = null;
  }

  function setSystemPrompt(value: string): void {
    draft = { ...draft, systemPrompt: value };
    clearFieldError('systemPrompt');
    feedback = null;
  }

  function setCharBudgetText(value: string): void {
    draft = { ...draft, charBudgetText: value };
    clearFieldError('charBudget');
    feedback = null;
  }

  function setIncludeRecentTitles(value: boolean): void {
    draft = { ...draft, includeRecentTitles: value };
    clearFieldError('includeRecentTitles');
    feedback = null;
  }

  function setRecentTitleLimitText(value: string): void {
    draft = { ...draft, recentTitleLimitText: value };
    clearFieldError('recentTitleLimit');
    feedback = null;
  }

  function setApiKeyDraft(value: string): void {
    apiKeyDraft = value;
    localApiKeyError = null;
    if (
      getStore().apiKeyError !== null &&
      getStore().apiKeyErrorCode !== 'NotImplemented'
    ) {
      getStore().clearValidationErrors('apiKey');
    }
    apiKeyFeedback = null;
  }

  function submitConfig(): SettingsSaveResult<AiSettingsField> {
    const store = getStore();
    const parsedBudget = parseStrictIntegerInput(charBudgetText);
    const parsedRecentLimit = parseStrictIntegerInput(recentTitleLimitText);

    const result = store.saveAi({
      baseUrl,
      model,
      systemPrompt,
      charBudget: parsedBudget,
      includeRecentTitles,
      recentTitleLimit: parsedRecentLimit,
    });

    if (!result.ok) {
      localErrors = { ...result.errors };
      feedback = {
        kind: 'error',
        message: result.storageError ?? '请修正 AI 配置中的校验错误后再保存',
      };
      return result;
    }

    draft = {};
    localErrors = {};
    feedback = {
      kind: 'success',
      message: 'AI 配置已保存',
    };
    return result;
  }

  async function submitApiKey(): Promise<ApiKeyActionResult> {
    const store = getStore();
    const validationError = validateApiKeyInput(apiKeyDraft);
    if (validationError !== null) {
      localApiKeyError = validationError;
      apiKeyFeedback = {
        kind: 'error',
        message: validationError,
      };
      return {
        ok: false,
        configured: store.ai.apiKeyConfigured,
        error: validationError,
        code: 'InvalidInput',
      };
    }

    const candidate = apiKeyDraft;
    const result = await store.saveApiKey(candidate);
    if (!result.ok) {
      localApiKeyError = result.error;
      apiKeyFeedback = {
        kind: 'error',
        message: result.error ?? '保存 API Key 失败',
      };
      return result;
    }

    // 保存成功后立即清空输入框本地草稿，绝不在界面保留明文密钥
    apiKeyDraft = '';
    localApiKeyError = null;
    apiKeyFeedback = {
      kind: 'success',
      message: 'API Key 已安全保存至系统凭据库，输入框已清空',
    };
    return result;
  }

  async function clearApiKey(): Promise<ApiKeyActionResult> {
    const store = getStore();
    const result = await store.clearApiKey();
    if (!result.ok) {
      localApiKeyError = result.error;
      apiKeyFeedback = {
        kind: 'error',
        message: result.error ?? '清除 API Key 失败',
      };
      return result;
    }

    apiKeyDraft = '';
    localApiKeyError = null;
    apiKeyFeedback = {
      kind: 'success',
      message: '已清除系统凭据库中的 API Key',
    };
    return result;
  }

  function resetToDefaults(): SettingsSaveResult<GeneralSettingsField | AiSettingsField> {
    const store = getStore();
    const result = store.resetDefaults('ai');
    if (!result.ok) {
      feedback = {
        kind: 'error',
        message: result.storageError ?? '重置 AI 配置失败',
      };
      return result;
    }
    draft = {};
    localErrors = {};
    feedback = {
      kind: 'success',
      message: '已恢复默认 AI 配置（凭据状态保持不变）',
    };
    return result;
  }

  function clearAllDrafts(): void {
    draft = {};
    apiKeyDraft = '';
    localErrors = {};
    localApiKeyError = null;
    feedback = null;
    apiKeyFeedback = null;
  }

  return {
    get baseUrl() {
      return baseUrl;
    },
    get model() {
      return model;
    },
    get systemPrompt() {
      return systemPrompt;
    },
    get charBudgetText() {
      return charBudgetText;
    },
    get includeRecentTitles() {
      return includeRecentTitles;
    },
    get recentTitleLimitText() {
      return recentTitleLimitText;
    },
    get apiKeyDraft() {
      return apiKeyDraft;
    },
    get apiKeyConfigured() {
      return apiKeyConfigured;
    },
    get errors() {
      return errors;
    },
    get apiKeyError() {
      return effectiveApiKeyError;
    },
    get apiKeyErrorCode() {
      return apiKeyErrorCode;
    },
    get apiKeyUnavailable() {
      return apiKeyUnavailable;
    },
    get feedback() {
      return feedback;
    },
    get apiKeyFeedback() {
      return apiKeyFeedback;
    },
    get isDirty() {
      return isDirty;
    },
    setBaseUrl,
    setModel,
    setSystemPrompt,
    setCharBudgetText,
    setIncludeRecentTitles,
    setRecentTitleLimitText,
    setApiKeyDraft,
    submitConfig,
    submitApiKey,
    clearApiKey,
    resetToDefaults,
    clearAllDrafts,
  };
}

export type AiSettingsFormController = ReturnType<
  typeof createAiSettingsFormController
>;
