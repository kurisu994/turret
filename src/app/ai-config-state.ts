// App 级 AI 配置状态机：版本水位、确认绑定、恢复阻断与单调清理护栏（10I P0-07 / R2-NEW-P0-01）。
import type { CommandError } from '$lib/ipc';
import {
  syncDispatchedAiConfigVersionFloor,
  type DraftStore,
} from '$stores/draft.svelte';
import type { SettingsStore } from '$stores/settings.svelte';
import {
  syncLocalAiConfigVersionFloor,
  type AppAiConfigState,
} from './ai-config-types';

/** AI 配置状态机依赖 */
export interface AiConfigStateStoreOptions {
  settings: SettingsStore;
  draft: DraftStore;
  onStateChange?: (state: AppAiConfigState) => void;
}

/** 创建 App 级 AI 配置内部状态机与状态快照投影 */
export function createAiConfigStateStore(options: AiConfigStateStoreOptions) {
  const { settings, draft } = options;

  let latestConfigVersion = 0;
  let authoritativeWatermark = 0;
  let authoritativeActiveVersion: number | null = null;
  let confirmedConfigVersion = 0;
  let confirmedBaseUrl: string | null = null;
  let confirmedModel: string | null = null;
  let bootstrapped = false;
  let syncInFlight = false;
  let syncError: CommandError | null = null;
  let recoveryBlocked = false;
  let recoveryBlockReason: string | null = null;
  let blockedAtAiSaveRevision = -1;
  let blockedOnlyByUnboundCredential = false;
  let probeDetectedUnboundCredential = false;
  let lastSyncedFingerprint: string | null = null;
  let latestRequestSeq = 0;

  function isEndpointBindingBlocked(): boolean {
    if (settings.endpointBindingRequired) {
      return true;
    }
    if (probeDetectedUnboundCredential) {
      if (!settings.ai.apiKeyConfigured || settings.hasBoundEndpoint) {
        probeDetectedUnboundCredential = false;
        return false;
      }
      return true;
    }
    return false;
  }

  function isStillRecoveryBlocked(): boolean {
    if (settings.endpointConfirmationRequired || settings.recoveryBlocked) {
      if (!recoveryBlocked || blockedAtAiSaveRevision < 0) {
        blockedAtAiSaveRevision = settings.aiSaveRevision;
      }
      recoveryBlocked = true;
      blockedOnlyByUnboundCredential =
        !settings.endpointConfirmationRequired &&
        settings.recoveryBlockCode === 'unbound_endpoint_credential';
      recoveryBlockReason =
        settings.recoveryBlockReason ??
        recoveryBlockReason ??
        '本地 AI 设置未能安全恢复，端点尚未重新确认，已阻断同步默认端点与 AI 生成';
      return true;
    }
    if (isEndpointBindingBlocked()) {
      if (!recoveryBlocked) {
        blockedOnlyByUnboundCredential = true;
      }
      recoveryBlocked = true;
      recoveryBlockReason =
        settings.recoveryBlockReason ??
        recoveryBlockReason ??
        '检测到已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点）。请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定。';
      return true;
    }
    if (recoveryBlocked) {
      if (blockedOnlyByUnboundCredential) {
        recoveryBlocked = false;
        recoveryBlockReason = null;
        blockedAtAiSaveRevision = -1;
        blockedOnlyByUnboundCredential = false;
        return false;
      }
      if (
        blockedAtAiSaveRevision >= 0 &&
        settings.aiSaveRevision > blockedAtAiSaveRevision
      ) {
        recoveryBlocked = false;
        recoveryBlockReason = null;
        blockedAtAiSaveRevision = -1;
        return false;
      }
      return true;
    }
    return false;
  }

  function snapshotState(): AppAiConfigState {
    const blockedNow = isStillRecoveryBlocked();
    const bindingRequiredNow = isEndpointBindingBlocked();
    const confirmedNow =
      !blockedNow &&
      !bindingRequiredNow &&
      !settings.endpointBindingMismatch &&
      latestConfigVersion > 0 &&
      confirmedConfigVersion === latestConfigVersion &&
      confirmedBaseUrl !== null &&
      confirmedModel !== null &&
      syncError === null &&
      !syncInFlight;
    return {
      latestConfigVersion,
      authoritativeWatermark,
      authoritativeActiveVersion,
      confirmedConfigVersion,
      confirmedBaseUrl,
      confirmedModel,
      bootstrapped,
      syncInFlight,
      syncError,
      recoveryBlocked: blockedNow,
      recoveryBlockReason: blockedNow
        ? (settings.recoveryBlockReason ?? recoveryBlockReason)
        : null,
      endpointBindingRequired: bindingRequiredNow,
      configConfirmed: confirmedNow,
    };
  }

  function emitState(): void {
    options.onStateChange?.(snapshotState());
  }

  function clearLocalConfirmedBinding(): void {
    confirmedConfigVersion = 0;
    confirmedBaseUrl = null;
    confirmedModel = null;
    draft.setConfirmedAiConfigBinding(null);
  }

  /** 仅当当前已确认绑定不比指定请求版本更新时才清理，杜绝迟到旧回调清空新确认绑定（P0-07） */
  function clearLocalConfirmedBindingIfNotNewerThan(requestVersion: number): void {
    const binding = draft.confirmedAiConfigBinding;
    const currentConfirmed = Math.max(
      confirmedConfigVersion,
      binding?.configVersion ?? 0,
    );
    if (currentConfirmed > requestVersion) {
      return;
    }
    clearLocalConfirmedBinding();
  }

  function applyAuthorityObservation(
    remoteConfirmedVersion: number | null | undefined,
    remoteActiveVersion?: number | null,
    hasActiveField = false,
  ): void {
    const prevWatermark = authoritativeWatermark;
    if (
      typeof remoteConfirmedVersion === 'number' &&
      Number.isSafeInteger(remoteConfirmedVersion) &&
      remoteConfirmedVersion >= authoritativeWatermark
    ) {
      authoritativeWatermark = remoteConfirmedVersion;
      if (
        hasActiveField &&
        (remoteConfirmedVersion > prevWatermark || remoteActiveVersion !== undefined)
      ) {
        authoritativeActiveVersion = remoteActiveVersion ?? null;
      }
    } else if (
      hasActiveField &&
      (remoteConfirmedVersion === null || remoteConfirmedVersion === undefined) &&
      remoteActiveVersion !== undefined
    ) {
      authoritativeActiveVersion = remoteActiveVersion;
    }

    const raised = syncLocalAiConfigVersionFloor(
      latestConfigVersion,
      remoteConfirmedVersion,
    );
    if (raised > latestConfigVersion) {
      latestConfigVersion = raised;
      syncDispatchedAiConfigVersionFloor(raised);
    }
  }

  function allocateNextVersionFromAuthority(): {
    baseVersion: number;
    targetVersion: number;
  } {
    const baseVersion = authoritativeWatermark;
    const nextVersion =
      Math.max(authoritativeWatermark, latestConfigVersion, 0) + 1;
    latestConfigVersion = nextVersion;
    syncDispatchedAiConfigVersionFloor(nextVersion);
    return { baseVersion, targetVersion: nextVersion };
  }

  function markRecoveryBlocked(clearOptions?: {
    markRecoveryBlocked?: boolean;
    blockReason?: string | null;
    unboundCredentialOnly?: boolean;
  }): void {
    if (clearOptions?.markRecoveryBlocked === true) {
      recoveryBlocked = true;
      blockedOnlyByUnboundCredential =
        clearOptions.unboundCredentialOnly === true &&
        !settings.endpointConfirmationRequired;
      recoveryBlockReason =
        clearOptions.blockReason ??
        settings.recoveryBlockReason ??
        recoveryBlockReason ??
        'AI 端点尚未重新确认，已清除后端配置并阻断生成';
      blockedAtAiSaveRevision = settings.aiSaveRevision;
    }
  }

  function clearRecoveryBlocked(): void {
    recoveryBlocked = false;
    recoveryBlockReason = null;
    blockedAtAiSaveRevision = -1;
    blockedOnlyByUnboundCredential = false;
  }

  function confirmRuntimeConfig(
    resolvedVersion: number,
    baseUrl: string,
    model: string,
  ): void {
    confirmedConfigVersion = resolvedVersion;
    confirmedBaseUrl = baseUrl;
    confirmedModel = model;
    draft.setConfirmedAiConfigBinding({
      configVersion: resolvedVersion,
      expectedBaseUrl: baseUrl,
      expectedModel: model,
    });
  }

  return {
    isEndpointBindingBlocked,
    isStillRecoveryBlocked,
    snapshotState,
    emitState,
    clearLocalConfirmedBinding,
    clearLocalConfirmedBindingIfNotNewerThan,
    applyAuthorityObservation,
    raiseVersionFloor(
      remoteConfirmedVersion: number | null | undefined,
      remoteActiveVersion?: number | null,
    ): void {
      applyAuthorityObservation(
        remoteConfirmedVersion,
        remoteActiveVersion,
        remoteActiveVersion !== undefined,
      );
    },
    allocateNextVersionFromAuthority,
    markRecoveryBlocked,
    clearRecoveryBlocked,
    confirmRuntimeConfig,
    nextRequestSeq: () => ++latestRequestSeq,
    isLatestRequest: (requestSeq: number) => requestSeq === latestRequestSeq,
    setBootstrapped: () => {
      bootstrapped = true;
    },
    setSyncInFlight: (next: boolean) => {
      syncInFlight = next;
    },
    setSyncError: (next: CommandError | null) => {
      syncError = next;
    },
    setLastSyncedFingerprint: (next: string | null) => {
      lastSyncedFingerprint = next;
    },
    getLastSyncedFingerprint: () => lastSyncedFingerprint,
    setProbeDetectedUnboundCredential: (next: boolean) => {
      probeDetectedUnboundCredential = next;
    },
    getProbeDetectedUnboundCredential: () => probeDetectedUnboundCredential,
    getLatestConfigVersion: () => latestConfigVersion,
    getAuthoritativeWatermark: () => authoritativeWatermark,
    getConfirmedConfigVersion: () => confirmedConfigVersion,
    getConfirmedBaseUrl: () => confirmedBaseUrl,
    getConfirmedModel: () => confirmedModel,
    getSyncInFlight: () => syncInFlight,
    getSyncError: () => syncError,
    getRecoveryBlockReason: () => recoveryBlockReason,
    getBlockedOnlyByUnboundCredential: () => blockedOnlyByUnboundCredential,
  };
}

export type AiConfigStateStore = ReturnType<typeof createAiConfigStateStore>;
