// AI 配置/凭据响应的严格解析、冲突分类与动作标识构造

import { normalizeCommandError } from './errors';
import type { CommandError } from './errors';

/**
 * 构造符合后端 P0-07 版本与 CAS 基线契约的 `ai.config.clear` 动作标识：
 * - 传入正整数 `configVersion` 且省略 `expectedBaseConfigVersion` 时生成 `ai.config.clear:{"configVersion":N}`；
 * - 同时传入非负整数 `expectedBaseConfigVersion` 时生成 `ai.config.clear:{"configVersion":N,"expectedBaseConfigVersion":B}`；
 * - 两者均省略或传 `null` 时生成无版本 `ai.config.clear`（后端仅在水位为 0 且无活跃配置时幂等放行）；
 * - `configVersion` 非正安全整数或 `expectedBaseConfigVersion` 非非负安全整数时立即抛出结构化 `InvalidInput` 错误。
 */
export function buildAiConfigClearActionId(
  configVersion?: number | null,
  expectedBaseConfigVersion?: number | null,
): string {
  const hasBase =
    expectedBaseConfigVersion !== undefined && expectedBaseConfigVersion !== null;
  if (
    hasBase &&
    (typeof expectedBaseConfigVersion !== 'number' ||
      !Number.isSafeInteger(expectedBaseConfigVersion) ||
      expectedBaseConfigVersion < 0)
  ) {
    const err: CommandError = {
      code: 'InvalidInput',
      message:
        'ai.config.clear expectedBaseConfigVersion must be a non-negative safe integer (>= 0).',
      retryable: false,
      details: {
        reason: 'invalid_expected_base_config_version',
        expectedBaseConfigVersion,
      },
    };
    throw err;
  }

  if (configVersion === undefined || configVersion === null) {
    if (hasBase) {
      const err: CommandError = {
        code: 'InvalidInput',
        message:
          'ai.config.clear requires a positive safe integer configVersion (>= 1) when expectedBaseConfigVersion is provided.',
        retryable: false,
        details: {
          reason: 'invalid_config_version',
          configVersion: configVersion ?? null,
          expectedBaseConfigVersion,
        },
      };
      throw err;
    }
    return 'ai.config.clear';
  }
  if (
    typeof configVersion !== 'number' ||
    !Number.isSafeInteger(configVersion) ||
    configVersion < 1
  ) {
    const err: CommandError = {
      code: 'InvalidInput',
      message: 'ai.config.clear configVersion must be a positive safe integer (>= 1).',
      retryable: false,
      details: {
        reason: 'invalid_config_version',
        configVersion,
      },
    };
    throw err;
  }
  const payload: {
    configVersion: number;
    expectedBaseConfigVersion?: number;
  } = hasBase
    ? { configVersion, expectedBaseConfigVersion }
    : { configVersion };
  return `ai.config.clear:${JSON.stringify(payload)}`;
}

/** AI 凭据端点绑定拒绝错误分类（R2-NEW-P0-01：与后端 AuthFailed details.reason 严格对齐） */
export type AiEndpointBindingErrorKind = 'missing' | 'mismatch';

/** 识别后端返回或流式失败帧中的 AI 凭据端点绑定错误（严格匹配 ai_endpoint_binding_missing / ai_endpoint_binding_mismatch） */
export function classifyAiEndpointBindingError(
  error: CommandError | null | undefined,
): AiEndpointBindingErrorKind | null {
  if (error === null || error === undefined || error.code !== 'AuthFailed') {
    return null;
  }
  const details = error.details;
  if (details !== null && typeof details === 'object' && !Array.isArray(details)) {
    const reason: unknown = Reflect.get(details, 'reason');
    if (reason === 'ai_endpoint_binding_missing') {
      return 'missing';
    }
    if (reason === 'ai_endpoint_binding_mismatch') {
      return 'mismatch';
    }
  }
  return null;
}

/** AI 配置同步/清除（`ai.config.sync` / `ai.config.clear`）冲突分类（P0-07） */
export type AiConfigConflictKind =
  | 'version_not_greater_than_watermark'
  | 'base_version_mismatch';

/** AI 配置同步/清除成功返回或错误回传的权威水位快照（P0-07） */
export interface AiConfigAuthorityState {
  confirmedConfigVersion: number | null;
  activeConfigVersion: number | null;
  hasActiveConfigVersionField: boolean;
}

/** `ai.secret.status` 探测结果（含钥匙串配置态、后端权威水位/活跃配置版本、绑定端点指纹与未绑定拦截指示，10I P0-07 / R2-NEW-P0-01 / R2-NEW-P2-02） */
export interface AiSecretStatusProbeResult {
  configured: boolean;
  confirmedConfigVersion: number | null;
  activeConfigVersion: number | null;
  boundEndpointFingerprint: string | null;
  hasBoundEndpoint: boolean;
  endpointBindingRequired: boolean;
  error: CommandError | null;
}

function readNonNegativeSafeIntegerField(
  record: object,
  key: string,
): number | null {
  const raw: unknown = Reflect.get(record, key);
  if (typeof raw === 'number' && Number.isSafeInteger(raw) && raw >= 0) {
    return raw;
  }
  return null;
}

function readNonEmptyStringField(
  record: object,
  key: string,
): string | null {
  const raw: unknown = Reflect.get(record, key);
  if (typeof raw === 'string' && raw.trim().length > 0) {
    return raw.trim();
  }
  return null;
}

function readBooleanField(
  record: object,
  key: string,
): boolean | null {
  const raw: unknown = Reflect.get(record, key);
  return typeof raw === 'boolean' ? raw : null;
}

/**
 * 从 `ai.secret.status` 正常响应对象或 `CommandError`（含 `ai.config.sync` / `ai.config.clear` 的 `StaleState`）中
 * 安全提取 `details.confirmedConfigVersion` 水位版本号（10I P0-07）。
 */
export function extractConfirmedAiConfigVersion(source: unknown): number | null {
  if (source === null || typeof source !== 'object' || Array.isArray(source)) {
    return null;
  }
  const rawDetails: unknown = Reflect.get(source, 'details');
  if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
    const fromDetails = readNonNegativeSafeIntegerField(
      rawDetails,
      'confirmedConfigVersion',
    );
    if (fromDetails !== null) {
      return fromDetails;
    }
  }
  const fromTopLevel = readNonNegativeSafeIntegerField(
    source,
    'confirmedConfigVersion',
  );
  if (fromTopLevel !== null) {
    return fromTopLevel;
  }
  if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
    const fromLatest = readNonNegativeSafeIntegerField(
      rawDetails,
      'latestConfigVersion',
    );
    if (fromLatest !== null) {
      return fromLatest;
    }
  }
  return null;
}

/**
 * 从 `ai.secret.status`、`ai.config.sync` / `ai.config.clear` 正常响应对象或 `CommandError` 中
 * 安全提取 `activeConfigVersion`（并区分字段是否显式存在，P0-07）。
 */
export function extractActiveAiConfigVersionInfo(source: unknown): {
  value: number | null;
  present: boolean;
} {
  if (source === null || typeof source !== 'object' || Array.isArray(source)) {
    return { value: null, present: false };
  }
  if (Object.prototype.hasOwnProperty.call(source, 'activeConfigVersion')) {
    const raw: unknown = Reflect.get(source, 'activeConfigVersion');
    if (raw === null) {
      return { value: null, present: true };
    }
    if (typeof raw === 'number' && Number.isSafeInteger(raw) && raw >= 0) {
      return { value: raw, present: true };
    }
  }
  const rawDetails: unknown = Reflect.get(source, 'details');
  if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
    if (Object.prototype.hasOwnProperty.call(rawDetails, 'activeConfigVersion')) {
      const raw: unknown = Reflect.get(rawDetails, 'activeConfigVersion');
      if (raw === null) {
        return { value: null, present: true };
      }
      if (typeof raw === 'number' && Number.isSafeInteger(raw) && raw >= 0) {
        return { value: raw, present: true };
      }
    }
  }
  return { value: null, present: false };
}

/** 从响应对象或错误中安全提取 `activeConfigVersion`（缺省或为 `null` 时返回 `null`） */
export function extractActiveAiConfigVersion(source: unknown): number | null {
  return extractActiveAiConfigVersionInfo(source).value;
}

/** 从 `StaleState` 冲突错误中安全提取 `details.conflictKind`（P0-07） */
export function extractAiConfigConflictKind(source: unknown): AiConfigConflictKind | null {
  if (source === null || typeof source !== 'object' || Array.isArray(source)) {
    return null;
  }
  const readKind = (record: object): AiConfigConflictKind | null => {
    const raw: unknown = Reflect.get(record, 'conflictKind');
    if (
      raw === 'version_not_greater_than_watermark' ||
      raw === 'base_version_mismatch'
    ) {
      return raw;
    }
    return null;
  };
  const rawDetails: unknown = Reflect.get(source, 'details');
  if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
    const fromDetails = readKind(rawDetails);
    if (fromDetails !== null) {
      return fromDetails;
    }
  }
  return readKind(source);
}

/**
 * 解析 `ai.config.sync` / `ai.config.clear` 成功返回值中的后端权威水位与活跃配置版本（P0-07）：
 * 兼容后端返回 `{ confirmedConfigVersion, activeConfigVersion }` 以及旧 mock 返回 `null` / `undefined`。
 */
export function parseAiConfigMutationResponse(raw: unknown): AiConfigAuthorityState {
  const confirmedConfigVersion = extractConfirmedAiConfigVersion(raw);
  const activeInfo = extractActiveAiConfigVersionInfo(raw);
  return {
    confirmedConfigVersion,
    activeConfigVersion: activeInfo.value,
    hasActiveConfigVersionField: activeInfo.present,
  };
}

/** 从响应或错误对象中提取绑定端点指纹 */
export function extractBoundEndpointFingerprint(source: unknown): string | null {
  if (source === null || typeof source !== 'object' || Array.isArray(source)) {
    return null;
  }
  const fromTopLevel = readNonEmptyStringField(source, 'boundEndpointFingerprint');
  if (fromTopLevel !== null) {
    return fromTopLevel;
  }
  const rawDetails: unknown = Reflect.get(source, 'details');
  if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
    return readNonEmptyStringField(rawDetails, 'boundEndpointFingerprint');
  }
  return null;
}

/** 判断响应或错误是否声明已绑定端点 */
export function extractHasBoundEndpoint(
  source: unknown,
  boundEndpointFingerprint: string | null,
): boolean {
  if (source !== null && typeof source === 'object' && !Array.isArray(source)) {
    const fromTopLevel = readBooleanField(source, 'hasBoundEndpoint');
    if (fromTopLevel !== null) {
      return fromTopLevel;
    }
    const rawDetails: unknown = Reflect.get(source, 'details');
    if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
      const fromDetails = readBooleanField(rawDetails, 'hasBoundEndpoint');
      if (fromDetails !== null) {
        return fromDetails;
      }
    }
  }
  return boundEndpointFingerprint !== null;
}

/** 判断是否需要绑定端点（优先使用显式字段） */
export function extractEndpointBindingRequired(
  source: unknown,
  configured: boolean,
  hasBoundEndpoint: boolean,
): boolean {
  if (source !== null && typeof source === 'object' && !Array.isArray(source)) {
    const fromTopLevel = readBooleanField(source, 'endpointBindingRequired');
    if (fromTopLevel !== null) {
      return fromTopLevel;
    }
    const rawDetails: unknown = Reflect.get(source, 'details');
    if (rawDetails !== null && typeof rawDetails === 'object' && !Array.isArray(rawDetails)) {
      const fromDetails = readBooleanField(rawDetails, 'endpointBindingRequired');
      if (fromDetails !== null) {
        return fromDetails;
      }
    }
  }
  return configured && !hasBoundEndpoint;
}

/**
 * 严格解析并校验 `ai.secret.status` 正常返回载荷（R2-NEW-P2-02 / R2-NEW-P0-01 / P0-07）：
 * - 响应必须为非空普通对象且显式包含布尔类型 `configured` 字段；
 * - 响应为 `null`、`undefined`、非对象、数组、缺失 `configured` 或 `configured` 非布尔时，
 *   一律严格拒绝并返回 `configured: false` 与结构化 `SerializationError`，绝不再默认视为 `true`；
 * - 同步解析 `confirmedConfigVersion`、`activeConfigVersion`、`boundEndpointFingerprint`、`hasBoundEndpoint` 与 `endpointBindingRequired`。
 */
export function parseAiSecretStatusResponse(raw: unknown): AiSecretStatusProbeResult {
  if (raw === null || raw === undefined || typeof raw !== 'object' || Array.isArray(raw)) {
    const err: CommandError = {
      code: 'SerializationError',
      message:
        'Invalid ai.secret.status response: expected a JSON object containing boolean "configured".',
      retryable: false,
      details: {
        reason: 'invalid_ai_secret_status_response',
        receivedType: raw === null ? 'null' : Array.isArray(raw) ? 'array' : typeof raw,
      },
    };
    return {
      configured: false,
      confirmedConfigVersion: null,
      activeConfigVersion: null,
      boundEndpointFingerprint: null,
      hasBoundEndpoint: false,
      endpointBindingRequired: false,
      error: err,
    };
  }

  const confirmedConfigVersion = extractConfirmedAiConfigVersion(raw);
  const activeConfigVersion = extractActiveAiConfigVersion(raw);
  const boundEndpointFingerprint = extractBoundEndpointFingerprint(raw);
  const hasBoundEndpoint = extractHasBoundEndpoint(raw, boundEndpointFingerprint);

  const hasConfiguredKey = Object.prototype.hasOwnProperty.call(raw, 'configured');
  const rawConfigured: unknown = hasConfiguredKey
    ? Reflect.get(raw, 'configured')
    : undefined;

  if (!hasConfiguredKey || typeof rawConfigured !== 'boolean') {
    const err: CommandError = {
      code: 'SerializationError',
      message:
        'Invalid ai.secret.status response: missing or non-boolean "configured" field.',
      retryable: false,
      details: {
        reason: 'invalid_ai_secret_status_configured_field',
        hasConfiguredKey,
        configuredType:
          rawConfigured === null
            ? 'null'
            : Array.isArray(rawConfigured)
              ? 'array'
              : typeof rawConfigured,
        ...(confirmedConfigVersion !== null ? { confirmedConfigVersion } : {}),
        ...(activeConfigVersion !== null ? { activeConfigVersion } : {}),
      },
    };
    return {
      configured: false,
      confirmedConfigVersion,
      activeConfigVersion,
      boundEndpointFingerprint,
      hasBoundEndpoint,
      endpointBindingRequired: false,
      error: err,
    };
  }

  const endpointBindingRequired = extractEndpointBindingRequired(
    raw,
    rawConfigured,
    hasBoundEndpoint,
  );

  return {
    configured: rawConfigured,
    confirmedConfigVersion,
    activeConfigVersion,
    boundEndpointFingerprint,
    hasBoundEndpoint,
    endpointBindingRequired,
    error: null,
  };
}

/**
 * 将 `ai.secret.status` 调用抛出的错误转换为结构化 `AiSecretStatusProbeResult`：
 * - 兼容旧桩 `Err(AuthFailed)` 且 `keychain_missing`/`NotFound`：返回 `configured: false`、`error: null`；
 * - 其他异常：原样保留归一化错误并同步提取 `confirmedConfigVersion`/`activeConfigVersion` 与端点绑定元数据，避免版本水位丢失。
 */
export function buildAiSecretStatusFallbackFromError(
  err: unknown,
): AiSecretStatusProbeResult {
  const normalized = normalizeCommandError(err);
  const confirmedConfigVersion = extractConfirmedAiConfigVersion(normalized);
  const activeConfigVersion = extractActiveAiConfigVersion(normalized);
  const boundEndpointFingerprint = extractBoundEndpointFingerprint(normalized);
  const hasBoundEndpoint = extractHasBoundEndpoint(
    normalized,
    boundEndpointFingerprint,
  );
  const isMissing =
    normalized.code === 'AuthFailed' &&
    normalized.details !== null &&
    typeof normalized.details === 'object' &&
    (Reflect.get(normalized.details, 'reason') === 'keychain_missing' ||
      Reflect.get(normalized.details, 'category') === 'NotFound');
  return {
    configured: false,
    confirmedConfigVersion,
    activeConfigVersion,
    boundEndpointFingerprint,
    hasBoundEndpoint,
    endpointBindingRequired: false,
    error: isMissing ? null : normalized,
  };
}
