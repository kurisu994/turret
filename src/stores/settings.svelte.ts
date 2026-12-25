// General 与 AI 设置状态模块入口（保持原有具名导出）

export * from './settings/types';
export {
  hasControlCharacters,
  hasDisallowedMultilineControlChars,
  normalizeKeychainAccount,
  parseStrictIntegerInput,
  validateGitPath,
  validateExternalToolPath,
  validateGeneralSettings,
  isLoopbackHostname,
} from './settings/general-validation';
export * from './settings/base-url';
export * from './settings/ai-validation';
export {
  validatePersistedSettingsPayload,
  toPersistedSettingsPayload,
  serializePersistedSettings,
  parsePersistedSettingsPayload,
} from './settings/persistence';
export {
  redactSecretFromMessage,
  classifySecretAdapterError,
} from './settings/redaction';
export type { SecretErrorClassification } from './settings/redaction';
export {
  createMemoryStorageAdapter,
  createDefaultStorageAdapter,
  createIpcSecretAdapter,
  createUnavailableSecretAdapter,
  defaultSecretAdapter,
} from './settings/adapters';
export * from './settings/store.svelte';
export * from './settings/form-controllers.svelte';
