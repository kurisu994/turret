// 响应式 General 与 AI 设置 Store 装配层（协调安全落盘、恢复阻断与系统凭据生命周期）

import {
  createDefaultStorageAdapter,
  defaultSecretAdapter,
} from './adapters';
import { validateAiSettings } from './ai-validation';
import {
  normalizeKeychainAccount,
  validateGeneralSettings,
} from './general-validation';
import { toPersistedSettingsPayload } from './persistence';
import {
  evaluateSettingsRecoveryBlock,
  persistValidatedSettingsPayload,
  readAndSanitizePersistedSettings,
  resolvePostAiSaveRecoveryState,
  type RecoveryBlockDecision,
  type SafePersistResult,
} from './recovery-policy';
import { createSettingsSecretLifecycle } from './secret-lifecycle.svelte';
import {
  DEFAULT_AI_SETTINGS,
  DEFAULT_GENERAL_SETTINGS,
  DEFAULT_SETTINGS_STORAGE_KEY,
  type AiSettingsField,
  type AiSettingsState,
  type AiValidationErrors,
  type CreateSettingsStoreOptions,
  type GeneralSettingsField,
  type GeneralSettingsState,
  type GeneralValidationErrors,
  type PersistedAiSettings,
  type PersistedSettingsPayload,
  type SecretAdapter,
  type SettingsLoadResult,
  type SettingsRecoveryBlockReasonCode,
  type SettingsResetScope,
  type SettingsSaveResult,
  type SettingsSavedSection,
  type StorageAdapter,
} from './types';

/** 创建 General 与 AI 设置响应式 Store（仅管理应用偏好与 AI 非敏感配置及凭据状态，绝不混入单仓 Git 身份） */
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
  let storageError = $state<string | null>(null);
  let isLoaded = $state<boolean>(false);
  let isBusy = $state<boolean>(false);
  let lastSavedSection = $state<SettingsSavedSection | null>(null);
  let lastSavedAt = $state<number | null>(null);
  let aiSaveRevision = $state<number>(0);
  let endpointConfirmationRequired = $state<boolean>(false);
  let recoveryBlocked = $state<boolean>(false);
  let recoveryBlockReason = $state<string | null>(null);
  let recoveryBlockCode = $state<SettingsRecoveryBlockReasonCode | null>(null);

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
  const hasGeneralErrors = $derived<boolean>(Object.keys(generalErrors).length > 0);
  const hasAiErrors = $derived<boolean>(Object.keys(aiErrors).length > 0);

  /** 将恢复阻断判定结果一次性写入响应式字段 */
  function applyRecoveryDecision(decision: RecoveryBlockDecision): void {
    endpointConfirmationRequired = decision.endpointConfirmationRequired;
    recoveryBlocked = decision.recoveryBlocked;
    recoveryBlockCode = decision.recoveryBlockCode;
    recoveryBlockReason = decision.recoveryBlockReason;
  }

  // 装配系统凭据状态探测与写入/清除生命周期子控制器
  const secretLifecycle = createSettingsSecretLifecycle({
    secrets,
    keychainAccount,
    getAiBaseUrl: () => ai.baseUrl,
    getApiKeyConfigured: () => ai.apiKeyConfigured,
    setApiKeyConfigured: (configured) => {
      ai = {
        ...ai,
        apiKeyConfigured: configured,
      };
    },
    canBindEndpointByRecoveryState: () =>
      !endpointConfirmationRequired &&
      (!recoveryBlocked || recoveryBlockCode === 'unbound_endpoint_credential'),
    onUnboundCredentialResolved: () => {
      if (recoveryBlockCode === 'unbound_endpoint_credential') {
        recoveryBlocked = false;
        recoveryBlockCode = null;
        recoveryBlockReason = null;
      }
    },
    onSecretSaved: () => {
      lastSavedSection = 'apiKey';
      lastSavedAt = Date.now();
    },
  });

  /** 执行安全重验落盘并同步 storageError 状态 */
  function persistSafePayload(
    nextGeneral: GeneralSettingsState,
    nextAi: PersistedAiSettings,
  ): SafePersistResult {
    const result = persistValidatedSettingsPayload(
      storage,
      storageKey,
      nextGeneral,
      nextAi,
    );
    if (result.ok) {
      storageError = null;
    } else if (result.isStorageFailure) {
      storageError = result.error;
    }
    return result;
  }

  /**
   * 加载持久化非敏感设置（含历史脏数据安全净化、R2-NEW-P0-01 恢复异常端点未确认阻断与零密钥读取元数据探测）：
   * - 当本地存储读取失败、JSON 损坏、原 Base URL 被校验拒绝回退默认端点、配置缺失但存在历史凭据元数据，
   *   或当前恢复端点与历史凭据绑定端点不一致时，强制置 `endpointConfirmationRequired = true` 与 `recoveryBlocked = true`；
   * - 仅在用户在设置中显式保存并重新确认端点（必要时重新保存凭据）后才解除阻断。
   */
  async function load(): Promise<SettingsLoadResult> {
    isBusy = true;
    try {
      const readResult = readAndSanitizePersistedSettings(storage, storageKey);
      storageError = readResult.loadError;

      general = { ...readResult.restored.general };
      ai = {
        ...readResult.restored.ai,
        apiKeyConfigured: ai.apiKeyConfigured,
      };
      generalErrors = {};
      aiErrors = {};

      await secretLifecycle.refreshApiKeyStatus();

      const decision = evaluateSettingsRecoveryBlock({
        loadError: readResult.loadError,
        jsonCorrupted: readResult.jsonCorrupted,
        effectiveBaseUrlSanitized: readResult.effectiveBaseUrlSanitized,
        storageMissing: readResult.storageMissing,
        restoredBaseUrl: readResult.restored.ai.baseUrl,
        apiKeyConfigured: ai.apiKeyConfigured,
        hasBoundEndpoint: secretLifecycle.hasBoundEndpoint,
        boundEndpointFingerprint: secretLifecycle.boundEndpointFingerprint,
        endpointBindingRequired: secretLifecycle.endpointBindingRequired,
      });
      applyRecoveryDecision(decision);

      isLoaded = true;
      const ok = readResult.loadError === null && secretLifecycle.apiKeyError === null;
      return {
        ok,
        error: readResult.loadError ?? secretLifecycle.apiKeyError,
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
    // 显式保存并确认有效端点后解除端点未确认阻断；旧未绑定凭据场景继续保持阻断直至重存 API Key
    applyRecoveryDecision(
      resolvePostAiSaveRecoveryState(secretLifecycle.endpointBindingRequired),
    );
    aiSaveRevision += 1;
    lastSavedSection = 'ai';
    lastSavedAt = Date.now();
    return {
      ok: true,
      errors: {},
      storageError: null,
    };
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
      const combinedErrors: Partial<
        Record<GeneralSettingsField | AiSettingsField, string>
      > = {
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
      secretLifecycle.clearErrors();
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
      return secretLifecycle.apiKeyError;
    },
    get apiKeyErrorCode() {
      return secretLifecycle.apiKeyErrorCode;
    },
    get apiKeyUnavailable() {
      return secretLifecycle.apiKeyUnavailable;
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
      return secretLifecycle.isKeyOperationPending;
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
      return secretLifecycle.confirmedConfigVersion;
    },
    get activeConfigVersion() {
      return secretLifecycle.activeConfigVersion;
    },
    get hasConfirmedConfigVersionProbe() {
      return secretLifecycle.hasConfirmedConfigVersionProbe;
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
      return secretLifecycle.boundEndpointFingerprint;
    },
    get hasBoundEndpoint() {
      return secretLifecycle.hasBoundEndpoint;
    },
    get endpointBindingRequired() {
      return secretLifecycle.endpointBindingRequired;
    },
    get endpointBindingMismatch() {
      return secretLifecycle.endpointBindingMismatch;
    },
    get keychainAccount() {
      return keychainAccount;
    },
    get storageKey() {
      return storageKey;
    },
    load,
    refreshApiKeyStatus: secretLifecycle.refreshApiKeyStatus,
    saveGeneral,
    saveAi,
    saveApiKey: secretLifecycle.saveApiKey,
    clearApiKey: secretLifecycle.clearApiKey,
    resetDefaults,
    getPersistedSnapshot,
    clearValidationErrors,
  };
}

export type SettingsStore = ReturnType<typeof createSettingsStore>;

/** 全局设置状态 Store 单例 */
export const settingsStore: SettingsStore = createSettingsStore();
