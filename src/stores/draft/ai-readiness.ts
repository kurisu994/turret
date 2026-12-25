// AI 配置就绪评估与端点绑定错误指引

import { classifyAiEndpointBindingError } from '$lib/ipc';
import type { AiSettingsState } from '$stores/settings.svelte';
import { validateBaseUrl, validateModel } from '$stores/settings.svelte';
import type { AppError } from './types';
import type { AiConfigurationReadiness } from './ai-types';

/** 为后端 AI 生成错误提供可理解、可操作的中文指引（R2-NEW-P0-01：重点识别未绑定端点与端点不一致拒绝错误） */
export function getAiErrorGuidance(error: AppError | null): string | null {
  const bindingError = classifyAiEndpointBindingError(error);
  if (bindingError === 'missing') {
    return '已保存的 API Key 尚未绑定 AI 端点，已拒绝生成（绝不静默回落默认端点）。请前往设置页核对 Base URL 并重新保存 API Key 以建立端点绑定。';
  }
  if (bindingError === 'mismatch') {
    return '当前 AI Base URL 与已保存凭据绑定的端点不一致，已拒绝生成。请前往设置页核对端点并重新保存 API Key。';
  }
  return null;
}

/** 基于真实 AI 设置与凭据就绪状态评估是否允许启用 AI 生成入口（P0-04 / R2-NEW-P0-01，绝不静默回退默认外部服务） */
export function evaluateAiConfigurationReadiness(
  aiSettings:
    | Pick<AiSettingsState, 'baseUrl' | 'model' | 'apiKeyConfigured'>
    | null
    | undefined,
  options?: {
    apiKeyUnavailable?: boolean;
    apiKeyError?: string | null;
    endpointBindingRequired?: boolean;
    endpointBindingMismatch?: boolean;
  },
): AiConfigurationReadiness {
  if (aiSettings === null || aiSettings === undefined) {
    return {
      configured: false,
      reason: '尚未加载 AI 配置，请先在设置中完成端点、模型与 API Key 配置',
    };
  }
  const baseUrlErr = validateBaseUrl(aiSettings.baseUrl);
  if (baseUrlErr !== null) {
    return {
      configured: false,
      reason: `AI 接口地址未就绪：${baseUrlErr}`,
    };
  }
  const modelErr = validateModel(aiSettings.model);
  if (modelErr !== null) {
    return {
      configured: false,
      reason: `AI 模型未就绪：${modelErr}`,
    };
  }
  if (options?.apiKeyUnavailable === true) {
    const customErr = options.apiKeyError?.trim();
    return {
      configured: false,
      reason:
        customErr && customErr.length > 0
          ? customErr
          : '系统凭据库当前不可用，API Key 未就绪，已禁用 AI 生成',
    };
  }
  if (!aiSettings.apiKeyConfigured) {
    return {
      configured: false,
      reason: '尚未配置 AI API Key，请先在设置中保存凭据后再生成',
    };
  }
  if (options?.endpointBindingRequired === true) {
    return {
      configured: false,
      reason:
        '已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点），请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定',
    };
  }
  if (options?.endpointBindingMismatch === true) {
    return {
      configured: false,
      reason:
        '当前 AI Base URL 与已保存凭据绑定的端点不一致，已阻止生成，请在设置中重新保存该端点对应的 API Key',
    };
  }
  return {
    configured: true,
    reason: null,
  };
}
