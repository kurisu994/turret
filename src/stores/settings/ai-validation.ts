// AI 非敏感设置字段校验

import { validateBaseUrl } from './base-url';
import {
  hasControlCharacters,
  hasDisallowedMultilineControlChars,
} from './general-validation';
import {
  MAX_AI_CHAR_BUDGET,
  MAX_RECENT_TITLE_LIMIT,
  MIN_AI_CHAR_BUDGET,
  MIN_RECENT_TITLE_LIMIT,
  type AiSettingsField,
  type AiValidationErrors,
  type PersistedAiSettings,
  type ValidationResult,
} from './types';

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
