// 顶层核心插槽（Toolbar / Sidebar / Working Copy / DiffViewer）声明式 Props 适配器：
// - 动态响应式字段采用 getter 访问器直连 Svelte 5 Runes 状态，保留细粒度追踪；
// - 全部事件回调在工厂创建时一次性固化为稳定引用，避免子组件 $effect 因回调重建而重复卸载重绑。
import {
  normalizeCommandError,
  repoOpenInEditor,
  type CommandError,
  type DiffBasis,
  type RefEntry,
} from '$lib/ipc';
import { actionsStore } from '$stores/actions.svelte';
import { draftStore } from '$stores/draft.svelte';
import type { FocusStore } from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import type { DiffViewMode } from '../components/diff-viewer/diffViewerModel';
import type { ToolbarController } from '../components/toolbar/Toolbar.types';
import { normalizeOptionalCommitOid } from './branch-input';
import type { ShellBranchOperations } from './branch-operations-bundle';
import { resolveFullRefNameForEntry } from './ref-tree';
import {
  APP_SHELL_DELIVERED_ACTION_IDS,
  APP_SHELL_DELIVERED_WAVES,
  APP_SHELL_NATIVE_MENU_ACTION_IDS,
} from './shell-constants';
import type { RepoOperationState } from './repo-operation-state.svelte';
import type { ShellDerivedState } from './shell-derived.svelte';
import type { ShellRepoPipeline } from './shell-repo-pipeline';
import type { ShellViewState } from './shell-view-state.svelte';
import type {
  ShellBookmarkCloneWorkflow,
  ShellNavigation,
} from './shell-workspace-interactions';
import type { ShellSyncOperations } from './sync-operations-bundle';

/** 顶层插槽 Props 适配器依赖 */
export interface ShellSlotBindingsDeps {
  ui: ShellViewState;
  shellDerived: ShellDerivedState;
  repoOperationState: RepoOperationState;
  appFocusStore: FocusStore;
  repoPipeline: ShellRepoPipeline;
  viewNav: ShellNavigation;
  branchOps: ShellBranchOperations;
  syncOps: ShellSyncOperations;
  bookmarkClone: ShellBookmarkCloneWorkflow;
}

/** 创建顶层插槽组件的稳定响应式 Props 映射对象 */
export function createShellSlotBindings(deps: ShellSlotBindingsDeps) {
  const {
    ui,
    shellDerived,
    repoOperationState,
    appFocusStore,
    repoPipeline,
    viewNav,
    branchOps,
    syncOps,
    bookmarkClone,
  } = deps;

  /** 同步 Diff 视图模式并更新对应动作勾选态（工作区与历史详情共用） */
  const handleDiffViewModeChange = (nextMode: DiffViewMode): void => {
    ui.diffViewMode = nextMode;
    actionsStore.setChecked('view.diff_unified', nextMode === 'unified');
    actionsStore.setChecked('view.diff_split', nextMode === 'split');
  };

  /** 同步忽略空白开关并更新对应动作勾选态（工作区与历史详情共用） */
  const handleIgnoreWhitespaceChange = (nextIgnore: boolean): void => {
    ui.ignoreWhitespace = nextIgnore;
    actionsStore.setChecked('view.ignore_whitespace', nextIgnore);
  };

  // 稳定事件回调引用（防止子组件 $effect 因匿名函数重建而重复卸载重绑）
  const onFetchRepo = async (): Promise<void> => {
    await syncOps.runSyncFetch();
  };
  const onPullRepo = async (): Promise<void> => {
    await syncOps.runSyncPull({ strategy: shellDerived.activePullStrategy });
  };
  const onPushRepo = async (): Promise<void> => {
    await syncOps.runSyncPush();
  };
  const onNewBranchAction = (): void => {
    branchOps.openNewBranchDialog(null);
  };
  const onCancelSync = (opId?: string | null): Promise<boolean> =>
    syncOps.cancelActiveSyncOperation(opId);
  const onControllerReady = (ctrl: ToolbarController | null): void => {
    ui.activeToolbarController = ctrl;
  };
  const onToggleActivity = (nextOpen: boolean): void => {
    ui.activityOpen = nextOpen;
  };
  const onNewBranchFrom = (entry: RefEntry): void => {
    branchOps.openNewBranchDialog(resolveFullRefNameForEntry(entry));
  };
  const onCreateTrackingBranch = (entry: RefEntry): void => {
    branchOps.openCreateTrackingBranchDialog(entry);
  };
  /** 在分离头状态横幅点击「在此创建分支」时，严格校验 40/64 位 OID 格式与当前快照一致，并以 commit_oid 模式打开对话框（P1-01 / P2-05） */
  const onCreateBranchAtHead = (headOid: string): void => {
    const snap = repoStore.snapshot;
    if (
      snap === null ||
      snap.headKind !== 'Detached' ||
      !snap.allowedActions.canCreateBranchAtHead
    ) {
      return;
    }
    const normalizedOid = normalizeOptionalCommitOid(headOid);
    const snapshotOid = normalizeOptionalCommitOid(snap.headOid);
    if (
      normalizedOid === null ||
      snapshotOid === null ||
      normalizedOid !== snapshotOid
    ) {
      return;
    }
    branchOps.openNewBranchDialog(normalizedOid, {
      startPointKind: 'commit_oid',
    });
  };
  const onContinueOperation = (): Promise<void> =>
    repoPipeline.runRepoOperationExit('continue');
  const onSkipOperation = (): Promise<void> =>
    repoPipeline.runRepoOperationExit('skip');
  const onAbortOperation = (): Promise<void> =>
    repoPipeline.runRepoOperationExit('abort');
  /** 统一清理底栏与状态横幅的当前错误：同步清理 repoStore.lastError 与当前仓库 syncActivity.lastError */
  const onDismissStatusError = (): void => {
    const repoId = repoStore.activeRepoId;
    if (repoId !== null) {
      const currentSync = repoOperationState.getStoredSyncActivity(repoId);
      if (currentSync?.active) {
        // 同步在途时仅清理本次同步刚产生的错误（如取消失败），避免误清其他未处理错误
        repoStore.clearErrorForSource(repoId, 'sync');
        repoOperationState.updateRepoSyncActivity(repoId, (prev) => ({
          ...prev,
          lastError: null,
        }));
        return;
      }
      repoOperationState.updateRepoSyncActivity(repoId, (prev) => ({
        ...prev,
        lastError: null,
      }));
    }
    repoStore.setError(null);
  };
  const onDismissError = (): void => {
    onDismissStatusError();
  };
  const onOpenAiSettings = (): void => {
    ui.settingsTab = 'ai';
    ui.settingsOpen = true;
  };
  const onStagePaths = (paths: string[]): Promise<void> =>
    repoPipeline.runStageOrUnstagePaths('stage', paths);
  const onUnstagePaths = (paths: string[]): Promise<void> =>
    repoPipeline.runStageOrUnstagePaths('unstage', paths);
  /** 在系统外部编辑器中打开冲突文件：共享按仓在途态严格防跨入口并发重入，切仓/关仓后自动忽略过期结果与错误 */
  const onOpenInEditor = async (repoPath: string): Promise<void> => {
    const targetRepoId = repoStore.snapshot?.repoId ?? repoStore.activeRepoId;
    if (targetRepoId === null) {
      return;
    }
    const capturedGen = repoStore.selectionGeneration;
    if (!repoPipeline.isSameActiveRepoSession(targetRepoId, capturedGen)) {
      return;
    }
    const launchToken = repoOperationState.tryBeginEditorLaunch(
      targetRepoId,
      capturedGen,
      repoPath,
    );
    if (launchToken === null) {
      return;
    }
    try {
      const result = await repoOpenInEditor({
        repoId: targetRepoId,
        path: repoPath,
      });
      if (!repoPipeline.isSameActiveRepoSession(targetRepoId, capturedGen)) {
        return;
      }
      if (!result.opened) {
        const notOpenedError: CommandError = {
          code: 'IoError',
          message: '外部编辑器未能成功打开目标文件，请重试',
          retryable: true,
          details: { repoId: targetRepoId, path: repoPath },
        };
        throw notOpenedError;
      }
    } catch (err) {
      if (!repoPipeline.isSameActiveRepoSession(targetRepoId, capturedGen)) {
        return;
      }
      throw normalizeCommandError(err);
    } finally {
      repoOperationState.finishEditorLaunch(targetRepoId, launchToken);
    }
  };
  const onBasisChange = (nextBasis: DiffBasis): void => {
    ui.diffBasis = nextBasis;
  };

  /** Toolbar.svelte 响应式 Props 适配器 */
  const toolbarProps = {
    get activeView() {
      return ui.activeView;
    },
    get snapshot() {
      return repoStore.snapshot;
    },
    get windowLabel() {
      return shellDerived.currentWindowLabel;
    },
    get selectionEpoch() {
      return repoStore.selectionGeneration;
    },
    get repoGeneration() {
      return repoStore.selectionGeneration;
    },
    actions: actionsStore,
    get focusScope() {
      return actionsStore.activeFocusScope;
    },
    get isTextInputFocused() {
      return actionsStore.isTextInputFocused;
    },
    get hasSelection() {
      return shellDerived.selectedFileEntry !== null;
    },
    get hasUpstream() {
      return shellDerived.hasUpstream;
    },
    get allowMessageOnlyAmend() {
      return shellDerived.allowMessageOnlyAmendNow;
    },
    get isBusy() {
      return shellDerived.isAnyOperationBusy;
    },
    get platform() {
      return shellDerived.keyboardPlatform;
    },
    deliveredWaves: APP_SHELL_DELIVERED_WAVES,
    deliveredActionIds: APP_SHELL_DELIVERED_ACTION_IDS,
    get openWindowsByRepoId() {
      return shellDerived.openWindowsByRepoId;
    },
    enableM11cControls: true,
    get refs() {
      return shellDerived.activeRepoRefs;
    },
    get upstreamStatus() {
      return shellDerived.upstreamStatus;
    },
    get syncState() {
      return shellDerived.activeSyncActivityForCurrentRepo;
    },
    get pullStrategy() {
      return shellDerived.activePullStrategy;
    },
    get rejectedNonFastForward() {
      return shellDerived.activePushRejectedNff;
    },
    get nonFastForwardDetail() {
      return shellDerived.activePushNffDetail;
    },
    get nonFastForwardRefreshFailed() {
      return shellDerived.activePushNffRefreshFailed;
    },
    get nonFastForwardRefreshError() {
      return shellDerived.activePushNffRefreshError;
    },
    get nonFastForwardRefreshStatus() {
      return shellDerived.activePushNffRefreshStatus;
    },
    get branchCreateDialogOpen() {
      return ui.branchCreateDialogOpen;
    },
    get branchCreateOpenToken() {
      return ui.branchCreateOpenToken;
    },
    get branchDefaultStartPoint() {
      return ui.branchDefaultStartPoint;
    },
    get branchDefaultStartPointKind() {
      return ui.branchDefaultStartPointKind;
    },
    get branchDefaultName() {
      return ui.branchDefaultName;
    },
    get branchDefaultTrackUpstream() {
      return ui.branchDefaultTrackUpstream;
    },
    get branchDefaultUpstreamLabel() {
      return ui.branchDefaultUpstreamLabel;
    },
    get canFetch() {
      return shellDerived.canFetchNow;
    },
    get canPull() {
      return shellDerived.canPullNow;
    },
    get canPush() {
      return shellDerived.canPushNow;
    },
    get canNewBranch() {
      return shellDerived.canNewBranchNow;
    },
    get canCheckoutBranch() {
      return shellDerived.canCheckoutBranchNow;
    },
    get activityOpen() {
      return ui.activityOpen;
    },
    get activitySummary() {
      return shellDerived.toolbarActivitySummary;
    },
    nativeMenuActionIds: APP_SHELL_NATIVE_MENU_ACTION_IDS,
    onOpenQuickly: bookmarkClone.openOpenQuicklyPanel,
    onRefreshRepo: repoPipeline.handleRefreshRepo,
    onFetchRepo,
    onPullRepo,
    onPushRepo,
    onNewBranchAction,
    onCheckoutBranchAction: branchOps.openCheckoutBranchDialog,
    onSyncFetch: syncOps.handleToolbarSyncFetch,
    onSyncPull: syncOps.handleToolbarSyncPull,
    onPullStrategyChange: syncOps.handlePullStrategyChange,
    onSyncPush: syncOps.handleToolbarSyncPush,
    onCancelSync,
    onDismissSyncError: syncOps.handleDismissSyncError,
    onRequestPullAfterNff: syncOps.handleRequestPullAfterNff,
    onCheckoutBranch: viewNav.handleToolbarCheckoutBranch,
    onCreateBranch: branchOps.executeCreateBranch,
    onBranchCreateDialogOpenChange: branchOps.handleBranchCreateDialogOpenChange,
    onControllerReady,
    onWindowFocusRepoResult: bookmarkClone.handleToolbarWindowFocusResult,
    onSnapshotUpdated: repoPipeline.handleIncomingSnapshot,
    onToggleActivity,
  };

  /** Sidebar.svelte 响应式 Props 适配器 */
  const sidebarProps = {
    get workingCopyChangeCount() {
      return repoStore.snapshot?.files.length ?? 0;
    },
    get branches() {
      return shellDerived.sidebarBranches;
    },
    get remotes() {
      return shellDerived.sidebarRemotes;
    },
    get tags() {
      return shellDerived.sidebarTags;
    },
    get refTree() {
      return shellDerived.activeRepoRefs;
    },
    get headKind() {
      return repoStore.snapshot?.headKind ?? null;
    },
    get headOid() {
      return repoStore.snapshot?.headOid ?? null;
    },
    get headBranch() {
      return repoStore.snapshot?.headBranch ?? null;
    },
    get canCreateBranchAtHead() {
      return repoStore.snapshot?.allowedActions.canCreateBranchAtHead ?? false;
    },
    get selectedRef() {
      return shellDerived.sidebarSelectedRef;
    },
    get branchesDirty() {
      return shellDerived.sidebarBranchesDirty;
    },
    get isBusy() {
      return shellDerived.isAnyOperationBusy;
    },
    get branchesDisabled() {
      return shellDerived.activeRepoNeedsRecovery;
    },
    get selectedId() {
      return shellDerived.sidebarSelectedId;
    },
    deliveredWaves: APP_SHELL_DELIVERED_WAVES,
    focus: appFocusStore,
    get platform() {
      return shellDerived.keyboardPlatform;
    },
    // UI-2 收拢重复导航：由顶部单条主工具栏提供单一 Bookmarks 仓库切换入口，侧栏专注当前仓库导航与分支树
    showBookmarksEntry: false,
    get bookmarksSelected() {
      return ui.activeView === 'bookmarks';
    },
    onSelect: viewNav.handleSidebarSelect,
    onSelectBookmarks: viewNav.switchToBookmarksView,
    onBrowseRef: viewNav.handleSidebarBrowseRef,
    onCheckoutRef: viewNav.handleSidebarCheckoutRef,
    onCreateTrackingBranch,
    onNewBranchFrom,
    onRenameBranch: branchOps.openRenameBranchDialog,
    onDeleteBranch: branchOps.openDeleteBranchDialog,
    onMergeIntoCurrent: branchOps.openMergeBranchDialog,
    onRebaseCurrentOnto: branchOps.openRebaseBranchDialog,
    onCreateBranchAtHead,
  };

  /** Working Copy 状态横幅 Props 适配器 */
  const statusBannerProps = {
    get snapshot() {
      return repoStore.snapshot;
    },
    get lastError() {
      return repoStore.lastError;
    },
    get isBusy() {
      return shellDerived.isAnyOperationBusy;
    },
    get pendingEditorPath() {
      return shellDerived.activePendingEditorPath;
    },
    onCreateBranchAtHead,
    onContinueOperation,
    onSkipOperation,
    onAbortOperation,
    onOpenInEditor,
    onRetryError: repoPipeline.handleStatusBannerRetryError,
    onDismissError,
  };

  /** Working Copy AI 生成控件 Props 适配器 */
  const aiControlsProps = {
    store: draftStore,
    actions: actionsStore,
    get snapshot() {
      return repoStore.snapshot;
    },
    get aiConfigured() {
      return shellDerived.aiReadiness.configured;
    },
    get aiUnconfiguredReason() {
      return shellDerived.aiReadiness.reason ?? undefined;
    },
    allowAmendWithoutStaged: true,
    get isBusy() {
      return shellDerived.isAnyOperationBusy;
    },
    get platform() {
      return shellDerived.keyboardPlatform;
    },
    listenGlobalShortcut: false,
    disableLocalShortcutListener: true,
    onGenerateStart: repoPipeline.handleAiGenerateStart,
    onOpenAiSettings,
  };

  /** Working Copy 提交说明表单 Props 适配器 */
  const composerProps = {
    store: draftStore,
    get snapshot() {
      return repoStore.snapshot;
    },
    get refs() {
      return shellDerived.activeRepoRefs;
    },
    get isBusy() {
      return shellDerived.isAnyOperationBusy;
    },
    commitExecutor: repoPipeline.executeRepoCommit,
    refreshSnapshot: repoPipeline.rescanRepoSnapshot,
    onCommitSuccess: repoPipeline.handleCommitSuccess,
    onSnapshotRefreshed: repoPipeline.handleIncomingSnapshot,
    onAmendChange: repoPipeline.handleComposerAmendChange,
  };

  /** Working Copy 变更文件列表 Props 适配器 */
  const fileListProps = {
    get repoId() {
      return repoStore.activeRepoId;
    },
    get files() {
      return repoStore.snapshot?.files ?? [];
    },
    get allowedActions() {
      return repoStore.snapshot?.allowedActions;
    },
    get isBusy() {
      return shellDerived.isAnyOperationBusy;
    },
    get pendingEditorPath() {
      return shellDerived.activePendingEditorPath;
    },
    get selectedPath() {
      return ui.selectedFilePath;
    },
    focus: appFocusStore,
    onSelectFile: viewNav.handleSelectFile,
    onStagePaths,
    onUnstagePaths,
    onStageAll: onStagePaths,
    onUnstageAll: onUnstagePaths,
    onOpenInEditor,
  };

  /** Working Copy 右栏 DiffViewer Props 适配器 */
  const diffViewerProps = {
    get target() {
      return shellDerived.diffTarget;
    },
    get fileStatus() {
      return shellDerived.selectedFileEntry;
    },
    get basis() {
      return ui.diffBasis;
    },
    get viewMode() {
      return ui.diffViewMode;
    },
    get ignoreWhitespace() {
      return ui.ignoreWhitespace;
    },
    get theme() {
      return shellDerived.resolvedDiffTheme;
    },
    get resolvePreview() {
      return shellDerived.effectiveResolvePreview;
    },
    get releasePreview() {
      return shellDerived.effectiveReleasePreview;
    },
    onBasisChange,
    onViewModeChange: handleDiffViewModeChange,
    onIgnoreWhitespaceChange: handleIgnoreWhitespaceChange,
  };

  return {
    handleDiffViewModeChange,
    handleIgnoreWhitespaceChange,
    onDismissStatusError,
    toolbarProps,
    sidebarProps,
    statusBannerProps,
    aiControlsProps,
    composerProps,
    fileListProps,
    diffViewerProps,
  };
}
