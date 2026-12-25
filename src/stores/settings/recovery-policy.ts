// 设置安全持久化落盘协调与加载恢复阻断策略（10D P0-01 / R2-NEW-P0-01）

import { validateAiSettings } from './ai-validation';
import { normalizeAiEndpointFingerprint } from './base-url';
import { validateGeneralSettings } from './general-validation';
import {
  parsePersistedSettingsWithAudit,
  serializePersistedSettings,
  toPersistedSettingsPayload,
  validatePersistedSettingsPayload,
} from './persistence';
import { formatUnknownError } from './redaction';
import {
  DEFAULT_AI_SETTINGS,
  DEFAULT_GENERAL_SETTINGS,
  type AiValidationErrors,
  type GeneralSettingsState,
  type GeneralValidationErrors,
  type PersistedAiSettings,
  type PersistedSettingsPayload,
  type SettingsRecoveryBlockReasonCode,
  type StorageAdapter,
} from './types';

/** 旧未绑定端点凭据阻断提示（load 与 saveAi 共用，确保文案口径一致） */
export const UNBOUND_ENDPOINT_CREDENTIAL_REASON =
  '检测到已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点）。请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定。';

/** 统一安全落盘结果 */
export type SafePersistResult =
  | { ok: true; payload: PersistedSettingsPayload }
  | {
      ok: false;
      error: string;
      /** 是否属于本地存储写盘异常（用于区分字段校验失败与 storageError） */
      isStorageFailure: boolean;
      generalErrors?: GeneralValidationErrors;
      aiErrors?: AiValidationErrors;
    };

/** 本地设置读取与净化结果 */
export interface ReadSanitizedSettingsResult {
  restored: PersistedSettingsPayload;
  loadError: string | null;
  storageMissing: boolean;
  jsonCorrupted: boolean;
  effectiveBaseUrlSanitized: boolean;
}

/** 恢复阻断判定输入 */
export interface RecoveryBlockEvaluationInput {
  loadError: string | null;
  jsonCorrupted: boolean;
  effectiveBaseUrlSanitized: boolean;
  storageMissing: boolean;
  restoredBaseUrl: string;
  apiKeyConfigured: boolean;
  hasBoundEndpoint: boolean;
  boundEndpointFingerprint: string | null;
  endpointBindingRequired: boolean;
}

/** 恢复阻断判定输出 */
export interface RecoveryBlockDecision {
  endpointConfirmationRequired: boolean;
  recoveryBlocked: boolean;
  recoveryBlockCode: SettingsRecoveryBlockReasonCode | null;
  recoveryBlockReason: string | null;
}

/**
 * 统一安全落盘入口（10D P0-01）：
 * 写盘前对完整配置（general 与 ai 全部字段，含输入原文与投影归一化结果）执行重验，
 * 任一字段不合法立即拦截落盘并返回明确校验错误。
 */
export function persistValidatedSettingsPayload(
  storage: StorageAdapter,
  storageKey: string,
  nextGeneral: GeneralSettingsState,
  nextAi: PersistedAiSettings,
): SafePersistResult {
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
      isStorageFailure: false,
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
      isStorageFailure: false,
      generalErrors: fullValidation.generalErrors,
      aiErrors: fullValidation.aiErrors,
    };
  }

  try {
    storage.setItem(storageKey, serializePersistedSettings(payload));
    return { ok: true, payload };
  } catch (err) {
    const message = formatUnknownError(err, '保存配置到本地存储失败');
    return {
      ok: false,
      error: message,
      isStorageFailure: true,
    };
  }
}

/**
 * 读取本地持久化非敏感设置并执行脏数据安全净化与尽力写回：
 * - 任意读取异常记录为 loadError；
 * - 损坏结构、未知/敏感字段或非法 Base URL 回退至安全默认值并记录精确审计标记。
 */
export function readAndSanitizePersistedSettings(
  storage: StorageAdapter,
  storageKey: string,
): ReadSanitizedSettingsResult {
  let raw: string | null = null;
  let loadError: string | null = null;
  try {
    raw = storage.getItem(storageKey);
  } catch (err) {
    loadError = formatUnknownError(err, '读取本地设置失败');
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

  return {
    restored,
    loadError,
    storageMissing,
    jsonCorrupted,
    effectiveBaseUrlSanitized,
  };
}

/**
 * 评估加载后的恢复阻断状态（R2-NEW-P0-01）：
 * 严格按既定优先级依次检查存储读取失败、JSON 损坏、Base URL 净化回落、
 * 缺失设置但存在历史凭据、绑定端点不一致及旧未绑定端点凭据。
 */
export function evaluateSettingsRecoveryBlock(
  input: RecoveryBlockEvaluationInput,
): RecoveryBlockDecision {
  const hasHistoricalCredentials =
    input.apiKeyConfigured ||
    input.hasBoundEndpoint ||
    input.boundEndpointFingerprint !== null;
  const loadedEndpointFingerprint = normalizeAiEndpointFingerprint(
    input.restoredBaseUrl,
  );
  const hasBoundEndpointMismatch =
    input.boundEndpointFingerprint !== null &&
    (loadedEndpointFingerprint === null ||
      loadedEndpointFingerprint !== input.boundEndpointFingerprint);

  let nextBlockCode: SettingsRecoveryBlockReasonCode | null = null;
  let nextBlockReason: string | null = null;

  if (input.loadError !== null) {
    nextBlockCode = 'storage_read_failed';
    nextBlockReason = `本地设置读取失败（${input.loadError}），为防止将私有凭据与代码上下文外发至未经确认的默认端点，已阻断自动同步与 AI 生成，请在设置中核对 Base URL 并显式保存确认。`;
  } else if (input.jsonCorrupted) {
    nextBlockCode = 'json_corrupted';
    nextBlockReason =
      '本地设置 JSON 已损坏或缺少 AI 配置段并已回退默认端点，为防止私有凭据外发至未经确认的默认端点，已阻断自动同步与 AI 生成，请在设置中核对 Base URL 并显式保存确认。';
  } else if (input.effectiveBaseUrlSanitized) {
    nextBlockCode = 'base_url_sanitized';
    nextBlockReason =
      '原有 AI Base URL 未通过安全校验并已净化回退至默认端点，为防止私有凭据外发至未经确认的默认端点，已阻断自动同步与 AI 生成，请在设置中重新输入有效 Base URL 并显式保存确认。';
  } else if (input.storageMissing && hasHistoricalCredentials) {
    nextBlockCode = 'missing_settings_with_credentials';
    nextBlockReason =
      '本地 AI 设置缺失但检测到历史凭据元数据，当前仅回退默认端点，为防止私有凭据外发至未经确认的默认端点，已阻断自动同步与 AI 生成，请在设置中核对 Base URL（必要时重新保存凭据）并显式保存确认。';
  } else if (hasBoundEndpointMismatch) {
    nextBlockCode = 'bound_endpoint_mismatch';
    nextBlockReason =
      '当前恢复的 AI Base URL 与历史凭据绑定的端点不一致，已阻断自动同步与 AI 生成，请在设置中核对端点并重新保存配置与凭据。';
  } else if (input.endpointBindingRequired) {
    nextBlockCode = 'unbound_endpoint_credential';
    nextBlockReason = UNBOUND_ENDPOINT_CREDENTIAL_REASON;
  }

  // 仅本地端点恢复异常时要求先保存 AI 配置确认 Base URL；旧未绑定凭据场景允许在核对当前 Base URL 后直接重新保存 API Key 建立绑定
  return {
    endpointConfirmationRequired:
      nextBlockCode !== null && nextBlockCode !== 'unbound_endpoint_credential',
    recoveryBlocked: nextBlockCode !== null,
    recoveryBlockCode: nextBlockCode,
    recoveryBlockReason: nextBlockReason,
  };
}

/**
 * 计算显式保存 AI 配置后的恢复阻断状态：
 * 解除端点未确认阻断；若系统凭据仍处于未绑定端点状态，继续保持未绑定阻断直至重新保存 API Key。
 */
export function resolvePostAiSaveRecoveryState(
  endpointBindingRequired: boolean,
): RecoveryBlockDecision {
  if (endpointBindingRequired) {
    return {
      endpointConfirmationRequired: false,
      recoveryBlocked: true,
      recoveryBlockCode: 'unbound_endpoint_credential',
      recoveryBlockReason: UNBOUND_ENDPOINT_CREDENTIAL_REASON,
    };
  }
  return {
    endpointConfirmationRequired: false,
    recoveryBlocked: false,
    recoveryBlockCode: null,
    recoveryBlockReason: null,
  };
}
