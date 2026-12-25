// 设置 Store 的公共常量、类型与凭据错误模型

import type { CommandError, CommandErrorCode } from '$lib/ipc';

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
