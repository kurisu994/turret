import type { IpcChannelLike, IpcStreamFrame } from '$lib/ipc';
import type { InternalActivityTaskEntry } from './Activity.taskModel';
import { isTerminalActivityStatus } from './Activity.types';

/** 订阅清理管理器所需的最小控制器访问接口 */
export interface ActivitySubscriptionHost {
  isDisposed(): boolean;
  getEntry(taskId: string): InternalActivityTaskEntry | undefined;
  getSelectedTaskId(): string | null;
  getAllEntries(): IterableIterator<InternalActivityTaskEntry>;
  notify(): void;
}

/** 活动任务与选中视图清理句柄生命周期管理器 */
export interface ActivitySubscriptionManager {
  releaseSelectionCleanups(): void;
  countActiveSubscriptions(targetTaskId?: string): number;
  bindTaskCleanupForInstance(
    entry: InternalActivityTaskEntry,
    cleanup: () => void,
  ): () => void;
  bindTaskCleanup(taskId: string, cleanup: () => void): () => void;
  bindSelectionCleanup(cleanup: () => void): () => void;
  attachIpcChannel(
    taskId: string,
    channel: IpcChannelLike<IpcStreamFrame>,
  ): () => void;
}

/**
 * 创建活动任务订阅句柄管理器：
 * - 统一管理任务级 cleanup、选中任务视图级 selectionCleanups 以及 IPC Channel 生命周期；
 * - 若任务已进入终态、已被同 taskId 新实例替换或控制器已销毁，立即执行清理绝不悬挂泄漏。
 */
export function createActivitySubscriptionManager(
  host: ActivitySubscriptionHost,
): ActivitySubscriptionManager {
  const selectionCleanups = new Set<() => void>();

  function releaseSelectionCleanups(): void {
    if (selectionCleanups.size === 0) {
      return;
    }
    const pending = [...selectionCleanups];
    selectionCleanups.clear();
    for (const cleanup of pending) {
      try {
        cleanup();
      } catch {
        // 单个解绑抛错不阻断其余句柄释放
      }
    }
  }

  function countActiveSubscriptions(targetTaskId?: string): number {
    if (targetTaskId !== undefined) {
      const entry = host.getEntry(targetTaskId);
      return entry ? entry.cleanups.size + entry.channels.size : 0;
    }
    let total = selectionCleanups.size;
    for (const entry of host.getAllEntries()) {
      total += entry.cleanups.size + entry.channels.size;
    }
    return total;
  }

  function bindTaskCleanupForInstance(
    entry: InternalActivityTaskEntry,
    cleanup: () => void,
  ): () => void {
    if (
      host.isDisposed() ||
      isTerminalActivityStatus(entry.status) ||
      host.getEntry(entry.taskId)?.instanceId !== entry.instanceId
    ) {
      // 若任务已终结、已被新实例替换或控制器已销毁，立即执行清理绝不悬挂泄漏
      try {
        cleanup();
      } catch {
        // 忽略单次清理错误
      }
      return () => {};
    }

    let released = false;
    const wrappedCleanup = (): void => {
      if (released) {
        return;
      }
      released = true;
      entry.cleanups.delete(wrappedCleanup);
      cleanup();
    };

    entry.cleanups.add(wrappedCleanup);
    host.notify();

    return () => {
      if (!released) {
        wrappedCleanup();
        host.notify();
      }
    };
  }

  function bindTaskCleanup(taskId: string, cleanup: () => void): () => void {
    const entry = host.getEntry(taskId);
    if (host.isDisposed() || !entry || isTerminalActivityStatus(entry.status)) {
      try {
        cleanup();
      } catch {
        // 忽略单次清理错误
      }
      return () => {};
    }
    return bindTaskCleanupForInstance(entry, cleanup);
  }

  function bindSelectionCleanup(cleanup: () => void): () => void {
    const selectedId = host.getSelectedTaskId();
    const currentSelected = selectedId !== null ? host.getEntry(selectedId) : null;
    if (
      host.isDisposed() ||
      !currentSelected ||
      isTerminalActivityStatus(currentSelected.status)
    ) {
      try {
        cleanup();
      } catch {
        // 忽略单次清理错误
      }
      return () => {};
    }

    let released = false;
    const wrappedCleanup = (): void => {
      if (released) {
        return;
      }
      released = true;
      selectionCleanups.delete(wrappedCleanup);
      cleanup();
    };

    selectionCleanups.add(wrappedCleanup);
    host.notify();

    return () => {
      if (!released) {
        wrappedCleanup();
        host.notify();
      }
    };
  }

  function attachIpcChannel(
    taskId: string,
    channel: IpcChannelLike<IpcStreamFrame>,
  ): () => void {
    const entry = host.getEntry(taskId);
    if (host.isDisposed() || !entry || isTerminalActivityStatus(entry.status)) {
      channel.dispose();
      return () => {};
    }

    entry.channels.add(channel);
    host.notify();

    let detached = false;
    return () => {
      if (detached) {
        return;
      }
      detached = true;
      entry.channels.delete(channel);
      channel.dispose();
      host.notify();
    };
  }

  return {
    releaseSelectionCleanups,
    countActiveSubscriptions,
    bindTaskCleanupForInstance,
    bindTaskCleanup,
    bindSelectionCleanup,
    attachIpcChannel,
  };
}
