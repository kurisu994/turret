import { IPC_COMMANDS, invokeCommand, normalizeCommandError } from '$lib/ipc';
import { redactCommandError } from './Activity.redact';
import type { InternalActivityTaskEntry } from './Activity.taskModel';
import {
  invokeCancelBackendOperation,
  isTerminalActivityStatus,
  type ActivityCancelHandler,
  type ActivityOutputStream,
  type ActivityTaskRecord,
} from './Activity.types';

/** 当前活跃仓库会话快照（用于按仓库与选择代次校验绑定代次任务的取消权限） */
export interface ActivityActiveSessionScope {
  hasActiveRepoScope: boolean;
  activeRepoId: string | null;
  hasActiveSelectionGenerationScope: boolean;
  activeSelectionGeneration: number | null;
}

/** 取消子流程所需的最小控制器访问接口 */
export interface ActivityCancelHost {
  isDisposed(): boolean;
  getEntry(taskId: string): InternalActivityTaskEntry | undefined;
  getDefaultCancelHandler(): ActivityCancelHandler | null;
  toPublicRecord(entry: InternalActivityTaskEntry): ActivityTaskRecord;
  pushLine(
    entry: InternalActivityTaskEntry,
    stream: ActivityOutputStream,
    rawText: string,
  ): boolean;
  notify(): void;
}

/** 判断指定任务是否具备真实底层取消路径（禁止无 handler 或无真实后端取消路径的虚假取消） */
export function hasRealActivityCancelPath(
  entry: InternalActivityTaskEntry,
  defaultCancelHandler: ActivityCancelHandler | null,
  hasOverrideHandler: boolean,
): boolean {
  if (hasOverrideHandler) {
    return true;
  }
  if (entry.onCancel !== null || defaultCancelHandler !== null) {
    return true;
  }
  if (
    entry.operationType === 'ai_generate' &&
    entry.requestId !== null &&
    entry.requestId.trim().length > 0
  ) {
    return true;
  }
  if (entry.backendCancellable && entry.operationId.trim().length > 0) {
    return true;
  }
  return false;
}

/**
 * 校验任务是否允许在当前活跃会话中发起取消：
 * - 仅对显式绑定 selectionGeneration 的任务生效（例如远端同步任务），严禁跨仓或 A→B→A 回切后取消旧代次任务；
 * - 未绑定 selectionGeneration 的非同步任务恒返回 true，完整保留其既有取消语义。
 */
export function isActivityTaskCancelAllowedInSession(
  entry: InternalActivityTaskEntry,
  sessionScope?: ActivityActiveSessionScope,
): boolean {
  if (entry.selectionGeneration === null || sessionScope === undefined) {
    return true;
  }
  if (
    sessionScope.hasActiveRepoScope &&
    entry.repoId !== null &&
    sessionScope.activeRepoId !== entry.repoId
  ) {
    return false;
  }
  if (
    sessionScope.hasActiveSelectionGenerationScope &&
    sessionScope.activeSelectionGeneration !== entry.selectionGeneration
  ) {
    return false;
  }
  return true;
}

/** 判断任务当前是否允许发起取消请求（需未销毁、非终态、显式 cancellable、会话代次匹配、未在取消中且存在真实取消路径） */
export function canCancelActivityTaskEntry(
  disposed: boolean,
  entry: InternalActivityTaskEntry | undefined,
  defaultCancelHandler: ActivityCancelHandler | null,
  hasOverrideHandler: boolean,
  sessionScope?: ActivityActiveSessionScope,
): boolean {
  if (disposed || !entry || isTerminalActivityStatus(entry.status)) {
    return false;
  }
  if (!entry.cancellableFlag || entry.cancelling) {
    return false;
  }
  if (!isActivityTaskCancelAllowedInSession(entry, sessionScope)) {
    return false;
  }
  return hasRealActivityCancelPath(entry, defaultCancelHandler, hasOverrideHandler);
}

/**
 * 发起真实任务取消请求：
 * - 无真实取消路径或任务所属仓库/选择代次已过期时严禁进入 cancelling 或派发取消 IPC；
 * - 成功后保持 cancelling 中间态与订阅句柄，等待底层真实终态及仓库状态重扫后由终态事件收口；
 * - 失败时仅针对同一 instanceId 且仍未终结的任务复位 cancelling 并记录脱敏错误行，允许重试。
 */
export async function requestActivityTaskCancel(
  host: ActivityCancelHost,
  taskId: string,
  overrideHandler?: ActivityCancelHandler,
  sessionScope?: ActivityActiveSessionScope,
): Promise<boolean> {
  if (host.isDisposed()) {
    return false;
  }
  const entry = host.getEntry(taskId);
  const defaultCancelHandler = host.getDefaultCancelHandler();
  if (
    !canCancelActivityTaskEntry(
      host.isDisposed(),
      entry,
      defaultCancelHandler,
      overrideHandler !== undefined,
      sessionScope,
    ) ||
    !entry
  ) {
    return false;
  }

  const capturedInstanceId = entry.instanceId;
  const handler = overrideHandler ?? entry.onCancel ?? defaultCancelHandler;
  const hasAiBackendCancel =
    entry.operationType === 'ai_generate' &&
    entry.requestId !== null &&
    entry.requestId.trim().length > 0;
  const hasOperationBackendCancel =
    entry.backendCancellable && entry.operationId.trim().length > 0;

  // 双重守卫：无真实取消回调且无真实后端取消路径时严禁进入 cancelling 或虚假取消
  if (handler === null && !hasAiBackendCancel && !hasOperationBackendCancel) {
    return false;
  }

  entry.cancelling = true;
  host.pushLine(entry, 'system', '正在取消操作...');
  host.notify();

  const snapshotBeforeCancel = host.toPublicRecord(entry);

  try {
    if (handler !== null) {
      await handler(snapshotBeforeCancel);
    } else if (hasAiBackendCancel && entry.requestId !== null) {
      await invokeCommand(IPC_COMMANDS.AI_CANCEL_GENERATION, {
        requestId: entry.requestId,
      });
    } else if (hasOperationBackendCancel) {
      await invokeCancelBackendOperation(entry.operationId, entry.repoId);
    }
  } catch (err) {
    const current = host.getEntry(taskId);
    if (
      current &&
      current.instanceId === capturedInstanceId &&
      !isTerminalActivityStatus(current.status)
    ) {
      const normalized = redactCommandError(normalizeCommandError(err));
      current.cancelling = false;
      host.pushLine(
        current,
        'stderr',
        `取消操作失败 [${normalized.code}]: ${normalized.message}`,
      );
      host.notify();
    }
    return false;
  }

  // 绝不在此处虚假 finalizeTask(..., 'cancelled')：
  // 保持 cancelling 中间态与监听绑定，等待底层真实终态及仓库状态重扫完成后再正式收口解绑。
  return true;
}
