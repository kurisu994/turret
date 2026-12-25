// App 级 AI 配置就绪判定与受保护生成入口（10I P0-07 / R2-NEW-P0-01）。
import {
  evaluateAiConfigurationReadiness,
  type AiConfigurationReadiness,
  type AiGenerationHandle,
  type DraftStore,
  type StartAiGenerationOptions,
  type StartAiGenerationParams,
} from '$stores/draft.svelte';
import type { SettingsStore } from '$stores/settings.svelte';
import type { AiConfigStateStore } from './ai-config-state';

/** 依据恢复阻断、端点绑定、同步状态与确认版本计算 AI 生产配置就绪态 */
export function evaluateAiConfigReadiness(
  state: AiConfigStateStore,
  settings: SettingsStore,
  draft: DraftStore,
): AiConfigurationReadiness {
  if (state.isStillRecoveryBlocked()) {
    return {
      configured: false,
      reason:
        settings.recoveryBlockReason ??
        state.getRecoveryBlockReason() ??
        '本地 AI 设置未能安全恢复或端点尚未确认，已阻止 AI 生成，请在设置中核对 Base URL 并显式保存确认',
    };
  }
  if (state.isEndpointBindingBlocked()) {
    return {
      configured: false,
      reason:
        '已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点），请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定',
    };
  }
  if (settings.endpointBindingMismatch) {
    return {
      configured: false,
      reason:
        '当前 AI Base URL 与已保存凭据绑定的端点不一致，已阻止生成，请在设置中重新保存该端点对应的 API Key',
    };
  }
  const latestConfigVersion = state.getLatestConfigVersion();
  const confirmedConfigVersion = state.getConfirmedConfigVersion();
  const confirmedBaseUrl = state.getConfirmedBaseUrl();
  const confirmedModel = state.getConfirmedModel();
  const syncInFlight = state.getSyncInFlight();
  const syncError = state.getSyncError();
  const base = evaluateAiConfigurationReadiness(settings.ai, {
    apiKeyUnavailable: settings.apiKeyUnavailable,
    apiKeyError: settings.apiKeyError,
    endpointBindingRequired: state.isEndpointBindingBlocked(),
    endpointBindingMismatch: settings.endpointBindingMismatch,
  });
  if (!base.configured) {
    return base;
  }
  if (syncInFlight) {
    return {
      configured: false,
      reason: '正在向后端同步最新 AI 配置，待确认完成后即可生成',
    };
  }
  if (syncError !== null) {
    return {
      configured: false,
      reason: `AI 配置同步到后端失败（[${syncError.code}] ${syncError.message}），已阻止使用旧配置生成`,
    };
  }
  const binding = draft.confirmedAiConfigBinding;
  const expectedBaseUrl = settings.ai.baseUrl.trim();
  const expectedModel = settings.ai.model.trim();
  const isConfirmed =
    latestConfigVersion > 0 &&
    confirmedConfigVersion === latestConfigVersion &&
    confirmedBaseUrl === expectedBaseUrl &&
    confirmedModel === expectedModel &&
    binding !== null &&
    binding.configVersion === confirmedConfigVersion &&
    binding.expectedBaseUrl === expectedBaseUrl &&
    binding.expectedModel === expectedModel;
  if (!isConfirmed) {
    return {
      configured: false,
      reason: '最新 AI 配置尚未获得后端确认，已阻止生成，请保存设置后重试',
    };
  }
  return base;
}

/** 在配置确认与端点绑定同时成立时才发起 AI 生成，否则返回统一拒绝结果 */
export function startGuardedAiGenerationWithState(
  state: AiConfigStateStore,
  settings: SettingsStore,
  draft: DraftStore,
  params: StartAiGenerationParams,
  genOptions?: StartAiGenerationOptions,
): AiGenerationHandle {
  const readiness = evaluateAiConfigReadiness(state, settings, draft);
  const binding = draft.confirmedAiConfigBinding;
  if (!readiness.configured || binding === null) {
    const unboundBlocked = state.isEndpointBindingBlocked();
    return {
      started: false,
      skipReason: 'invalid_params',
      request: null,
      identity: null,
      done: Promise.resolve({
        requestId: null,
        operationId: null,
        terminal: 'rejected',
        reason: null,
        error: {
          code: unboundBlocked ? 'AuthFailed' : 'InvalidInput',
          message:
            readiness.reason ??
            'AI 配置尚未确认，已阻止发起提交信息生成',
          retryable: false,
          details: {
            reason: unboundBlocked
              ? 'ai_endpoint_binding_missing'
              : state.isStillRecoveryBlocked()
                ? 'ai_endpoint_confirmation_required'
                : 'ai_config_unconfirmed',
          },
        },
        subject: draft.subject,
        body: draft.body,
      }),
    };
  }

  return draft.startAiGeneration(
    {
      ...params,
      configVersion: binding.configVersion,
      expectedBaseUrl: binding.expectedBaseUrl,
      expectedModel: binding.expectedModel,
    },
    genOptions,
  );
}
