// 草稿提交与 AI 生成冻结 IPC 协议适配及默认传输层

import {
  IPC_COMMANDS,
  aiGenerateCommitMessage,
  buildAiConfigClearActionId,
  createIpcChannel,
  invokeCommand,
  isCommandError,
  parseAiConfigMutationResponse,
  type AiConfigAuthorityState,
  type AiGenerateCommitRequest,
  type CommandError,
  type CommitRequest,
  type IpcChannelLike,
  type IpcStreamFrame,
  type RepoSnapshot,
} from '$lib/ipc';
import { repoGetAmendBaseline, type AmendBaselineRequest, type AmendBaselineResponse } from '$lib/ipc_m11';
import type { AiGenerationTransport } from './ai-types';
import type { CommitHookOutputEvent } from './types';
import { isFiniteNumber } from './primitives';

export function isIpcStreamFrame(value: unknown): value is IpcStreamFrame {
  if (value === null || typeof value !== 'object') {
    return false;
  }

  const candidate = value as Record<string, unknown>;
  if (typeof candidate.kind !== 'string' || !isFiniteNumber(candidate.seq)) {
    return false;
  }

  switch (candidate.kind) {
    case 'progress':
      return (
        typeof candidate.operationId === 'string' &&
        (candidate.requestId === undefined ||
          candidate.requestId === null ||
          typeof candidate.requestId === 'string') &&
        typeof candidate.phase === 'string' &&
        (candidate.percent === null || isFiniteNumber(candidate.percent)) &&
        (candidate.message === null || typeof candidate.message === 'string')
      );
    case 'delta':
      return (
        typeof candidate.requestId === 'string' &&
        typeof candidate.operationId === 'string' &&
        typeof candidate.chunk === 'string'
      );
    case 'completed':
      return (
        typeof candidate.requestId === 'string' &&
        typeof candidate.operationId === 'string' &&
        isFiniteNumber(candidate.stateVersion)
      );
    case 'failed':
      return (
        typeof candidate.requestId === 'string' &&
        typeof candidate.operationId === 'string' &&
        isCommandError(candidate.error)
      );
    case 'cancelled':
      return (
        typeof candidate.requestId === 'string' &&
        typeof candidate.operationId === 'string'
      );
    default:
      return false;
  }
}

/** 判断未知载荷是否为合法的提交 Hook 实时输出事件 */
/** 判断未知载荷是否为合法的提交 Hook 实时输出事件 */
export function isCommitHookOutputEvent(value: unknown): value is CommitHookOutputEvent {
  if (value === null || typeof value !== 'object') {
    return false;
  }
  const candidate = value as Record<string, unknown>;
  return (
    typeof candidate.repoId === 'string' &&
    typeof candidate.operationId === 'string' &&
    isFiniteNumber(candidate.seq) &&
    typeof candidate.line === 'string'
  );
}

/** 通过冻结 IPC 命令通道调用后端 `repo_commit` */
export function invokeRepoCommit(request: CommitRequest): Promise<RepoSnapshot> {
  return invokeCommand(IPC_COMMANDS.REPO_COMMIT, { request });
}

/** 通过冻结 IPC 命令通道调用后端 `repo_get_snapshot` */
export function invokeRepoGetSnapshot(repoId: string): Promise<RepoSnapshot> {
  return invokeCommand(IPC_COMMANDS.REPO_GET_SNAPSHOT, { repoId });
}

/** 通过冻结 M1.1 IPC 命令通道调用后端 `repo_get_amend_baseline` */
export function invokeRepoGetAmendBaseline(
  request: AmendBaselineRequest,
): Promise<AmendBaselineResponse> {
  return repoGetAmendBaseline(request);
}

/** 判断 Channel 创建结果是否为 Promise 形态 */
export function isPromiseLikeChannel(
  value: IpcChannelLike<IpcStreamFrame> | Promise<IpcChannelLike<IpcStreamFrame>>,
): value is Promise<IpcChannelLike<IpcStreamFrame>> {
  return (
    typeof value === 'object' &&
    value !== null &&
    typeof Reflect.get(value, 'then') === 'function'
  );
}

export function invokeAiGenerateCommitMessage(
  request: AiGenerateCommitRequest,
  channel: IpcChannelLike<IpcStreamFrame>,
): Promise<void> {
  return aiGenerateCommitMessage(request, channel);
}

/** 通过冻结 IPC 命令通道调用后端 `ai_cancel_generation` 终止底层 Rust HTTP 请求 */
export function invokeAiCancelGeneration(requestId: string): Promise<void> {
  return invokeCommand(IPC_COMMANDS.AI_CANCEL_GENERATION, { requestId });
}

/** 通过冻结 `action_dispatch` 取消后端进行中的真实 Git/Hook 操作（P0-06） */
export async function invokeCancelOperation(
  operationId: string,
  repoId: string | null = null,
): Promise<void> {
  const trimmed = operationId.trim();
  await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
    actionId: `operation.cancel:${trimmed}`,
    repoId,
  });
}

/** 同步前端有效 AI 运行时配置到后端 `action_dispatch`（10E P0-04 / P0-07：携带正整数单调 configVersion 与可选 CAS 基线 expectedBaseConfigVersion，严禁传伪造密钥/不安全标志） */
export interface AiRuntimeConfigSyncPayload {
  configVersion?: number;
  expectedBaseConfigVersion?: number | null;
  baseUrl: string;
  model: string;
  systemPrompt?: string;
  charBudget?: number;
  includeRecentTitles?: boolean;
  recentTitleLimit?: number;
}

let lastDispatchedAiConfigVersion = 0;

/** 按后端已确认水位抬高前端默认 AI 配置同步版本号下限，防止重载或多窗口从 0 撞墙（10I P0-07） */
export function syncDispatchedAiConfigVersionFloor(confirmedVersion: number): number {
  if (
    typeof confirmedVersion === 'number' &&
    Number.isSafeInteger(confirmedVersion) &&
    confirmedVersion > lastDispatchedAiConfigVersion
  ) {
    lastDispatchedAiConfigVersion = confirmedVersion;
  }
  return lastDispatchedAiConfigVersion;
}

/** 分配或推进单调递增的 AI 配置同步版本号（显式传入非正或非整数版本直接抛 InvalidInput） */
function resolveNextAiConfigVersion(requestedVersion?: number): number {
  if (requestedVersion !== undefined) {
    if (
      typeof requestedVersion !== 'number' ||
      !Number.isSafeInteger(requestedVersion) ||
      requestedVersion < 1
    ) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: 'ai.config.sync configVersion must be a positive safe integer (>= 1).',
        retryable: false,
        details: {
          reason: 'invalid_config_version',
          configVersion: requestedVersion,
        },
      };
      throw err;
    }
    lastDispatchedAiConfigVersion = Math.max(
      lastDispatchedAiConfigVersion,
      requestedVersion,
    );
    return requestedVersion;
  }
  lastDispatchedAiConfigVersion += 1;
  return lastDispatchedAiConfigVersion;
}

/** 通过冻结 `action_dispatch` 将已校验的 AI 非敏感配置按白名单与单调版本同步到后端运行时，并返回后端权威水位快照（10E P0-04 / P0-07） */
export async function invokeSyncAiRuntimeConfig(
  payload: AiRuntimeConfigSyncPayload,
): Promise<AiConfigAuthorityState> {
  const hasBase =
    payload.expectedBaseConfigVersion !== undefined &&
    payload.expectedBaseConfigVersion !== null;
  if (
    hasBase &&
    (typeof payload.expectedBaseConfigVersion !== 'number' ||
      !Number.isSafeInteger(payload.expectedBaseConfigVersion) ||
      payload.expectedBaseConfigVersion < 0)
  ) {
    const err: CommandError = {
      code: 'InvalidInput',
      message:
        'ai.config.sync expectedBaseConfigVersion must be a non-negative safe integer (>= 0).',
      retryable: false,
      details: {
        reason: 'invalid_expected_base_config_version',
        expectedBaseConfigVersion: payload.expectedBaseConfigVersion,
      },
    };
    throw err;
  }

  const configVersion = resolveNextAiConfigVersion(payload.configVersion);
  const sanitizedPayload: {
    configVersion: number;
    expectedBaseConfigVersion?: number;
    baseUrl: string;
    model: string;
    systemPrompt?: string;
    charBudget?: number;
    includeRecentTitles?: boolean;
    recentTitleLimit?: number;
  } = {
    configVersion,
    baseUrl: payload.baseUrl,
    model: payload.model,
  };
  if (hasBase && typeof payload.expectedBaseConfigVersion === 'number') {
    sanitizedPayload.expectedBaseConfigVersion = payload.expectedBaseConfigVersion;
  }
  if (payload.systemPrompt !== undefined) {
    sanitizedPayload.systemPrompt = payload.systemPrompt;
  }
  if (payload.charBudget !== undefined) {
    sanitizedPayload.charBudget = payload.charBudget;
  }
  if (payload.includeRecentTitles !== undefined) {
    sanitizedPayload.includeRecentTitles = payload.includeRecentTitles;
  }
  if (payload.recentTitleLimit !== undefined) {
    sanitizedPayload.recentTitleLimit = payload.recentTitleLimit;
  }

  const raw = await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
    actionId: `ai.config.sync:${JSON.stringify(sanitizedPayload)}`,
    repoId: null,
  });
  const authority = parseAiConfigMutationResponse(raw);
  if (authority.confirmedConfigVersion !== null) {
    syncDispatchedAiConfigVersionFloor(authority.confirmedConfigVersion);
  }
  return authority;
}

/** 通过冻结 `action_dispatch` 清除后端 AI 已配置状态（P0-04 / P0-07：支持携带正整数 configVersion 与可选 CAS 基线 expectedBaseConfigVersion，并返回后端权威水位快照） */
export async function invokeClearAiRuntimeConfig(
  configVersion?: number | null,
  expectedBaseConfigVersion?: number | null,
): Promise<AiConfigAuthorityState> {
  const actionId = buildAiConfigClearActionId(
    configVersion,
    expectedBaseConfigVersion,
  );
  if (
    typeof configVersion === 'number' &&
    Number.isSafeInteger(configVersion) &&
    configVersion >= 1
  ) {
    lastDispatchedAiConfigVersion = Math.max(
      lastDispatchedAiConfigVersion,
      configVersion,
    );
  }
  const raw = await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
    actionId,
    repoId: null,
  });
  const authority = parseAiConfigMutationResponse(raw);
  if (authority.confirmedConfigVersion !== null) {
    syncDispatchedAiConfigVersionFloor(authority.confirmedConfigVersion);
  }
  return authority;
}

/** 通过冻结 `action_dispatch` 取消并清理指定仓库的全部在途 AI 请求（P1-16） */
export async function invokeCancelRepoAiGenerations(repoId: string): Promise<void> {
  await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
    actionId: 'ai.cancel_repo',
    repoId,
  });
}

/** 默认生产 AI 生成传输层（直连冻结 IPC 命令与安全 Channel） */
const defaultAiGenerationTransportImpl: AiGenerationTransport = {
  createChannel: (onMessage, binding) =>
    createIpcChannel<IpcStreamFrame>(onMessage, binding),
  generateCommitMessage: invokeAiGenerateCommitMessage,
  cancelGeneration: invokeAiCancelGeneration,
};
export const defaultAiGenerationTransport: Readonly<AiGenerationTransport> = Object.freeze(
  defaultAiGenerationTransportImpl,
);
