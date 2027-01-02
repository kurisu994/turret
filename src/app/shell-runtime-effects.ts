// 主壳副作用与挂载/清理生命周期辅助：AI 配置同步守卫、原生菜单指纹去重派发、切仓清理、浏览器/原生窗口/IPC 订阅及统一解绑。
import { untrack } from 'svelte';
import {
  IPC_COMMANDS,
  getIpcTransportAdapter,
  invokeCommand,
  isTauriRuntime,
} from '$lib/ipc';
import { actionsStore } from '$stores/actions.svelte';
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import { settingsStore } from '$stores/settings.svelte';
import { undoStore } from '$stores/undo.svelte';
import {
  computeAiSyncFingerprint,
  type AppAiConfigController,
} from './ai-config';
import { createNativeFileDropHandler } from './native-file-drop';
import type { NativeLayoutController } from './native-layout-controller';
import { buildNativeMenuSyncPayload } from './native-menu-sync';
import { attachNativeWindowLifecycle } from './native-window-lifecycle';
import { generateUniqueOperationId } from './operation-id';
import { bootstrapWindowRepositoryOnStartup } from './repo-bootstrap';
import type { RepoOperationState } from './repo-operation-state.svelte';
import { sanitizeToolbarError } from '../components/toolbar/Toolbar.types';
import {
  registerShellFallbackHandlers,
  type ShellActionRegistrationDeps,
} from './shell-action-registration';
import {
  APP_SHELL_NATIVE_MENU_ACTION_IDS,
  REPO_CLOSED_EVENT,
  WINDOW_CLOSED_EVENT,
} from './shell-constants';
import type { ShellDerivedState } from './shell-derived.svelte';
import { attachShellIpcSubscriptions } from './shell-ipc-subscriptions';
import type { ShellRepoPipeline } from './shell-repo-pipeline';
import {
  clearDocumentThemeDataset,
  syncDocumentThemeDataset,
} from './shell-view-navigation';
import type { ShellViewState } from './shell-view-state.svelte';
import type { ShellWorkspaceInteractions } from './shell-workspace-interactions';

/**
 * 监测 AI 非敏感配置经任意入口变更并驱动后端单调同步或恢复阻断清空（R2-NEW-P0-01 / 10E P0-04 / 10I P0-07）。
 * 必须在 Svelte `$effect` 内调用，确保响应依赖读取发生在 `untrack` 之外。
 */
export function runAiConfigSyncEffect(
  ui: ShellViewState,
  derived: ShellDerivedState,
  aiConfigController: AppAiConfigController,
): void {
  if (!settingsStore.isLoaded || !ui.aiConfigState.bootstrapped) {
    return;
  }
  void settingsStore.aiSaveRevision;
  void settingsStore.endpointBindingRequired;
  if (derived.aiRecoveryBlocked || settingsStore.endpointBindingRequired) {
    if (
      ui.aiConfigState.configConfirmed ||
      draftStore.confirmedAiConfigBinding !== null
    ) {
      const onlyUnbound =
        !settingsStore.endpointConfirmationRequired &&
        (settingsStore.recoveryBlockCode === 'unbound_endpoint_credential' ||
          settingsStore.endpointBindingRequired);
      untrack(() => {
        void aiConfigController.clearBackendConfig({
          markRecoveryBlocked: true,
          unboundCredentialOnly: onlyUnbound,
          blockReason:
            settingsStore.recoveryBlockReason ??
            ui.aiConfigState.recoveryBlockReason ??
            (settingsStore.endpointBindingRequired
              ? '已保存的 API Key 尚未绑定 AI 端点，已阻断自动同步与 AI 生成（绝不静默回落默认端点），请在设置页核对 Base URL 并重新保存 API Key 以建立端点绑定'
              : null),
        });
      });
    }
    return;
  }
  const aiSnapshot = settingsStore.ai;
  const fingerprint = computeAiSyncFingerprint(aiSnapshot);
  if (fingerprint !== aiConfigController.getLastSyncedFingerprint()) {
    untrack(() => {
      void aiConfigController.syncRuntimeConfig(aiSnapshot);
    });
  }
}

/** 创建带去重指纹的原生菜单状态同步器（10F P0-07 / 11B / 11C） */
export function createNativeMenuSynchronizer(
  ui: ShellViewState,
  derived: ShellDerivedState,
) {
  let lastMenuSyncSerialized: string | null = null;

  /** 必须在 Svelte `$effect` 内调用，读取最新响应式快照并在指纹变化时向后端发送 menu.sync */
  function syncNow(): void {
    const built = buildNativeMenuSyncPayload({
      actionIds: APP_SHELL_NATIVE_MENU_ACTION_IDS,
      snapshot: repoStore.snapshot,
      repoId: repoStore.activeRepoId,
      selectionEpoch: repoStore.selectionGeneration,
      windowLabel: derived.currentWindowLabel,
      focusScope: actionsStore.activeFocusScope,
      isTextInputFocused: actionsStore.isTextInputFocused,
      isBusy: derived.isAnyOperationBusy,
      allowMessageOnlyAmend: derived.allowMessageOnlyAmendNow,
      hasSelection: derived.selectedFileEntry !== null,
      hasStagedChanges: repoStore.hasStagedChanges,
      hasUnstagedChanges:
        repoStore.snapshot !== null &&
        repoStore.snapshot.allowedActions.canStage,
      hasActiveOperation: repoStore.hasActiveOperation,
      hasUpstream: derived.hasUpstream,
      activeView: ui.activeView,
      diffViewMode: ui.diffViewMode,
      ignoreWhitespace: ui.ignoreWhitespace,
      sidebarVisible: ui.sidebarVisible,
      amendActive: draftStore.amend,
      canAmendCurrentRepo: draftStore.canAmendCurrentRepo,
      amendBaselineLoading: draftStore.amendBaselineLoading,
      canCommitNow: derived.canCommitNow,
      canAiGenerateNow: derived.canAiGenerateNow,
      canFetchNow: derived.canFetchNow,
      canPullNow: derived.canPullNow,
      canPushNow: derived.canPushNow,
      canNewBranchNow: derived.canNewBranchNow,
      canCheckoutBranchNow: derived.canCheckoutBranchNow,
      canNewTagNow: derived.canNewTagNow,
      canManageRemotesNow: derived.canManageRemotesNow,
      canUndoNow: derived.canUndoNow,
      isUndoPreviewOpen: derived.undoPreviewOpen,
      isModalOpen: derived.isModalOpen,
      needsRecovery: derived.activeRepoNeedsRecovery,
      isSyncWriteBlocked: derived.isSyncWriteBlocked,
      canStageNow: derived.canStageWorkingCopyNow,
      canUnstageNow: derived.canUnstageWorkingCopyNow,
      canContinueOperationNow: derived.canContinueOperationNow,
      canSkipOperationNow: derived.canSkipOperationNow,
      canAbortOperationNow: derived.canAbortOperationNow,
      canAmendToggleNow: derived.canAmendToggleNow,
      isCheckedFallback: (id) => actionsStore.isChecked(id),
    });
    if (built.serialized === lastMenuSyncSerialized) {
      return;
    }
    lastMenuSyncSerialized = built.serialized;
    if (!isTauriRuntime() && getIpcTransportAdapter() === null) {
      return;
    }
    untrack(() => {
      void invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
        actionId: `menu.sync:${built.serialized}`,
        repoId: built.repoId,
      }).catch(() => {
        // 原生菜单同步失败不阻断前端交互；清空去重指纹允许下次状态变化重试
        if (lastMenuSyncSerialized === built.serialized) {
          lastMenuSyncSerialized = null;
        }
      });
    });
  }

  return { syncNow };
}

/** 切仓或仓库选择代次变化时的按仓忙碌态同步、垂直拖动取消与旧仓分支对话框完整清理（P0-04 / C-R1-P1-09 / P1-04 / P1-05） */
export function runRepoSwitchCleanupEffect(
  ui: ShellViewState,
  repoOperationState: RepoOperationState,
  cancelVerticalDrag: () => void,
  clearRemotesTagsIfRepoMismatch?: (activeRepoId: string | null) => void,
): void {
  const activeId = repoStore.activeRepoId;
  const activeGen = repoStore.selectionGeneration;
  untrack(() => {
    const prevRepoId = ui.lastObservedBusyRepoId;
    const prevGen = ui.lastObservedSelectionGeneration;
    const repoChanged =
      prevRepoId !== undefined &&
      activeId !== prevRepoId;
    const generationChanged =
      prevGen !== undefined &&
      activeGen !== prevGen;
    if (
      (repoChanged || generationChanged) &&
      prevRepoId !== undefined &&
      prevRepoId !== null
    ) {
      // R5-P1-01 / R6-P1-03 / R10-P1-01：仅在真正切仓或会话代次变更时清理已离开旧会话遗留的工作副本恢复锁（作废旧会话确认资格，持久未核实远端状态仍按仓库保留）；同仓切视图绝不清理
      repoOperationState.clearRepoNeedsRecovery(prevRepoId, {
        scope: 'working_copy',
        generation: prevGen,
        sessionCleanup: true,
      });
    }
    if ((repoChanged || generationChanged) && activeId !== null) {
      // W4B-R1-P1-05：回切存在未核实远端/Prune 状态的仓库时，立即为新会话建立新的双确认恢复锁
      repoOperationState.rehydratePersistentRecoveryForSession?.(
        activeId,
        activeGen,
      );
    }
    if (repoChanged) {
      repoOperationState.syncRepoStoreBusyForActiveRepo();
    }
    if (
      (prevRepoId === undefined || repoChanged || generationChanged) &&
      (undoStore.activeRepoId !== activeId ||
        undoStore.activeSelectionGeneration !== activeGen)
    ) {
      undoStore.setActiveRepo(activeId, {
        selectionGeneration: activeGen,
        refresh: activeId !== null,
      });
    }
    ui.lastObservedBusyRepoId = activeId;
    ui.lastObservedSelectionGeneration = activeGen;
    cancelVerticalDrag();
    if (
      ui.branchOpDialog !== null &&
      (ui.branchOpDialog.repoId !== activeId ||
        ui.branchOpDialog.generation !== activeGen)
    ) {
      ui.branchOpDialog = null;
    }
    const createDialogScopeMismatch =
      ui.branchCreateDialogRepoId !== null &&
      (ui.branchCreateDialogRepoId !== activeId ||
        ui.branchCreateDialogGeneration !== activeGen);
    if (
      activeId === null ||
      repoChanged ||
      generationChanged ||
      createDialogScopeMismatch
    ) {
      ui.resetBranchCreateDialogState();
      ui.resetWave3Dialogs();
      ui.resetWave4Dialogs();
      if (activeId === null || repoChanged || generationChanged) {
        clearRemotesTagsIfRepoMismatch?.(activeId);
      }
      ui.hunkDiscardDialogOpen = false;
      ui.fileDiscardDialogOpen = false;
    }
  });
}

/** 挂载浏览器级窗口 resize、beforeunload 与系统明暗主题媒体查询监听，返回统一解绑函数 */
export function attachShellBrowserEnvListeners(deps: {
  onWindowResize: () => void;
  onBeforeUnload: () => void;
  onSystemColorSchemeChange: (prefersDark: boolean) => void;
}): () => void {
  if (typeof window !== 'undefined') {
    deps.onWindowResize();
    window.addEventListener('resize', deps.onWindowResize);
    window.addEventListener('beforeunload', deps.onBeforeUnload);
  }

  let mediaQuery: MediaQueryList | null = null;
  const handleColorSchemeChange = (event: MediaQueryListEvent): void => {
    deps.onSystemColorSchemeChange(event.matches);
  };
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    mediaQuery = window.matchMedia('(prefers-color-scheme: dark)');
    deps.onSystemColorSchemeChange(mediaQuery.matches);
    mediaQuery.addEventListener?.('change', handleColorSchemeChange);
  }

  return () => {
    if (typeof window !== 'undefined') {
      window.removeEventListener('resize', deps.onWindowResize);
      window.removeEventListener('beforeunload', deps.onBeforeUnload);
    }
    mediaQuery?.removeEventListener?.('change', handleColorSchemeChange);
  };
}

/** 挂载主壳运行期监听、窗口几何协同、动作链、IPC 订阅与冷启动引导，返回严格反向顺序的清理函数 */
export function mountShellRuntimeServices(deps: {
  ui: ShellViewState;
  derived: ShellDerivedState;
  nativeLayout: NativeLayoutController;
  repoPipeline: ShellRepoPipeline;
  interactions: ShellWorkspaceInteractions;
  aiConfigController: AppAiConfigController;
  snapshotUpdatedEvent: string;
  registerPrimaryActions: (
    actionDeps: ShellActionRegistrationDeps,
  ) => { dispose: () => void };
}): () => void {
  const { ui, derived, nativeLayout, repoPipeline, interactions } = deps;
  ui.isShellMounted = true;
  // 挂载伊始按当前 ui.themeMode 对账同步文档根节点 data-theme，清除可能残留的脏主题属性
  syncDocumentThemeDataset(ui.themeMode);
  // 挂载伊始同步对齐 layoutStore 与 repoStore 的初始作用域与 selectionEpoch，避免冷启动瞬间失配
  layoutStore.bindRepoScope(repoStore.activeRepoId, {
    selectionEpoch: repoStore.selectionGeneration,
  });
  interactions.syncFocusFromDom();

  const cleanupBrowserEnv = attachShellBrowserEnvListeners({
    onWindowResize: () => {
      layoutStore.setViewportWidth(nativeLayout.resolveWorkspaceViewportWidth());
    },
    onBeforeUnload: () => {
      nativeLayout.clearNativeBoundsCommitTimer();
      void layoutStore.flush();
    },
    onSystemColorSchemeChange: (prefersDark) => {
      ui.systemPrefersDark = prefersDark;
    },
  });

  let mounted = true;
  const fileDropHandler = createNativeFileDropHandler({
    isMounted: () => mounted,
    isCloneInFlight: () => ui.activeCloneCloseCoordinator?.isActive() === true,
    getWindowLabel: () => derived.currentWindowLabel,
    setHovering: (hovering) => {
      ui.fileDragHovering = hovering;
    },
    nextOperationId: (prefix) => generateUniqueOperationId(prefix),
    handleWindowFocusResult: interactions.bookmarkClone.handleToolbarWindowFocusResult,
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    sanitizeError: sanitizeToolbarError,
  });

  const nativeWindowLifecycle = attachNativeWindowLifecycle({
    activeBridge: nativeLayout.resolveActiveWindowBridge(),
    isMounted: () => mounted,
    coordinateInFlightCloneBeforeWindowClose:
      interactions.bookmarkClone.coordinateInFlightCloneBeforeWindowClose,
    onBeforeClose: () => {
      nativeLayout.clearNativeBoundsCommitTimer();
      nativeLayout.verticalDragController.cancel('dispose');
    },
    resolveWorkspaceViewportWidth: nativeLayout.resolveWorkspaceViewportWidth,
    isCurrentRepoAndLayoutScope: nativeLayout.isCurrentRepoAndLayoutScope,
    isApplyingRestoredBounds: nativeLayout.isApplyingRestoredBounds,
    scheduleNativeBoundsCommit: nativeLayout.scheduleNativeBoundsCommit,
    onFileDropEvent: fileDropHandler.handleDropEvent,
  });

  const shellActionDeps = interactions.buildActionRegistrationDeps(
    nativeWindowLifecycle.flushAndCloseNativeWindow,
  );
  const actionRegistration = deps.registerPrimaryActions(shellActionDeps);
  const unregisterShellFallbackActions =
    registerShellFallbackHandlers(shellActionDeps);

  const ipcSubscriptions = attachShellIpcSubscriptions({
    isMounted: () => mounted,
    handleWindowClosedLabel: interactions.bookmarkClone.handleWindowClosedLabel,
    handleRepoClosedId: (closedRepoId) => {
      interactions.bookmarkClone.handleRepoClosedId(closedRepoId);
      undoStore.removeRepo(closedRepoId);
    },
    syncStoresAfterSnapshotApplied: repoPipeline.syncStoresAfterSnapshotApplied,
    handleBroadcastSnapshot: repoPipeline.handleBroadcastSnapshot,
    events: {
      snapshotUpdated: deps.snapshotUpdatedEvent,
      windowClosed: WINDOW_CLOSED_EVENT,
      repoClosed: REPO_CLOSED_EVENT,
    },
  });

  void bootstrapWindowRepositoryOnStartup({
    windowLabel: derived.currentWindowLabel,
    isMounted: () => mounted,
    repo: repoStore,
    onBoundSnapshotLoaded: (boundSnap) => {
      repoPipeline.syncStoresAfterSnapshotApplied(boundSnap, true);
    },
    onFallbackNoRepoLayout: (selectionEpoch) =>
      nativeLayout.loadAndRestoreRepoLayout(null, selectionEpoch),
  });
  void deps.aiConfigController.bootstrap({ isMounted: () => mounted });

  return () => {
    mounted = false;
    ui.isShellMounted = false;
    fileDropHandler.reset();
    clearDocumentThemeDataset();
    nativeWindowLifecycle.cleanup();
    ipcSubscriptions.cleanup();
    nativeLayout.clearNativeBoundsCommitTimer();
    nativeLayout.verticalDragController.dispose();
    cleanupBrowserEnv();
    undoStore.closeUndoPreview({ force: true });
    unregisterShellFallbackActions();
    actionRegistration.dispose();
  };
}
