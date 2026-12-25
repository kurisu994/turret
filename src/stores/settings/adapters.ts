// 设置本地存储适配器与系统凭据 IPC 适配器

import {
  IPC_COMMANDS,
  invokeAiSecretStatus,
  invokeCommand,
  normalizeCommandError,
} from '$lib/ipc';
import { validateApiKeyInput } from './ai-validation';
import {
  normalizeAiEndpointFingerprint,
  validateBaseUrl,
} from './base-url';
import { normalizeKeychainAccount } from './general-validation';
import { isPlainRecord } from './guards';
import {
  SECRET_ERROR_MESSAGES,
  classifySecretAdapterError,
  formatUnknownError,
} from './redaction';
import {
  KEYCHAIN_SERVICE_ID,
  SecretAdapterError,
  type MemoryStorageAdapter,
  type SecretAdapter,
  type SecretMetadataSnapshot,
  type SecretSetOptions,
  type StorageAdapter,
} from './types';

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
