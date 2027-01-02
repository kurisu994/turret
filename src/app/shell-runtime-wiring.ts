// 应用壳无环依赖注入装配（DI Composition Root）：仅按拓扑串联已拆分的独立领域模块，不含业务逻辑或状态机。
import type {
  CommandError,
  FileStatusEntry,
  NativeWindowBridge,
  RepoSnapshot,
} from '$lib/ipc';
import { actionsStore } from '$stores/actions.svelte';
import { draftStore } from '$stores/draft.svelte';
import { createFocusStore } from '$stores/focus.svelte';
import { settingsStore } from '$stores/settings.svelte';
import type { ActivityControllerState } from '../components/toolbar/Activity.types';
import type { ActivityController } from './activity-types';
import type {
  ImagePreviewReleaser,
  ImagePreviewResolver,
} from './preview-types';
import { createAiActivityCoordinator } from './ai-activity-coordinator';
import { createAppAiConfigController } from './ai-config';
import { createShellBranchOperations } from './branch-operations-bundle';
import { createNativeLayoutController } from './native-layout-controller';
import { createRemoteOperations } from './remote-operations';
import { createRepoOperationState } from './repo-operation-state.svelte';
import { APP_SHELL_DELIVERED_WAVES } from './shell-constants';
import { createShellDerivedState } from './shell-derived.svelte';
import { createShellRepoPipeline } from './shell-repo-pipeline';
import { createNativeMenuSynchronizer } from './shell-runtime-effects';
import { createShellSlotBindings } from './shell-slot-bindings';
import { createShellViewState } from './shell-view-state.svelte';
import {
  createShellNavigationWiring,
  createShellWorkspaceInteractions,
} from './shell-workspace-interactions';
import { createShellSyncOperations } from './sync-operations-bundle';
import { createTagOperations } from './tag-operations';

/** 应用壳运行期依赖注入入参（由 App.svelte 注入组件级纯函数与响应式 Props Getter） */
export interface ShellRuntimeWiringDeps {
  getWindowLabelProp: () => string | undefined;
  getWindowBridgeProp: () => NativeWindowBridge | null | undefined;
  getResolvePreviewProp: () => ImagePreviewResolver | undefined;
  getReleasePreviewProp: () => ImagePreviewReleaser | undefined;
  defaultResolvePreview: ImagePreviewResolver;
  defaultReleasePreview: ImagePreviewReleaser;
  activityController: ActivityController & {
    getState: () => ActivityControllerState;
    subscribe: (listener: () => void) => () => void;
    dispose: () => void;
  };
  invokeRefreshRepoSnapshot: (repoId: string) => Promise<RepoSnapshot>;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  invokeCancelBackendOperation: (
    operationId: string,
    repoId: string | null,
  ) => Promise<void>;
  redactActivityText: (text: string) => string;
  deriveDefaultBookmarkName: (worktreePath: string) => string;
  getStageablePaths: (files: readonly FileStatusEntry[]) => readonly string[];
  getUnstageablePaths: (files: readonly FileStatusEntry[]) => readonly string[];
  isStagedStatus: (status: FileStatusEntry['indexStatus']) => boolean;
  isUnstagedStatus: (status: FileStatusEntry['worktreeStatus']) => boolean;
}

/** 串联应用壳全部独立领域模块并返回分组句柄 */
export function createShellRuntimeWiring(deps: ShellRuntimeWiringDeps) {
  const appFocusStore = createFocusStore({
    actions: actionsStore,
    deliveredWaves: APP_SHELL_DELIVERED_WAVES,
  });
  const repoOperationState = createRepoOperationState({
    setFocusBusy: (busy) => appFocusStore.setBusy(busy),
  });
  const ui = createShellViewState();

  const aiConfigController = createAppAiConfigController({
    settings: settingsStore,
    draft: draftStore,
    onStateChange: (nextState) => {
      ui.aiConfigState = nextState;
    },
  });
  const aiActivityCoordinator = createAiActivityCoordinator({
    draft: draftStore,
    activity: deps.activityController,
  });

  const derived = createShellDerivedState({
    ui,
    repoOperationState,
    aiConfigController,
    getActivityState: () => deps.activityController.getState(),
    getWindowLabelProp: deps.getWindowLabelProp,
    getResolvePreviewProp: deps.getResolvePreviewProp,
    getReleasePreviewProp: deps.getReleasePreviewProp,
    defaultResolvePreview: deps.defaultResolvePreview,
    defaultReleasePreview: deps.defaultReleasePreview,
    deriveDefaultBookmarkName: deps.deriveDefaultBookmarkName,
  });

  const nativeLayout = createNativeLayoutController({
    getWindowBridge: deps.getWindowBridgeProp,
    isShellMounted: () => ui.isShellMounted,
    getWorkspaceColumnsEl: () => ui.workspaceColumnsEl,
    setActiveVerticalSplitter: (splitter) => {
      ui.activeVerticalSplitter = splitter;
    },
  });

  const repoPipeline = createShellRepoPipeline({
    ui,
    derived,
    focusStore: appFocusStore,
    repoOperationState,
    activityController: deps.activityController,
    aiConfigController,
    aiActivityCoordinator,
    cancelVerticalDrag: () =>
      nativeLayout.verticalDragController.cancel('repo_switch'),
    loadAndRestoreRepoLayout: (repoId, epoch) =>
      nativeLayout.loadAndRestoreRepoLayout(repoId, epoch),
    invokeRefreshRepoSnapshot: deps.invokeRefreshRepoSnapshot,
    sanitizeToolbarError: deps.sanitizeToolbarError,
    invokeCancelBackendOperation: deps.invokeCancelBackendOperation,
  });

  const viewNav = createShellNavigationWiring({
    ui,
    repoPipeline,
    executeCheckoutRef: (ref, options) =>
      branchOps.executeCheckoutRef(ref, options),
    isStagedStatus: deps.isStagedStatus,
    isUnstagedStatus: deps.isUnstagedStatus,
  });

  const branchOps = createShellBranchOperations({
    ui,
    derived,
    repoOperationState,
    activityController: deps.activityController,
    repoPipeline,
    switchToWorkingCopyView: viewNav.switchToWorkingCopyView,
    sanitizeToolbarError: deps.sanitizeToolbarError,
    invokeCancelBackendOperation: deps.invokeCancelBackendOperation,
  });

  const syncOps = createShellSyncOperations({
    ui,
    derived,
    repoOperationState,
    activityController: deps.activityController,
    repoPipeline,
    switchToWorkingCopyView: viewNav.switchToWorkingCopyView,
    sanitizeToolbarError: deps.sanitizeToolbarError,
    redactActivityText: deps.redactActivityText,
    invokeCancelBackendOperation: deps.invokeCancelBackendOperation,
  });

  const remoteOps = createRemoteOperations({
    activityController: deps.activityController,
    repoOperationState,
    invokeCancelBackendOperation: deps.invokeCancelBackendOperation,
    cancelActiveSyncOperation: syncOps.cancelActiveSyncOperation,
    isSameActiveRepoSession: repoPipeline.isSameActiveRepoSession,
    isAnyOperationBusy: () => derived.isAnyOperationBusy,
    rescanRepoSnapshot: repoPipeline.rescanRepoSnapshot,
    loadRefsForActiveRepo: repoPipeline.loadRefsForActiveRepo,
    loadRemotesForActiveRepo: repoPipeline.loadRemotesForActiveRepo,
    acceptTransactionalRemotes: repoPipeline.acceptTransactionalRemotes,
    syncStoresAfterSnapshotApplied: repoPipeline.syncStoresAfterSnapshotApplied,
    applyTransactionalRepoAndRefs: repoPipeline.applyTransactionalRepoAndRefs,
    getHistoryRefName: () => ui.historyRefName,
    setHistoryRefName: (ref) => {
      ui.historyRefName = ref;
    },
    bumpHistoryRefreshSeq: () => {
      ui.historyRefreshSeq += 1;
    },
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    sanitizeToolbarError: deps.sanitizeToolbarError,
    redactActivityText: deps.redactActivityText,
  });

  const tagOps = createTagOperations({
    activityController: deps.activityController,
    repoOperationState,
    invokeCancelBackendOperation: deps.invokeCancelBackendOperation,
    cancelActiveSyncOperation: syncOps.cancelActiveSyncOperation,
    executeCheckoutRef: branchOps.executeCheckoutRef,
    isSameActiveRepoSession: repoPipeline.isSameActiveRepoSession,
    isAnyOperationBusy: () => derived.isAnyOperationBusy,
    rescanRepoSnapshot: repoPipeline.rescanRepoSnapshot,
    loadRefsForActiveRepo: repoPipeline.loadRefsForActiveRepo,
    loadTagsForActiveRepo: repoPipeline.loadTagsForActiveRepo,
    syncStoresAfterSnapshotApplied: repoPipeline.syncStoresAfterSnapshotApplied,
    applyTransactionalRepoAndRefs: repoPipeline.applyTransactionalRepoAndRefs,
    getCurrentRemotes: () => derived.activeRepoRemotes,
    getCurrentRemotesRevision: () => derived.activeRepoRemotesRevision,
    getCurrentTags: () => derived.activeRepoTags,
    bumpHistoryRefreshSeq: () => {
      ui.historyRefreshSeq += 1;
    },
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    sanitizeToolbarError: deps.sanitizeToolbarError,
    redactActivityText: deps.redactActivityText,
  });

  const interactions = createShellWorkspaceInteractions({
    ui,
    derived,
    focusStore: appFocusStore,
    repoPipeline,
    viewNav,
    branchOps,
    syncOps,
    sanitizeToolbarError: deps.sanitizeToolbarError,
    deriveDefaultBookmarkName: deps.deriveDefaultBookmarkName,
    getStageablePaths: deps.getStageablePaths,
    getUnstageablePaths: deps.getUnstageablePaths,
    resolveActiveWindowBridge: nativeLayout.resolveActiveWindowBridge,
  });

  const nativeMenuSync = createNativeMenuSynchronizer(ui, derived);

  const slotBindings = createShellSlotBindings({
    ui,
    shellDerived: derived,
    repoOperationState,
    appFocusStore,
    repoPipeline,
    viewNav,
    branchOps,
    syncOps,
    tagOps,
    bookmarkClone: interactions.bookmarkClone,
  });

  /** 卸载时按既有顺序释放定时器、同步通道、AI 活动协同器、拖动控制器与活动面板 */
  function dispose(): void {
    ui.isShellMounted = false;
    nativeLayout.clearNativeBoundsCommitTimer();
    repoOperationState.closeAllSyncChannels();
    aiActivityCoordinator.dispose();
    nativeLayout.verticalDragController.dispose();
    deps.activityController.dispose();
  }

  return {
    appFocusStore,
    repoOperationState,
    ui,
    shellDerived: derived,
    aiConfigController,
    aiActivityCoordinator,
    nativeLayout,
    repoPipeline,
    viewNav,
    branchOps,
    syncOps,
    remoteOps,
    tagOps,
    interactions,
    nativeMenuSync,
    slotBindings,
    dispose,
  };
}
