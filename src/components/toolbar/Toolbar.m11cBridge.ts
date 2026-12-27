import type { ActionRuntimeContext } from '$lib/actions';
import type { RepoSnapshot } from '$lib/ipc';
import type { PullStrategy, SyncOperationResponse } from '$lib/ipc_m11';
import type { KeyboardPlatform } from '$stores/focus.svelte';
import type { PushTriggerPayload } from './Push.types';
import type {
  SyncFetchTriggerPayload,
  SyncPullTriggerPayload,
} from './Sync.types';
import type { ToolbarProps } from './Toolbar.props';
import {
  TOOLBAR_ACTION_IDS,
  type ToolbarController,
} from './Toolbar.types';

/** 11C 同步控件一次性 payload 交接桥，使 Sync / Push 按钮与原生菜单、快捷键共享同一防双触发与互斥管线 */
export interface ToolbarM11cSyncBridge {
  registerOwnedHandlers(params: {
    target: ToolbarController;
    getSnapshot(): RepoSnapshot | null;
    getPullStrategy(): PullStrategy | undefined;
    fetchHandler?: ToolbarProps['onFetchRepo'];
    pullHandler?: ToolbarProps['onPullRepo'];
    pushHandler?: ToolbarProps['onPushRepo'];
    syncFetchHandler?: ToolbarProps['onSyncFetch'];
    syncPullHandler?: ToolbarProps['onSyncPull'];
    syncPushHandler?: ToolbarProps['onSyncPush'];
  }): () => void;
  triggerSyncFetch(params: {
    payload: SyncFetchTriggerPayload;
    hasExternalController: boolean;
    onSyncFetch?: ToolbarProps['onSyncFetch'];
    activeController: ToolbarController;
    runtimeContext: ActionRuntimeContext;
    platform: KeyboardPlatform;
  }): Promise<SyncOperationResponse | null | void>;
  triggerSyncPull(params: {
    payload: SyncPullTriggerPayload;
    hasExternalController: boolean;
    onSyncPull?: ToolbarProps['onSyncPull'];
    activeController: ToolbarController;
    runtimeContext: ActionRuntimeContext;
    platform: KeyboardPlatform;
  }): Promise<SyncOperationResponse | null | void>;
  triggerSyncPush(params: {
    payload: PushTriggerPayload;
    hasExternalController: boolean;
    onSyncPush?: ToolbarProps['onSyncPush'];
    activeController: ToolbarController;
    runtimeContext: ActionRuntimeContext;
    platform: KeyboardPlatform;
  }): Promise<SyncOperationResponse | null | void>;
}

/** 创建 11C Fetch / Pull / Push 同步按钮与同源动作控制器的交接桥（按单次调用隔离结果，支持跨仓并发触发） */
export function createToolbarM11cSyncBridge(): ToolbarM11cSyncBridge {
  let pendingSyncFetchEntry: {
    payload: SyncFetchTriggerPayload;
    setResult: (result: SyncOperationResponse | null | void) => void;
  } | null = null;
  let pendingSyncPullEntry: {
    payload: SyncPullTriggerPayload;
    setResult: (result: SyncOperationResponse | null | void) => void;
  } | null = null;
  let pendingSyncPushEntry: {
    payload: PushTriggerPayload;
    setResult: (result: SyncOperationResponse | null | void) => void;
  } | null = null;

  function registerOwnedHandlers(params: {
    target: ToolbarController;
    getSnapshot(): RepoSnapshot | null;
    getPullStrategy(): PullStrategy | undefined;
    fetchHandler?: ToolbarProps['onFetchRepo'];
    pullHandler?: ToolbarProps['onPullRepo'];
    pushHandler?: ToolbarProps['onPushRepo'];
    syncFetchHandler?: ToolbarProps['onSyncFetch'];
    syncPullHandler?: ToolbarProps['onSyncPull'];
    syncPushHandler?: ToolbarProps['onSyncPush'];
  }): () => void {
    const unregFetch =
      params.fetchHandler !== undefined || params.syncFetchHandler !== undefined
        ? params.target.registerActionHandler(TOOLBAR_ACTION_IDS.FETCH, async () => {
            const entry = pendingSyncFetchEntry;
            pendingSyncFetchEntry = null;
            if (entry !== null && params.syncFetchHandler !== undefined) {
              const result = await params.syncFetchHandler(entry.payload);
              entry.setResult(result);
              return;
            }
            if (params.fetchHandler !== undefined) {
              await params.fetchHandler();
              return;
            }
            const snap = params.getSnapshot();
            if (params.syncFetchHandler !== undefined && snap !== null) {
              await params.syncFetchHandler({
                repoId: snap.repoId,
                remoteName: null,
                prune: false,
                authMode: 'foregroundInteractive',
                expectedStateVersion: snap.stateVersion,
              });
            }
          })
        : null;

    const unregPull =
      params.pullHandler !== undefined || params.syncPullHandler !== undefined
        ? params.target.registerActionHandler(TOOLBAR_ACTION_IDS.PULL, async () => {
            const entry = pendingSyncPullEntry;
            pendingSyncPullEntry = null;
            if (entry !== null && params.syncPullHandler !== undefined) {
              const result = await params.syncPullHandler(entry.payload);
              entry.setResult(result);
              return;
            }
            if (params.pullHandler !== undefined) {
              await params.pullHandler();
              return;
            }
            const snap = params.getSnapshot();
            if (params.syncPullHandler !== undefined && snap !== null) {
              await params.syncPullHandler({
                repoId: snap.repoId,
                remoteName: null,
                // C-R1-P1-01：普通 Pull 绝不把本地分支短名拼入 branchName，保留无参上游解析以尊重异名跟踪分支
                branchName: null,
                strategy: params.getPullStrategy() ?? 'merge',
                authMode: 'foregroundInteractive',
                expectedStateVersion: snap.stateVersion,
              });
            }
          })
        : null;

    const unregPush =
      params.pushHandler !== undefined || params.syncPushHandler !== undefined
        ? params.target.registerActionHandler(TOOLBAR_ACTION_IDS.PUSH, async () => {
            const entry = pendingSyncPushEntry;
            pendingSyncPushEntry = null;
            if (entry !== null && params.syncPushHandler !== undefined) {
              // C-R1-P0-03：普通 Push 未经用户显式选定远端时必须传递 remoteName: null，统一交由后端解析 pushRemote/pushDefault/remote
              const result = await params.syncPushHandler({
                ...entry.payload,
                remoteName: null,
              });
              entry.setResult(result);
              return;
            }
            if (params.pushHandler !== undefined) {
              await params.pushHandler();
              return;
            }
            const snap = params.getSnapshot();
            if (params.syncPushHandler !== undefined && snap !== null) {
              await params.syncPushHandler({
                repoId: snap.repoId,
                remoteName: null,
                branchName: null,
                setUpstream: false,
                publish: false,
                authMode: 'foregroundInteractive',
                expectedStateVersion: snap.stateVersion,
              });
            }
          })
        : null;

    return () => {
      unregFetch?.();
      unregPull?.();
      unregPush?.();
    };
  }

  async function triggerSyncFetch(params: {
    payload: SyncFetchTriggerPayload;
    hasExternalController: boolean;
    onSyncFetch?: ToolbarProps['onSyncFetch'];
    activeController: ToolbarController;
    runtimeContext: ActionRuntimeContext;
    platform: KeyboardPlatform;
  }): Promise<SyncOperationResponse | null | void> {
    if (params.hasExternalController && params.onSyncFetch !== undefined) {
      return await params.onSyncFetch(params.payload);
    }
    let capturedResult: SyncOperationResponse | null | void = undefined;
    const entry = {
      payload: params.payload,
      setResult: (result: SyncOperationResponse | null | void) => {
        capturedResult = result;
      },
    };
    pendingSyncFetchEntry = entry;
    try {
      const outcome = await params.activeController.triggerFromButton(
        TOOLBAR_ACTION_IDS.FETCH,
        {
          targetRepoId: params.payload.repoId,
          contextOverride: params.runtimeContext,
          platform: params.platform,
        },
      );
      if (!outcome.executed && outcome.error !== undefined) {
        // 错误交由 Sync.svelte 专属脱敏横幅展示，避免工具栏底部重复渲染双条错误；仅清除与本次失败同源的控制器错误，绝不误清其他仓库错误
        if (params.activeController.getState().lastError === outcome.error) {
          params.activeController.clearError();
        }
        throw outcome.error;
      }
      return capturedResult;
    } finally {
      if (pendingSyncFetchEntry === entry) {
        pendingSyncFetchEntry = null;
      }
    }
  }

  async function triggerSyncPull(params: {
    payload: SyncPullTriggerPayload;
    hasExternalController: boolean;
    onSyncPull?: ToolbarProps['onSyncPull'];
    activeController: ToolbarController;
    runtimeContext: ActionRuntimeContext;
    platform: KeyboardPlatform;
  }): Promise<SyncOperationResponse | null | void> {
    if (params.hasExternalController && params.onSyncPull !== undefined) {
      return await params.onSyncPull(params.payload);
    }
    let capturedResult: SyncOperationResponse | null | void = undefined;
    const entry = {
      payload: params.payload,
      setResult: (result: SyncOperationResponse | null | void) => {
        capturedResult = result;
      },
    };
    pendingSyncPullEntry = entry;
    try {
      const outcome = await params.activeController.triggerFromButton(
        TOOLBAR_ACTION_IDS.PULL,
        {
          targetRepoId: params.payload.repoId,
          contextOverride: params.runtimeContext,
          platform: params.platform,
        },
      );
      if (!outcome.executed && outcome.error !== undefined) {
        if (params.activeController.getState().lastError === outcome.error) {
          params.activeController.clearError();
        }
        throw outcome.error;
      }
      return capturedResult;
    } finally {
      if (pendingSyncPullEntry === entry) {
        pendingSyncPullEntry = null;
      }
    }
  }

  async function triggerSyncPush(params: {
    payload: PushTriggerPayload;
    hasExternalController: boolean;
    onSyncPush?: ToolbarProps['onSyncPush'];
    activeController: ToolbarController;
    runtimeContext: ActionRuntimeContext;
    platform: KeyboardPlatform;
  }): Promise<SyncOperationResponse | null | void> {
    // C-R1-P0-03：工具栏普通 Push 未经用户明确选定远端时统一传递 remoteName: null，与菜单 Push 行为 100% 一致
    const normalizedPayload: PushTriggerPayload = {
      ...params.payload,
      remoteName: null,
    };
    if (params.hasExternalController && params.onSyncPush !== undefined) {
      return await params.onSyncPush(normalizedPayload);
    }
    let capturedResult: SyncOperationResponse | null | void = undefined;
    const entry = {
      payload: normalizedPayload,
      setResult: (result: SyncOperationResponse | null | void) => {
        capturedResult = result;
      },
    };
    pendingSyncPushEntry = entry;
    try {
      const outcome = await params.activeController.triggerFromButton(
        TOOLBAR_ACTION_IDS.PUSH,
        {
          targetRepoId: normalizedPayload.repoId,
          contextOverride: params.runtimeContext,
          platform: params.platform,
        },
      );
      if (!outcome.executed && outcome.error !== undefined) {
        if (params.activeController.getState().lastError === outcome.error) {
          params.activeController.clearError();
        }
        throw outcome.error;
      }
      return capturedResult;
    } finally {
      if (pendingSyncPushEntry === entry) {
        pendingSyncPushEntry = null;
      }
    }
  }

  return {
    registerOwnedHandlers,
    triggerSyncFetch,
    triggerSyncPull,
    triggerSyncPush,
  };
}
