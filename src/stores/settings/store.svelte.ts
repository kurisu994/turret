// 响应式 General 与 AI 设置 Store 实现（安全落盘、校验与凭据状态协调）

import { extractConfirmedAiConfigVersion, type CommandErrorCode } from '$lib/ipc';
import {
  createDefaultStorageAdapter,
  defaultSecretAdapter,
} from './adapters';
import {
  validateAiSettings,
  validateApiKeyInput,
} from './ai-validation';
import {
  normalizeAiEndpointFingerprint,
  validateBaseUrl,
} from './base-url';
import {
  normalizeKeychainAccount,
  validateGeneralSettings,
} from './general-validation';
import {
  parsePersistedSettingsWithAudit,
  serializePersistedSettings,
  toPersistedSettingsPayload,
  validatePersistedSettingsPayload,
} from './persistence';
import {
  classifySecretAdapterError,
  formatUnknownError,
} from './redaction';
import {
  DEFAULT_AI_SETTINGS,
  DEFAULT_GENERAL_SETTINGS,
  DEFAULT_SETTINGS_STORAGE_KEY,
  type AiSettingsField,
  type AiSettingsState,
  type AiValidationErrors,
  type ApiKeyActionResult,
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
