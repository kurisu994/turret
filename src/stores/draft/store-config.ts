// 草稿 Store 初始化配置归一化与终态帧宽限计算

import { DEFAULT_TERMINAL_FRAME_GRACE_MS, type AiConfirmedConfigBinding } from './types';


export function normalizeConfirmedAiConfigBinding(
  binding: AiConfirmedConfigBinding | null | undefined,
): AiConfirmedConfigBinding | null {
  if (binding === null || binding === undefined || typeof binding !== 'object') {
    return null;
  }
  const { configVersion, expectedBaseUrl, expectedModel } = binding;
  if (
    typeof configVersion !== 'number' ||
    !Number.isSafeInteger(configVersion) ||
    configVersion < 1 ||
    typeof expectedBaseUrl !== 'string' ||
    expectedBaseUrl.trim().length === 0 ||
    typeof expectedModel !== 'string' ||
    expectedModel.trim().length === 0
  ) {
    return null;
  }
  return {
    configVersion,
    expectedBaseUrl: expectedBaseUrl.trim(),
    expectedModel: expectedModel.trim(),
  };
}


export function resolveTerminalFrameGraceMs(
  overrideMs: number | undefined,
  fallbackMs: number,
): number {
  const candidate = overrideMs !== undefined ? overrideMs : fallbackMs;
  if (typeof candidate === 'number' && Number.isFinite(candidate) && candidate >= 0) {
    return Math.floor(candidate);
  }
  return DEFAULT_TERMINAL_FRAME_GRACE_MS;
}
