// 工作台导航、书签/Clone 流程、键盘焦点监听与主壳动作依赖装配。
import type {
  BranchOperationResponse,
  CommandError,
  FileStatusEntry,
  NativeWindowBridge,
} from '$lib/ipc';
import type { FocusStore } from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import { undoStore } from '$stores/undo.svelte';
import { createBookmarkCloneWorkflow } from './bookmark-clone-workflow';
import type { ShellBranchOperations } from './branch-operations-bundle';
import { createKeyboardFocusController } from './keyboard-focus-controller';
import { generateUniqueOperationId } from './operation-id';
import type { ShellActionRegistrationDeps } from './shell-action-registration';
import type { ShellDerivedState } from './shell-derived.svelte';
import type { ShellRepoPipeline } from './shell-repo-pipeline';
import { createShellViewNavigation } from './shell-view-navigation';
import type { ShellViewState } from './shell-view-state.svelte';
import type { ShellSyncOperations } from './sync-operations-bundle';

/** 视图导航装配显式依赖 */
export interface ShellNavigationWiringDeps {
  ui: ShellViewState;
  repoPipeline: ShellRepoPipeline;
  executeCheckoutRef: (
    ref: string,
    options?: { rethrowError?: boolean; expectedTargetOid?: string | null },
  ) => Promise<BranchOperationResponse | null>;
  isStagedStatus: (status: FileStatusEntry['indexStatus']) => boolean;
  isUnstagedStatus: (status: FileStatusEntry['worktreeStatus']) => boolean;
}

/** 装配视图切换、历史选区、侧栏选择与主题模式控制器 */
export function createShellNavigationWiring(deps: ShellNavigationWiringDeps) {
  const { ui, repoPipeline } = deps;
  return createShellViewNavigation({
    getActiveView: () => ui.activeView,
    setActiveView: (view) => {
      ui.activeView = view;
    },
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    getHistoryRefName: () => ui.historyRefName,
    setHistoryRefName: (ref) => {
      ui.historyRefName = ref;
    },
    setSelectedCommitOid: (oid) => {
      ui.selectedCommitOid = oid;
    },
    getRepoRefs: () => ui.repoRefs,
    loadRefsForActiveRepo: repoPipeline.loadRefsForActiveRepo,
    executeCheckoutRef: deps.executeCheckoutRef,
    getSelectedFilePath: () => ui.selectedFilePath,
    setSelectedFilePath: (path) => {
      ui.selectedFilePath = path;
    },
    setDiffBasis: (basis) => {
      ui.diffBasis = basis;
    },
    isStagedStatus: deps.isStagedStatus,
    isUnstagedStatus: deps.isUnstagedStatus,
    setThemeModeState: (mode) => {
      ui.themeMode = mode;
    },
  });
}

/** 视图导航返回类型 */
export type ShellNavigation = ReturnType<typeof createShellNavigationWiring>;

/** 工作台交互域装配显式依赖 */
export interface ShellWorkspaceInteractionsDeps {
  ui: ShellViewState;
  derived: ShellDerivedState;
  focusStore: FocusStore;
  repoPipeline: ShellRepoPipeline;
  viewNav: ShellNavigation;
  branchOps: ShellBranchOperations;
  syncOps: ShellSyncOperations;
  sanitizeToolbarError: (error: CommandError) => CommandError;
  deriveDefaultBookmarkName: (worktreePath: string) => string;
  getStageablePaths: (files: readonly FileStatusEntry[]) => readonly string[];
  getUnstageablePaths: (files: readonly FileStatusEntry[]) => readonly string[];
  resolveActiveWindowBridge: () => NativeWindowBridge | null;
}

/** 装配书签/Clone 工作流、全局键盘焦点控制器及主壳动作注册依赖构造器 */
export function createShellWorkspaceInteractions(
  deps: ShellWorkspaceInteractionsDeps,
) {
  const { ui, derived, repoPipeline, viewNav, branchOps, syncOps } = deps;

  const bookmarkClone = createBookmarkCloneWorkflow({
    isShellMounted: () => ui.isShellMounted,
    getWindowLabel: () => derived.currentWindowLabel,
    getActiveView: () => ui.activeView,
    getExternalOpenWindowRegistry: () => ui.externalOpenWindowRegistry,
    setExternalOpenWindowRegistry: (next) => {
      ui.externalOpenWindowRegistry = next;
    },
    setBookmarksSnapshot: (next) => {
      ui.bookmarksSnapshot = next;
    },
    setExternalBookmarksSnapshot: (next) => {
      ui.externalBookmarksSnapshot = next;
    },
    getOpenQuicklyGeneration: () => ui.openQuicklyGeneration,
    setOpenQuicklyGeneration: (next) => {
      ui.openQuicklyGeneration = next;
    },
    setOpenQuicklyOpen: (open) => {
      ui.openQuicklyOpen = open;
    },
    getPendingCloneRequest: () => ui.pendingCloneRequest,
    setPendingCloneRequest: (next) => {
      ui.pendingCloneRequest = next;
    },
    getActiveCloneCloseCoordinator: () => ui.activeCloneCloseCoordinator,
    setActiveCloneCloseCoordinator: (next) => {
      ui.activeCloneCloseCoordinator = next;
    },
    setNotice: (notice) => {
      ui.setShellNotice(notice);
    },
    sanitizeToolbarError: deps.sanitizeToolbarError,
    nextOperationId: (prefix) => generateUniqueOperationId(prefix),
    deriveDefaultBookmarkName: deps.deriveDefaultBookmarkName,
    switchToWorkingCopyView: viewNav.switchToWorkingCopyView,
    handleIncomingSnapshot: repoPipeline.handleIncomingSnapshot,
    getActiveRepoLabel: () => derived.activeRepoLabel,
    isModalOpen: () => ui.isModalOpen(),
  });

  const keyboardFocus = createKeyboardFocusController({
    focusStore: deps.focusStore,
    isModalOpen: () => ui.isModalOpen(),
    getKeyboardPlatform: () => derived.keyboardPlatform,
    getActiveView: () => ui.activeView,
    getActiveToolbarController: () => ui.activeToolbarController,
    getSelectedFileEntry: () => derived.selectedFileEntry,
    getAllowMessageOnlyAmendNow: () => derived.allowMessageOnlyAmendNow,
    getHasUpstream: () => derived.hasUpstream,
    getIsAnyOperationBusy: () => derived.isAnyOperationBusy,
    getIsRepoNeedsRecovery: () => derived.activeRepoNeedsRecovery,
    getIsWorkingCopyWriteBlocked: () => derived.isWorkingCopyWriteBlocked,
    getCanFetchNow: () => derived.canFetchNow,
    getCanPullNow: () => derived.canPullNow,
    getCanPushNow: () => derived.canPushNow,
    getCanNewBranchNow: () => derived.canNewBranchNow,
    getCanCheckoutBranchNow: () => derived.canCheckoutBranchNow,
    getCanCommitNow: () => derived.canCommitNow,
    getCanAiGenerateNow: () => derived.canAiGenerateNow,
    getActivePullStrategy: () => derived.activePullStrategy,
    runSyncFetch: syncOps.runSyncFetch,
    runSyncPull: syncOps.runSyncPull,
    runSyncPush: syncOps.runSyncPush,
    openCloneDialogFromAction: bookmarkClone.openCloneDialogFromAction,
    switchToWorkingCopyView: viewNav.switchToWorkingCopyView,
    switchToBookmarksView: viewNav.switchToBookmarksView,
    switchToHistoryView: viewNav.switchToHistoryView,
    switchToStashesView: viewNav.switchToStashesView,
    openStashSaveDialog: () => {
      if (!derived.isWorkingCopyWriteBlocked) {
        ui.openStashSaveDialog();
      }
    },
    openNewBranchDialog: branchOps.openNewBranchDialog,
    openCheckoutBranchDialog: branchOps.openCheckoutBranchDialog,
    openNewTagDialog: () => {
      if (derived.canNewTagNow) {
        ui.openTagDialog({ mode: 'create' });
      }
    },
    getCanUndoNow: () => derived.canUndoNow,
    openUndoPreview: () => {
      // W1B-R1-P2-01 / W1B-R1-P1-03：打开预览与等待响应解耦，并同步传入当前已知快照版本基线
      if (derived.canUndoNow) {
        const activeSnap =
          repoStore.snapshot !== null &&
          repoStore.snapshot.repoId === repoStore.activeRepoId
            ? repoStore.snapshot
            : null;
        void undoStore.openUndoPreview({
          baselineStateVersion: activeSnap?.stateVersion ?? null,
          baselineIndexVersion: activeSnap?.indexVersion ?? null,
        });
      }
    },
    handleToggleAmendAction: repoPipeline.handleToggleAmendAction,
    handleCommitAction: repoPipeline.handleCommitAction,
  });

  /** 构建注册生产主壳动作链与兜底处理器所需的依赖集合 */
  function buildActionRegistrationDeps(
    flushAndCloseNativeWindow: (forceDestroy: boolean) => Promise<void>,
  ): ShellActionRegistrationDeps {
    return {
      getDiffViewMode: () => ui.diffViewMode,
      setDiffViewMode: (mode) => {
        ui.diffViewMode = mode;
      },
      getIgnoreWhitespace: () => ui.ignoreWhitespace,
      setIgnoreWhitespace: (next) => {
        ui.ignoreWhitespace = next;
      },
      getSidebarVisible: () => ui.sidebarVisible,
      setSidebarVisible: (visible) => {
        ui.sidebarVisible = visible;
      },
      getSettingsOpen: () => ui.settingsOpen,
      setSettingsOpen: (open) => {
        ui.settingsOpen = open;
      },
      getRepoIdentitySaving: () => ui.repoIdentitySaving,
      getOpenQuicklyOpen: () => ui.openQuicklyOpen,
      openOpenQuicklyPanel: bookmarkClone.openOpenQuicklyPanel,
      closeOpenQuicklyPanel: bookmarkClone.closeOpenQuicklyPanel,
      getShellNotice: () => ui.activeShellNotice,
      setShellNotice: (notice) => {
        ui.setShellNotice(notice);
      },
      getSelectedFileEntry: () => derived.selectedFileEntry,
      getIsAnyOperationBusy: () => derived.isAnyOperationBusy,
      isModalOpen: () => ui.isModalOpen(),
      isWorkingCopyWriteBlocked: () => derived.isWorkingCopyWriteBlocked,
      isSyncWriteBlocked: () => derived.isSyncWriteBlocked,
      getActivePullStrategy: () => derived.activePullStrategy,
      getStageablePaths: deps.getStageablePaths,
      getUnstageablePaths: deps.getUnstageablePaths,
      switchToWorkingCopyView: viewNav.switchToWorkingCopyView,
      switchToHistoryView: () => viewNav.switchToHistoryView(),
      switchToStashesView: viewNav.switchToStashesView,
      switchToBookmarksView: viewNav.switchToBookmarksView,
      openStashSaveDialog: () => {
        if (!derived.isWorkingCopyWriteBlocked) {
          ui.stashSaveDialogOpen = true;
        }
      },
      handleToggleAmendAction: repoPipeline.handleToggleAmendAction,
      handleCommitAction: repoPipeline.handleCommitAction,
      runStageOrUnstagePaths: repoPipeline.runStageOrUnstagePaths,
      runRepoOperationExit: repoPipeline.runRepoOperationExit,
      runRevertContinue: () =>
        repoPipeline.historyOps.revertContinue().catch(() => undefined),
      requestRevertAbortConfirm: () => {
        ui.openRevertAbortDialog();
      },
      runSyncFetch: syncOps.runSyncFetch,
      runSyncPull: syncOps.runSyncPull,
      runSyncPush: syncOps.runSyncPush,
      openNewBranchDialog: branchOps.openNewBranchDialog,
      openCheckoutBranchDialog: branchOps.openCheckoutBranchDialog,
      openManageRemotesDialog: () => {
        if (derived.canManageRemotesNow) {
          ui.openRemoteDialog({ mode: 'add' });
        }
      },
      openNewTagDialog: () => {
        if (derived.canNewTagNow) {
          ui.openTagDialog({ mode: 'create' });
        }
      },
      canUndoNow: () => derived.canUndoNow,
      openUndoPreview: () => {
        if (derived.canUndoNow) {
          const activeSnap =
            repoStore.snapshot !== null &&
            repoStore.snapshot.repoId === repoStore.activeRepoId
              ? repoStore.snapshot
              : null;
          void undoStore.openUndoPreview({
            baselineStateVersion: activeSnap?.stateVersion ?? null,
            baselineIndexVersion: activeSnap?.indexVersion ?? null,
          });
        }
      },
      openCloneDialogFromAction: bookmarkClone.openCloneDialogFromAction,
      minimizeNativeWindow: async () => {
        const bridge = deps.resolveActiveWindowBridge();
        if (bridge !== null) {
          await bridge.minimize().catch(() => {});
        }
      },
      flushAndCloseNativeWindow,
    };
  }

  return {
    bookmarkClone,
    syncFocusFromDom: keyboardFocus.syncFocusFromDom,
    attachDomListeners: keyboardFocus.attachDomListeners,
    buildActionRegistrationDeps,
  };
}

/** 书签与 Clone 流程控制器类型 */
export type ShellBookmarkCloneWorkflow = ReturnType<typeof createBookmarkCloneWorkflow>;

/** 工作台交互域装配返回类型 */
export type ShellWorkspaceInteractions = ReturnType<typeof createShellWorkspaceInteractions>;
