// General 与 AI 设置表单交互控制器（草稿、校验、反馈与凭据提交协调）

import type { CommandErrorCode } from '$lib/ipc';
import { validateApiKeyInput } from './ai-validation';
import { parseStrictIntegerInput } from './general-validation';
import type { SettingsStore } from './store.svelte';
import {
  type AiSettingsField,
  type AiValidationErrors,
  type ApiKeyActionResult,
  type GeneralSettingsField,
  type GeneralSettingsState,
  type GeneralValidationErrors,
  type SettingsSaveResult,
} from './types';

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
