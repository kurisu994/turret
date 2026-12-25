// App 级 AI 配置协同的公共类型、状态快照接口与版本/指纹纯函数。
import type {
  AiConfigAuthorityState,
  AiSecretStatusProbeResult,
  CommandError,
} from '$lib/ipc';
import type {
  AiConfigurationReadiness,
  AiGenerationHandle,
  AiRuntimeConfigSyncPayload,
  DraftStore,
  StartAiGenerationOptions,
  StartAiGenerationParams,
} from '$stores/draft.svelte';
import type { AiSettingsState, SettingsStore } from '$stores/settings.svelte';

/**
 * 根据 `ai.secret.status` 或后端 `StaleState` 响应中的 `details.confirmedConfigVersion`
 * 单调抬高本地 AI 配置同步版本计数器，避免重载或多窗口从 0 撞墙（10I P0-07）。
 */
export function syncLocalAiConfigVersionFloor(
  currentLatestVersion: number,
  remoteConfirmedVersion: number | null | undefined,
): number {
  if (
    typeof remoteConfirmedVersion === 'number' &&
    Number.isSafeInteger(remoteConfirmedVersion) &&
    remoteConfirmedVersion > currentLatestVersion
  ) {
    return remoteConfirmedVersion;
  }
  return currentLatestVersion;
}

/** 计算 AI 非敏感配置指纹，用于自动检测配置变化并触发单调版本同步 */
export function computeAiSyncFingerprint(aiState: AiSettingsState): string {
  return JSON.stringify({
    baseUrl: aiState.baseUrl,
    model: aiState.model,
    systemPrompt: aiState.systemPrompt,
    charBudget: aiState.charBudget,
    includeRecentTitles: aiState.includeRecentTitles,
    recentTitleLimit: aiState.recentTitleLimit,
  });
}

/** App 级 AI 运行时配置同步、恢复阻断与生成绑定状态快照（R2-NEW-P0-01 / P0-07） */
export interface AppAiConfigState {
  latestConfigVersion: number;
  authoritativeWatermark: number;
  authoritativeActiveVersion: number | null;
  confirmedConfigVersion: number;
  confirmedBaseUrl: string | null;
  confirmedModel: string | null;
  bootstrapped: boolean;
  syncInFlight: boolean;
  syncError: CommandError | null;
  recoveryBlocked: boolean;
  recoveryBlockReason: string | null;
  endpointBindingRequired: boolean;
  configConfirmed: boolean;
}

/** App 级 AI 配置控制器启动结果 */
export interface AppAiBootstrapOutcome {
  ok: boolean;
  synced: boolean;
  cleared: boolean;
}

/** App 级 AI 配置协同控制器入参 */
export interface AppAiConfigControllerOptions {
  settings: SettingsStore;
  draft: DraftStore;
  syncConfig?: (
    payload: AiRuntimeConfigSyncPayload,
  ) => Promise<AiConfigAuthorityState | void>;
  clearConfig?: (
    configVersion?: number | null,
    expectedBaseConfigVersion?: number | null,
  ) => Promise<AiConfigAuthorityState | void>;
  probeSecretStatus?: () => Promise<AiSecretStatusProbeResult>;
  canDispatchIpc?: () => boolean;
  onStateChange?: (state: AppAiConfigState) => void;
}

/** App 级 AI 配置协同控制器接口（供 App.svelte 生产运行与 10I 单测共用同一实现） */
export interface AppAiConfigController {
  getState(): AppAiConfigState;
  getLastSyncedFingerprint(): string | null;
  raiseVersionFloor(
    remoteConfirmedVersion: number | null | undefined,
    remoteActiveVersion?: number | null,
  ): void;
  bootstrap(options?: { isMounted?: () => boolean }): Promise<AppAiBootstrapOutcome>;
  clearBackendConfig(options?: {
    markRecoveryBlocked?: boolean;
    blockReason?: string | null;
    unboundCredentialOnly?: boolean;
  }): Promise<boolean>;
  syncRuntimeConfig(aiState: AiSettingsState): Promise<boolean>;
  handleUserExplicitAiSave(savedAi: AiSettingsState): Promise<boolean>;
  handleUserResetAi(resetAi: AiSettingsState): Promise<boolean>;
  handleUserApiKeyChange(): Promise<boolean>;
  evaluateReadiness(): AiConfigurationReadiness;
  startGuardedAiGeneration(
    params: StartAiGenerationParams,
    options?: StartAiGenerationOptions,
  ): AiGenerationHandle;
}
