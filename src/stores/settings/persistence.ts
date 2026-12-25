// 设置持久化载荷白名单投影、序列化与安全解析审计

import { validateBaseUrl } from './base-url';
import {
  validateModel,
  validateCharBudget,
  validateRecentTitleLimit,
  validateSystemPrompt,
} from './ai-validation';
import {
  validateExternalToolPath,
  validateGitPath,
  validateGeneralSettings,
} from './general-validation';
import { validateAiSettings } from './ai-validation';
import { isPlainRecord } from './guards';
import {
  DEFAULT_AI_SETTINGS,
  DEFAULT_GENERAL_SETTINGS,
  SETTINGS_SCHEMA_VERSION,
  type AiValidationErrors,
  type GeneralSettingsState,
  type GeneralValidationErrors,
  type PersistedAiSettings,
  type PersistedSettingsPayload,
} from './types';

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
/** 解析并返回包含净化审计标记的设置结果（供 Store 加载与阻断判断复用） */
export function parsePersistedSettingsWithAudit(raw: string | null): ParsedSettingsAuditResult {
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
