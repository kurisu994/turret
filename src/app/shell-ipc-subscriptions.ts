// 主壳 IPC 事件订阅：外部窗口关闭、仓库关闭与全局仓库快照广播（R1-P2-03 / R2-P1-06）。
import { listenIpcEvent, type RepoSnapshot, type UnlistenFn } from '$lib/ipc';
import { repoStore } from '$stores/repo.svelte';
import { extractBroadcastSnapshot } from './repo-snapshot-controller';

/** IPC 订阅显式依赖 */
export interface ShellIpcSubscriptionDeps {
  isMounted: () => boolean;
  handleWindowClosedLabel: (windowLabel: string) => void;
  handleRepoClosedId: (repoId: string) => void;
  syncStoresAfterSnapshotApplied: (nextSnap: RepoSnapshot, switchedRepo: boolean) => void;
  /** 可选统一广播消费入口：协同在途重扫识别由同次恢复触发的先到广播（P2-03） */
  handleBroadcastSnapshot?: (nextSnap: RepoSnapshot) => boolean;
  events: {
    snapshotUpdated: string;
    windowClosed: string;
    repoClosed: string;
  };
}

/** 挂载主壳 IPC 订阅并返回统一解绑函数 */
export function attachShellIpcSubscriptions(deps: ShellIpcSubscriptionDeps) {
  let unlistenWindowClosed: UnlistenFn | null = null;
  void listenIpcEvent<unknown>(deps.events.windowClosed, (envelope) => {
    if (!deps.isMounted()) {
      return;
    }
    const rawPayload = envelope.payload;
    let closedLabel: string | null = null;
    if (typeof rawPayload === 'string' && rawPayload.trim().length > 0) {
      closedLabel = rawPayload.trim();
    } else if (rawPayload !== null && typeof rawPayload === 'object') {
      const candidate: unknown = Reflect.get(rawPayload, 'windowLabel');
      if (typeof candidate === 'string' && candidate.trim().length > 0) {
        closedLabel = candidate.trim();
      }
    }
    if (closedLabel !== null) {
      deps.handleWindowClosedLabel(closedLabel);
    }
  })
    .then((unlisten) => {
      if (!deps.isMounted()) {
        unlisten();
        return;
      }
      unlistenWindowClosed = unlisten;
    })
    .catch(() => {});

  let unlistenRepoClosed: UnlistenFn | null = null;
  void listenIpcEvent<unknown>(deps.events.repoClosed, (envelope) => {
    if (!deps.isMounted()) {
      return;
    }
    let closedRepoId: string | null =
      typeof envelope.repoId === 'string' && envelope.repoId.trim().length > 0
        ? envelope.repoId.trim()
        : null;
    if (
      closedRepoId === null &&
      envelope.payload !== null &&
      typeof envelope.payload === 'object'
    ) {
      const candidate: unknown = Reflect.get(envelope.payload, 'repoId');
      if (typeof candidate === 'string' && candidate.trim().length > 0) {
        closedRepoId = candidate.trim();
      }
    } else if (
      closedRepoId === null &&
      typeof envelope.payload === 'string' &&
      envelope.payload.trim().length > 0
    ) {
      closedRepoId = envelope.payload.trim();
    }
    if (closedRepoId !== null) {
      deps.handleRepoClosedId(closedRepoId);
    }
  })
    .then((unlisten) => {
      if (!deps.isMounted()) {
        unlisten();
        return;
      }
      unlistenRepoClosed = unlisten;
    })
    .catch(() => {});

  let unlistenSnapshotBroadcast: UnlistenFn | null = null;
  void listenIpcEvent<unknown>(deps.events.snapshotUpdated, (envelope) => {
    if (!deps.isMounted()) {
      return;
    }
    const nextSnap = extractBroadcastSnapshot(envelope);
    if (!nextSnap) {
      return;
    }
    if (deps.handleBroadcastSnapshot !== undefined) {
      deps.handleBroadcastSnapshot(nextSnap);
      return;
    }
    if (repoStore.activeRepoId !== nextSnap.repoId) {
      return;
    }
    const currentGen = repoStore.selectionGeneration;
    if (repoStore.applySnapshot(nextSnap, { generation: currentGen })) {
      deps.syncStoresAfterSnapshotApplied(nextSnap, false);
    }
  })
    .then((unlisten) => {
      if (!deps.isMounted()) {
        unlisten();
        return;
      }
      unlistenSnapshotBroadcast = unlisten;
    })
    .catch(() => {
      // 非 Tauri 预览或监听异常时安全兜底
    });

  return {
    cleanup(): void {
      unlistenWindowClosed?.();
      unlistenWindowClosed = null;
      unlistenRepoClosed?.();
      unlistenRepoClosed = null;
      unlistenSnapshotBroadcast?.();
      unlistenSnapshotBroadcast = null;
    },
  };
}
