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

/** 判断任务当前是否允许发起取消请求（需未销毁、非终态、显式 cancellable、未在取消中且存在真实取消路径） */
export function canCancelActivityTaskEntry(
  disposed: boolean,
  entry: InternalActivityTaskEntry | undefined,
  defaultCancelHandler: ActivityCancelHandler | null,
  hasOverrideHandler: boolean,
): boolean {
  if (disposed || !entry || isTerminalActivityStatus(entry.status)) {
    return false;
  }
  if (!entry.cancellableFlag || entry.cancelling) {
    return false;
  }
  return hasRealActivityCancelPath(entry, defaultCancelHandler, hasOverrideHandler);
}

/**
 * 发起真实任务取消请求：
 * - 无真实取消路径时严禁进入 cancelling 或制造虚假取消；
 * - 成功后保持 cancelling 中间态与订阅句柄，等待底层真实终态及仓库状态重扫后由终态事件收口；
 * - 失败时仅针对同一 instanceId 且仍未终结的任务复位 cancelling 并记录脱敏错误行，允许重试。
 */
export async function requestActivityTaskCancel(
  host: ActivityCancelHost,
  taskId: string,
  overrideHandler?: ActivityCancelHandler,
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
