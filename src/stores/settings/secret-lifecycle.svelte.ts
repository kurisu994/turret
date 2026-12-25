// AI 系统凭据状态探测、端点绑定元数据追踪与单调代际并发写入/清除生命周期控制器

import { extractConfirmedAiConfigVersion, type CommandErrorCode } from '$lib/ipc';
import { validateApiKeyInput } from './ai-validation';
import { normalizeAiEndpointFingerprint, validateBaseUrl } from './base-url';
import { classifySecretAdapterError } from './redaction';
import type {
  ApiKeyActionResult,
  SecretAdapter,
  SecretMetadataSnapshot,
} from './types';

/** 凭据生命周期子控制器所需的最小外部依赖 */
export interface SettingsSecretLifecycleDeps {
  secrets: SecretAdapter;
  keychainAccount: string;
  getAiBaseUrl: () => string;
  getApiKeyConfigured: () => boolean;
  setApiKeyConfigured: (configured: boolean) => void;
  /** 由恢复阻断状态判定当前是否允许在保存密钥时绑定端点指纹 */
  canBindEndpointByRecoveryState: () => boolean;
  /** 当成功建立端点绑定或清除密钥时，解除旧未绑定凭据阻断 */
  onUnboundCredentialResolved: () => void;
  /** 凭据变更成功后通知主 Store 记录最近保存分区与时间戳 */
  onSecretSaved: () => void;
}

/**
 * 创建 AI API Key 系统凭据生命周期控制器：
 * - 严禁在前端内存保留明文密钥，仅追踪布尔配置态与非敏感端点绑定元数据；
 * - 通过单调代际计数器与操作序号彻底阻断状态探测与保存/清除之间的正向、反向并发竞态；
 * - 所有凭据适配器异常统一走受控脱敏分类。
 */
export function createSettingsSecretLifecycle(deps: SettingsSecretLifecycleDeps) {
  let apiKeyError = $state<string | null>(null);
  let apiKeyErrorCode = $state<CommandErrorCode | null>(null);
  let inFlightKeyOps = $state<number>(0);
  let confirmedConfigVersion = $state<number>(0);
  let activeConfigVersion = $state<number | null>(null);
  let hasConfirmedConfigVersionProbe = $state<boolean>(false);
  let hasSecretMetadataProbe = $state<boolean>(false);
  let boundEndpointFingerprint = $state<string | null>(null);
  let hasBoundEndpoint = $state<boolean>(false);
  let endpointBindingRequiredMeta = $state<boolean>(false);

  // 凭据变更序号与共享单调代际计数器：保存/清除在启动与完成时均递增代际，彻底阻断正向与反向竞态
  let secretMutationSeq = 0;
  let secretGeneration = 0;
  let refreshStatusSeq = 0;

  const isKeyOperationPending = $derived<boolean>(inFlightKeyOps > 0);
  const apiKeyUnavailable = $derived<boolean>(apiKeyErrorCode === 'NotImplemented');

  const endpointBindingMismatch = $derived.by<boolean>(() => {
    if (boundEndpointFingerprint === null) {
      return false;
    }
    const currentFingerprint = normalizeAiEndpointFingerprint(deps.getAiBaseUrl());
    return (
      currentFingerprint === null || currentFingerprint !== boundEndpointFingerprint
    );
  });

  const endpointBindingRequired = $derived.by<boolean>(() => {
    if (!deps.getApiKeyConfigured() || !hasSecretMetadataProbe) {
      return false;
    }
    return (
      endpointBindingRequiredMeta ||
      !hasBoundEndpoint ||
      boundEndpointFingerprint === null
    );
  });

  /** 将后端返回的非敏感凭据元数据同步到本地绑定字段 */
  function applyObservedMetadata(observedMetadata: SecretMetadataSnapshot): void {
    hasSecretMetadataProbe = true;
    boundEndpointFingerprint = observedMetadata.boundEndpointFingerprint;
    hasBoundEndpoint = observedMetadata.hasBoundEndpoint;
    activeConfigVersion = observedMetadata.activeConfigVersion ?? null;
    endpointBindingRequiredMeta =
      observedMetadata.endpointBindingRequired ??
      (observedMetadata.configured && !observedMetadata.hasBoundEndpoint);
  }

  /** 仅查询系统凭据库非敏感元数据配置态（零明文密钥读取，受单调代际防护，并同步记录 confirmedConfigVersion 与绑定端点指纹） */
  async function refreshApiKeyStatus(): Promise<boolean> {
    const observedGeneration = secretGeneration;
    const currentRefreshSeq = ++refreshStatusSeq;
    const supportsVersionProbe =
      typeof deps.secrets.getLastConfirmedConfigVersion === 'function';
    const supportsMetadataProbe =
      typeof deps.secrets.getLastSecretMetadata === 'function';

    try {
      const configured = Boolean(await deps.secrets.hasApiKey(deps.keychainAccount));
      const observedVersion = supportsVersionProbe
        ? (deps.secrets.getLastConfirmedConfigVersion?.() ?? null)
        : null;
      const observedMetadata = supportsMetadataProbe
        ? (deps.secrets.getLastSecretMetadata?.() ?? null)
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
        deps.setApiKeyConfigured(configured);
        if (observedMetadata !== null) {
          applyObservedMetadata(observedMetadata);
        }
        apiKeyError = null;
        apiKeyErrorCode = null;
      }
      return deps.getApiKeyConfigured();
    } catch (err) {
      const observedVersion =
        (supportsVersionProbe
          ? (deps.secrets.getLastConfirmedConfigVersion?.() ?? null)
          : null) ?? extractConfirmedAiConfigVersion(err);
      const observedMetadata = supportsMetadataProbe
        ? (deps.secrets.getLastSecretMetadata?.() ?? null)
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
          deps.setApiKeyConfigured(false);
        }
        if (observedMetadata !== null) {
          applyObservedMetadata(observedMetadata);
        }
        apiKeyError = classified.message;
        apiKeyErrorCode = classified.code;
      }
      return deps.getApiKeyConfigured();
    }
  }

  /** 校验并将 API Key 写入系统凭据适配器；Store 内绝不保留明文密钥，异常统一受控脱敏 */
  async function saveApiKey(rawKey: string): Promise<ApiKeyActionResult> {
    const validationError = validateApiKeyInput(rawKey);
    if (validationError !== null) {
      apiKeyError = validationError;
      apiKeyErrorCode = 'InvalidInput';
      return {
        ok: false,
        configured: deps.getApiKeyConfigured(),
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
    const currentBaseUrl = deps.getAiBaseUrl();
    const canBindCurrentEndpoint =
      deps.canBindEndpointByRecoveryState() && validateBaseUrl(currentBaseUrl) === null;
    const confirmedBaseUrl = canBindCurrentEndpoint ? currentBaseUrl.trim() : undefined;
    const supportsMetadataProbe =
      typeof deps.secrets.getLastSecretMetadata === 'function';

    try {
      await deps.secrets.setApiKey(
        deps.keychainAccount,
        rawKey.trim(),
        confirmedBaseUrl !== undefined ? { baseUrl: confirmedBaseUrl } : undefined,
      );
      secretGeneration += 1;
      if (myMutationSeq === secretMutationSeq) {
        deps.setApiKeyConfigured(true);
        if (confirmedBaseUrl !== undefined) {
          const nextFingerprint = normalizeAiEndpointFingerprint(confirmedBaseUrl);
          boundEndpointFingerprint = nextFingerprint;
          hasBoundEndpoint = nextFingerprint !== null;
          endpointBindingRequiredMeta = !hasBoundEndpoint;
          if (hasBoundEndpoint) {
            deps.onUnboundCredentialResolved();
          }
        } else if (supportsMetadataProbe) {
          boundEndpointFingerprint = null;
          hasBoundEndpoint = false;
          endpointBindingRequiredMeta = true;
        }
        apiKeyError = null;
        apiKeyErrorCode = null;
        deps.onSecretSaved();
      }
      return {
        ok: true,
        configured: deps.getApiKeyConfigured(),
        error: null,
      };
    } catch (err) {
      secretGeneration += 1;
      const classified = classifySecretAdapterError(err, 'save');
      if (myMutationSeq === secretMutationSeq) {
        if (classified.code === 'NotImplemented') {
          deps.setApiKeyConfigured(false);
        } else if (supportsMetadataProbe) {
          // 同步后端 fail-closed 状态：凭据更新异常后失效旧绑定，防止陈旧前端状态误判已就绪
          const observedMeta = deps.secrets.getLastSecretMetadata?.() ?? null;
          if (observedMeta !== null) {
            hasSecretMetadataProbe = true;
            deps.setApiKeyConfigured(observedMeta.configured);
            boundEndpointFingerprint = observedMeta.boundEndpointFingerprint;
            hasBoundEndpoint = observedMeta.hasBoundEndpoint;
            endpointBindingRequiredMeta =
              observedMeta.endpointBindingRequired ??
              (observedMeta.configured && !observedMeta.hasBoundEndpoint);
          } else {
            deps.setApiKeyConfigured(false);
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
        configured: deps.getApiKeyConfigured(),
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
      await deps.secrets.clearApiKey(deps.keychainAccount);
      secretGeneration += 1;
      if (myMutationSeq === secretMutationSeq) {
        deps.setApiKeyConfigured(false);
        boundEndpointFingerprint = null;
        hasBoundEndpoint = false;
        endpointBindingRequiredMeta = false;
        deps.onUnboundCredentialResolved();
        apiKeyError = null;
        apiKeyErrorCode = null;
        deps.onSecretSaved();
      }
      return {
        ok: true,
        configured: deps.getApiKeyConfigured(),
        error: null,
      };
    } catch (err) {
      secretGeneration += 1;
      const classified = classifySecretAdapterError(err, 'clear');
      if (myMutationSeq === secretMutationSeq) {
        if (classified.code === 'NotImplemented') {
          deps.setApiKeyConfigured(false);
        }
        apiKeyError = classified.message;
        apiKeyErrorCode = classified.code;
      }
      return {
        ok: false,
        configured: deps.getApiKeyConfigured(),
        error: classified.message,
        code: classified.code,
      };
    } finally {
      inFlightKeyOps = Math.max(0, inFlightKeyOps - 1);
    }
  }

  /** 清除凭据分区错误提示与错误码 */
  function clearErrors(): void {
    apiKeyError = null;
    apiKeyErrorCode = null;
  }

  return {
    get apiKeyError() {
      return apiKeyError;
    },
    get apiKeyErrorCode() {
      return apiKeyErrorCode;
    },
    get apiKeyUnavailable() {
      return apiKeyUnavailable;
    },
    get isKeyOperationPending() {
      return isKeyOperationPending;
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
    refreshApiKeyStatus,
    saveApiKey,
    clearApiKey,
    clearErrors,
  };
}

export type SettingsSecretLifecycle = ReturnType<typeof createSettingsSecretLifecycle>;
