// 草稿 Store 初始化配置归一化与终态帧宽限计算

import type { HeadKind } from '$lib/ipc';
import type { AiCancelErrorCallback, AiGenerationTransport } from './ai-types';
import { defaultAiGenerationTransport } from './ipc-adapter';
import { isFiniteNumber, normalizeOid } from './primitives';
import {
  DEFAULT_DRAFT_WINDOW_ID,
  DEFAULT_TERMINAL_FRAME_GRACE_MS,
  MAX_AI_REQUEST_TERMINALS,
  MAX_SEEN_REQUEST_IDS,
  type AiConfirmedConfigBinding,
  type AmendBaselineLoader,
  type CreateDraftStoreOptions,
  type SnapshotApplier,
  type SnapshotRefresher,
} from './types';

/** 归一化后的 DraftStore 初始化配置 */
export interface NormalizedDraftStoreConfig {
  initialRepoId: string | null;
  initialIndexVersion: number | null;
  hasInitialHeadOid: boolean;
  initialHeadOid: string | null;
  initialHeadKind: HeadKind | null;
  initialWindowId: string;
  initialSubject: string;
  initialBody: string;
  initialDraftRevision: number;
  defaultRefreshSnapshot: SnapshotRefresher | null;
  defaultOnSnapshotRefreshed: SnapshotApplier | null;
  defaultAmendBaselineLoader: AmendBaselineLoader | null;
  defaultAiTransport: AiGenerationTransport;
  defaultOnCancelError: AiCancelErrorCallback | null;
  maxRequestHistory: number;
  maxSeenRequestIds: number;
  defaultTerminalFrameGraceMs: number;
  initialConfirmedAiConfigBinding: AiConfirmedConfigBinding | null;
}

/** 校验并归一化已确认 AI 配置绑定（缺省或非法字段返回 null） */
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

/** 解析终态 Channel 帧宽限等待时长（毫秒） */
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

/** 将 `createDraftStore` 的灵活入参统一归一化为确定性只读配置对象 */
export function normalizeCreateDraftStoreOptions(
  initial?: string | null | CreateDraftStoreOptions,
): NormalizedDraftStoreConfig {
  const optionsObj =
    typeof initial === 'object' && initial !== null ? initial : undefined;
  const initialRepoId =
    typeof initial === 'string' || initial === null
      ? initial
      : (optionsObj?.repoId ?? null);
  const hasInitialHeadOid = optionsObj?.headOid !== undefined;
  const initialHeadOid = hasInitialHeadOid ? normalizeOid(optionsObj.headOid) : null;
  const initialWindowId =
    typeof optionsObj?.windowId === 'string' && optionsObj.windowId.trim().length > 0
      ? optionsObj.windowId.trim()
      : DEFAULT_DRAFT_WINDOW_ID;
  const initialDraftRevision =
    optionsObj?.initialDraftRevision !== undefined &&
    isFiniteNumber(optionsObj.initialDraftRevision) &&
    optionsObj.initialDraftRevision >= 1
      ? optionsObj.initialDraftRevision
      : 1;
  const maxRequestHistory =
    optionsObj?.maxRequestHistory !== undefined &&
    isFiniteNumber(optionsObj.maxRequestHistory) &&
    optionsObj.maxRequestHistory >= 1
      ? Math.floor(optionsObj.maxRequestHistory)
      : MAX_AI_REQUEST_TERMINALS;

  return {
    initialRepoId,
    initialIndexVersion: optionsObj?.indexVersion ?? null,
    hasInitialHeadOid,
    initialHeadOid,
    initialHeadKind: optionsObj?.headKind ?? null,
    initialWindowId,
    initialSubject: optionsObj?.initialSubject ?? '',
    initialBody: optionsObj?.initialBody ?? '',
    initialDraftRevision,
    defaultRefreshSnapshot: optionsObj?.refreshSnapshot ?? null,
    defaultOnSnapshotRefreshed: optionsObj?.onSnapshotRefreshed ?? null,
    defaultAmendBaselineLoader: optionsObj?.amendBaselineLoader ?? null,
    defaultAiTransport: optionsObj?.aiTransport ?? defaultAiGenerationTransport,
    defaultOnCancelError: optionsObj?.onCancelError ?? null,
    maxRequestHistory,
    maxSeenRequestIds: Math.max(MAX_SEEN_REQUEST_IDS, maxRequestHistory * 2),
    defaultTerminalFrameGraceMs: resolveTerminalFrameGraceMs(
      optionsObj?.terminalFrameGraceMs,
      DEFAULT_TERMINAL_FRAME_GRACE_MS,
    ),
    initialConfirmedAiConfigBinding: optionsObj?.confirmedAiConfigBinding ?? null,
  };
}
