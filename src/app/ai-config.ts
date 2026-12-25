import {
  extractActiveAiConfigVersionInfo,
  extractConfirmedAiConfigVersion,
  getIpcTransportAdapter,
  invokeAiSecretStatus,
  isTauriRuntime,
  normalizeCommandError,
} from '$lib/ipc';
import {
  invokeClearAiRuntimeConfig,
  invokeSyncAiRuntimeConfig,
  sanitizeAiError,
  type AiConfigurationReadiness,
  type AiGenerationHandle,
  type StartAiGenerationOptions,
  type StartAiGenerationParams,
} from '$stores/draft.svelte';
import {
  validateAiSettings,
  type AiSettingsState,
} from '$stores/settings.svelte';
import {
  evaluateAiConfigReadiness,
  startGuardedAiGenerationWithState,
} from './ai-config-readiness';
import { createAiConfigStateStore } from './ai-config-state';
import {
  computeAiSyncFingerprint,
  type AppAiBootstrapOutcome,
  type AppAiConfigController,
  type AppAiConfigControllerOptions,
} from './ai-config-types';

// App 级 AI 配置协同控制器（10I P0-07 / R2-NEW-P0-01）：负责请求编排、启动恢复与用户操作入口，状态机与展示类型见同目录拆分模块。

export type {
  AppAiBootstrapOutcome,
  AppAiConfigController,
  AppAiConfigControllerOptions,
  AppAiConfigState,
} from './ai-config-types';
export {
  computeAiSyncFingerprint,
  syncLocalAiConfigVersionFloor,
} from './ai-config-types';

const MAX_AI_SYNC_CONFLICT_RETRIES = 2;
const MAX_AI_CLEAR_CONFLICT_RETRIES = 1;

/**
 * 创建 App 级 AI 配置启动恢复守卫、后端权威水位协同与生成绑定控制器（R2-NEW-P0-01 / P0-07）：
 * - 启动加载设置后强校验 `load().ok`、`endpointConfirmationRequired`、`recoveryBlocked` 与 `endpointBindingRequired`；
 * - 未确认/恢复异常/旧未绑定端点凭据时严禁向后端同步默认端点，立即清空不比本次更新的本地确认绑定并携带 CAS 基线发送 `ai.config.clear`，阻断生成入口；
 * - 版本分配以最新观测到的后端权威水位为准：`clear` 携带 `expectedBaseConfigVersion` 做 CAS，若远端已被其他窗口同步更新的合法配置则绝不盲目重试清除；
 * - 同步/清除的迟到失败或成功回调按单调请求序号与版本号护栏隔离，仅允许清理不比失败请求更新的本地确认绑定（v7 确认后，v6 迟到失败绝不清空 v7 绑定）。
 */
export function createAppAiConfigController(
  options: AppAiConfigControllerOptions,
): AppAiConfigController {
  const { settings, draft } = options;
  const syncConfigFn = options.syncConfig ?? invokeSyncAiRuntimeConfig;
  const clearConfigFn = options.clearConfig ?? invokeClearAiRuntimeConfig;
  const probeSecretStatusFn = options.probeSecretStatus ?? invokeAiSecretStatus;
  const canDispatchIpcFn =
    options.canDispatchIpc ??
    (() =>
      options.syncConfig !== undefined ||
      options.clearConfig !== undefined ||
      isTauriRuntime() ||
      getIpcTransportAdapter() !== null);

  const state = createAiConfigStateStore({
    settings,
    draft,
    onStateChange: options.onStateChange,
  });

  async function clearBackendConfig(clearOptions?: {
    markRecoveryBlocked?: boolean;
    blockReason?: string | null;
    unboundCredentialOnly?: boolean;
  }): Promise<boolean> {
    state.markRecoveryBlocked(clearOptions);

    const myRequestSeq = state.nextRequestSeq();
    state.setLastSyncedFingerprint(null);

    // 捕获本次清除意图所针对的初始权威水位基线，供后端 CAS 校验及冲突分流使用（P0-07）
    const intentBaseWatermark = state.getAuthoritativeWatermark();
    let { baseVersion: currentBaseVersion, targetVersion } =
      state.allocateNextVersionFromAuthority();
    state.clearLocalConfirmedBindingIfNotNewerThan(targetVersion);
    state.setSyncInFlight(true);
    state.setSyncError(null);
    state.emitState();

    if (!canDispatchIpcFn()) {
      if (state.isLatestRequest(myRequestSeq)) {
        state.setSyncInFlight(false);
        state.setSyncError(null);
        state.emitState();
      }
      return true;
    }

    for (let attempt = 0; attempt <= MAX_AI_CLEAR_CONFLICT_RETRIES; attempt += 1) {
      try {
        const authorityResult = await clearConfigFn(
          targetVersion,
          currentBaseVersion,
        );
        const resolvedWatermark =
          authorityResult &&
          typeof authorityResult.confirmedConfigVersion === 'number'
            ? authorityResult.confirmedConfigVersion
            : targetVersion;
        const resolvedActive =
          authorityResult && authorityResult.hasActiveConfigVersionField
            ? authorityResult.activeConfigVersion
            : null;
        state.applyAuthorityObservation(resolvedWatermark, resolvedActive, true);
        state.clearLocalConfirmedBindingIfNotNewerThan(resolvedWatermark);

        if (state.isLatestRequest(myRequestSeq)) {
          state.setSyncInFlight(false);
          state.setSyncError(null);
          state.emitState();
        }
        return true;
      } catch (err) {
        const normalized =
          sanitizeAiError(normalizeCommandError(err)) ??
          normalizeCommandError(err);
        const observedWatermark = extractConfirmedAiConfigVersion(normalized);
        const observedActiveInfo = extractActiveAiConfigVersionInfo(normalized);
        if (observedWatermark !== null || observedActiveInfo.present) {
          state.applyAuthorityObservation(
            observedWatermark,
            observedActiveInfo.value,
            observedActiveInfo.present,
          );
        }

        const isLatestRequest = state.isLatestRequest(myRequestSeq);
        if (normalized.code === 'StaleState' && isLatestRequest) {
          // 远端已明确无活跃配置（activeConfigVersion === null）：清除语义已满足，同步权威水位后直接收口
          if (observedActiveInfo.present && observedActiveInfo.value === null) {
            state.clearLocalConfirmedBindingIfNotNewerThan(
              observedWatermark ?? targetVersion,
            );
            state.setSyncInFlight(false);
            state.setSyncError(null);
            state.emitState();
            return true;
          }

          // 若远端已有更新的合法活跃配置（activeConfigVersion > 本次清除基线）或活跃态未知，严禁盲目重试清掉另一窗口的新配置！
          const remoteHasNewerActive =
            !observedActiveInfo.present ||
            (observedActiveInfo.value !== null &&
              observedActiveInfo.value > intentBaseWatermark);

          if (
            !remoteHasNewerActive &&
            observedWatermark !== null &&
            attempt < MAX_AI_CLEAR_CONFLICT_RETRIES
          ) {
            const retryAlloc = state.allocateNextVersionFromAuthority();
            currentBaseVersion = retryAlloc.baseVersion;
            targetVersion = retryAlloc.targetVersion;
            continue;
          }
        }

        state.clearLocalConfirmedBindingIfNotNewerThan(targetVersion);
        if (isLatestRequest) {
          state.setSyncInFlight(false);
          state.setSyncError(normalized);
          state.emitState();
        }
        return false;
      }
    }

    return false;
  }

  async function syncRuntimeConfig(aiState: AiSettingsState): Promise<boolean> {
    if (state.isStillRecoveryBlocked()) {
      const onlyUnbound =
        !settings.endpointConfirmationRequired &&
        (settings.recoveryBlockCode === 'unbound_endpoint_credential' ||
          state.isEndpointBindingBlocked());
      await clearBackendConfig({
        markRecoveryBlocked: true,
        unboundCredentialOnly: onlyUnbound,
        blockReason:
          settings.recoveryBlockReason ??
          state.getRecoveryBlockReason() ??
          (onlyUnbound
            ? '检测到已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点）。请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定。'
            : '本地 AI 设置尚未重新确认，严禁向后端同步默认端点'),
      });
      return false;
    }

    const validation = validateAiSettings(aiState);
    if (!validation.valid) {
      await clearBackendConfig();
      return false;
    }

    const normalizedBaseUrl = aiState.baseUrl.trim();
    const normalizedModel = aiState.model.trim();
    const fingerprint = computeAiSyncFingerprint(aiState);
    state.setLastSyncedFingerprint(fingerprint);

    const myRequestSeq = state.nextRequestSeq();
    let targetVersion = state.allocateNextVersionFromAuthority().targetVersion;
    state.clearLocalConfirmedBindingIfNotNewerThan(targetVersion);
    state.setSyncInFlight(true);
    state.setSyncError(null);
    state.emitState();

    if (!canDispatchIpcFn()) {
      if (state.isLatestRequest(myRequestSeq)) {
        state.setSyncInFlight(false);
        state.emitState();
      }
      return false;
    }

    for (let attempt = 0; attempt <= MAX_AI_SYNC_CONFLICT_RETRIES; attempt += 1) {
      try {
        const authorityResult = await syncConfigFn({
          configVersion: targetVersion,
          baseUrl: normalizedBaseUrl,
          model: normalizedModel,
          systemPrompt: aiState.systemPrompt,
          charBudget: aiState.charBudget,
          includeRecentTitles: aiState.includeRecentTitles,
          recentTitleLimit: aiState.recentTitleLimit,
        });
        const resolvedVersion =
          authorityResult &&
          typeof authorityResult.confirmedConfigVersion === 'number'
            ? authorityResult.confirmedConfigVersion
            : targetVersion;
        const resolvedActive =
          authorityResult && authorityResult.hasActiveConfigVersionField
            ? authorityResult.activeConfigVersion
            : resolvedVersion;
        state.applyAuthorityObservation(resolvedVersion, resolvedActive, true);

        if (
          state.isLatestRequest(myRequestSeq) &&
          resolvedVersion >= state.getConfirmedConfigVersion() &&
          !state.isStillRecoveryBlocked() &&
          !state.isEndpointBindingBlocked()
        ) {
          state.confirmRuntimeConfig(
            resolvedVersion,
            normalizedBaseUrl,
            normalizedModel,
          );
          state.setSyncError(null);
          state.setSyncInFlight(false);
          state.emitState();
          return true;
        }
        if (state.isLatestRequest(myRequestSeq)) {
          state.setSyncInFlight(false);
        }
        state.emitState();
        return false;
      } catch (err) {
        const normalized =
          sanitizeAiError(normalizeCommandError(err)) ??
          normalizeCommandError(err);
        const observedWatermark = extractConfirmedAiConfigVersion(normalized);
        const observedActiveInfo = extractActiveAiConfigVersionInfo(normalized);
        if (observedWatermark !== null || observedActiveInfo.present) {
          state.applyAuthorityObservation(
            observedWatermark,
            observedActiveInfo.value,
            observedActiveInfo.present,
          );
        }

        const isLatestRequest = state.isLatestRequest(myRequestSeq);
        if (
          normalized.code === 'StaleState' &&
          isLatestRequest &&
          attempt < MAX_AI_SYNC_CONFLICT_RETRIES &&
          observedWatermark !== null &&
          observedWatermark >= targetVersion &&
          !state.isStillRecoveryBlocked() &&
          !state.isEndpointBindingBlocked()
        ) {
          targetVersion = state.allocateNextVersionFromAuthority().targetVersion;
          continue;
        }

        // P0-07：同步失败回调仅允许清除不比失败请求更新的本地确认绑定，绝不清空已确认的更新版本绑定（如 v7 已确认时 v6 迟到失败）
        state.clearLocalConfirmedBindingIfNotNewerThan(targetVersion);
        if (isLatestRequest) {
          state.setSyncError(normalized);
          state.setSyncInFlight(false);
          state.emitState();
        }
        return false;
      }
    }

    return false;
  }

  async function bootstrap(bootstrapOptions?: {
    isMounted?: () => boolean;
  }): Promise<AppAiBootstrapOutcome> {
    const checkMounted = bootstrapOptions?.isMounted ?? (() => true);
    const loadResult = await settings.load();
    if (!checkMounted()) {
      return { ok: false, synced: false, cleared: false };
    }

    // 10I P0-07：初始化先按 ai.secret.status 回报的后端权威水位与活跃配置版本同步基线
    state.applyAuthorityObservation(
      settings.confirmedConfigVersion,
      settings.activeConfigVersion,
      settings.hasConfirmedConfigVersionProbe,
    );

    let probeSerializationFailed = false;
    state.setProbeDetectedUnboundCredential(false);
    if (!settings.hasConfirmedConfigVersionProbe && canDispatchIpcFn()) {
      const probe = await probeSecretStatusFn();
      if (!checkMounted()) {
        return { ok: false, synced: false, cleared: false };
      }
      state.applyAuthorityObservation(
        probe.confirmedConfigVersion,
        probe.activeConfigVersion,
        true,
      );
      if (probe.error !== null && probe.error.code === 'SerializationError') {
        probeSerializationFailed = true;
      }
      if (
        probe.error === null &&
        (probe.endpointBindingRequired ||
          (probe.configured &&
            (!probe.hasBoundEndpoint || probe.boundEndpointFingerprint === null)))
      ) {
        state.setProbeDetectedUnboundCredential(true);
      }
    }
    state.setBootstrapped();

    const unboundOnly =
      !probeSerializationFailed &&
      loadResult.ok &&
      !loadResult.endpointConfirmationRequired &&
      !settings.endpointConfirmationRequired &&
      (settings.recoveryBlockCode === 'unbound_endpoint_credential' ||
        settings.endpointBindingRequired ||
        state.getProbeDetectedUnboundCredential());

    const blockedByLoad =
      !loadResult.ok ||
      loadResult.endpointConfirmationRequired ||
      loadResult.recoveryBlocked ||
      settings.endpointConfirmationRequired ||
      settings.recoveryBlocked ||
      settings.endpointBindingRequired ||
      state.getProbeDetectedUnboundCredential() ||
      probeSerializationFailed;

    if (blockedByLoad) {
      const reason = probeSerializationFailed
        ? '系统凭据状态响应格式异常（缺少有效布尔 configured 字段），已阻断自动同步与 AI 生成'
        : unboundOnly
          ? (settings.recoveryBlockReason ??
            '检测到已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点）。请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定。')
          : (settings.recoveryBlockReason ??
            loadResult.recoveryBlockReason ??
            loadResult.error ??
            '本地 AI 设置未能安全恢复，已阻断同步默认端点，请在设置中显式保存确认');
      await clearBackendConfig({
        markRecoveryBlocked: true,
        unboundCredentialOnly: unboundOnly,
        blockReason: reason,
      });
      return { ok: false, synced: false, cleared: true };
    }

    state.clearRecoveryBlocked();
    state.emitState();

    const currentFingerprint = computeAiSyncFingerprint(settings.ai);
    if (
      state.getLastSyncedFingerprint() !== currentFingerprint ||
      state.getConfirmedConfigVersion() < state.getLatestConfigVersion() ||
      state.getLatestConfigVersion() === 0
    ) {
      const synced = await syncRuntimeConfig(settings.ai);
      return { ok: synced, synced, cleared: false };
    }
    return { ok: true, synced: false, cleared: false };
  }

  async function handleUserExplicitAiSave(
    savedAi: AiSettingsState,
  ): Promise<boolean> {
    if (
      settings.endpointConfirmationRequired ||
      settings.recoveryBlocked ||
      state.isEndpointBindingBlocked()
    ) {
      const onlyUnbound =
        !settings.endpointConfirmationRequired &&
        (settings.recoveryBlockCode === 'unbound_endpoint_credential' ||
          state.isEndpointBindingBlocked());
      await clearBackendConfig({
        markRecoveryBlocked: true,
        unboundCredentialOnly: onlyUnbound,
        blockReason: settings.recoveryBlockReason,
      });
      return false;
    }
    state.clearRecoveryBlocked();
    state.emitState();
    return await syncRuntimeConfig(savedAi);
  }

  async function handleUserResetAi(resetAi: AiSettingsState): Promise<boolean> {
    // 重置默认不能绕过恢复确认态或未绑定凭据阻断；未确认时严禁向后端同步默认端点
    if (state.isStillRecoveryBlocked()) {
      await clearBackendConfig({
        markRecoveryBlocked: true,
        unboundCredentialOnly: state.getBlockedOnlyByUnboundCredential(),
        blockReason:
          settings.recoveryBlockReason ??
          state.getRecoveryBlockReason() ??
          '恢复默认端点后尚未显式保存确认，已阻止向后端同步默认端点',
      });
      return false;
    }
    return await syncRuntimeConfig(resetAi);
  }

  async function handleUserApiKeyChange(): Promise<boolean> {
    // 端点未确认或凭据仍未绑定端点时均不得顺带向后端同步未经确认的默认端点；
    // 若原仅因旧凭据未绑定而阻断且用户刚重新保存密钥建立了有效绑定，则自动解除阻断并同步当前已确认端点
    if (state.isStillRecoveryBlocked()) {
      await clearBackendConfig({
        markRecoveryBlocked: true,
        unboundCredentialOnly: state.getBlockedOnlyByUnboundCredential(),
        blockReason:
          settings.recoveryBlockReason ??
          state.getRecoveryBlockReason() ??
          'AI 端点尚未在设置中显式保存确认，已阻止向后端同步默认端点',
      });
      return false;
    }
    return await syncRuntimeConfig(settings.ai);
  }

  function evaluateReadiness(): AiConfigurationReadiness {
    return evaluateAiConfigReadiness(state, settings, draft);
  }

  function startGuardedAiGeneration(
    params: StartAiGenerationParams,
    genOptions?: StartAiGenerationOptions,
  ): AiGenerationHandle {
    return startGuardedAiGenerationWithState(state, settings, draft, params, genOptions);
  }

  return {
    getState: state.snapshotState,
    getLastSyncedFingerprint: state.getLastSyncedFingerprint,
    raiseVersionFloor: state.raiseVersionFloor,
    bootstrap,
    clearBackendConfig,
    syncRuntimeConfig,
    handleUserExplicitAiSave,
    handleUserResetAi,
    handleUserApiKeyChange,
    evaluateReadiness,
    startGuardedAiGeneration,
  };
}
