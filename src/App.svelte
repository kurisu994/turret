<script module lang="ts">
  // 主应用壳公共纯函数与控制器按领域拆分至 src/app/*.ts；此处保留具名导出兼容层
  export type { AppProps } from './app/app-props';
  export { resolveCurrentWindowLabel } from './app/app-props';

  export type {
    AppAiBootstrapOutcome,
    AppAiConfigController,
    AppAiConfigControllerOptions,
    AppAiConfigState,
  } from './app/ai-config';
  export {
    computeAiSyncFingerprint,
    createAppAiConfigController,
    syncLocalAiConfigVersionFloor,
  } from './app/ai-config';

  export type {
    AiActivityCoordinator,
    AiActivityCoordinatorOptions,
  } from './app/ai-activity-coordinator';
  export { createAiActivityCoordinator } from './app/ai-activity-coordinator';

  export {
    resolveFileAndDiffBasisAfterSnapshot,
    resolveSelectedFileTogglePaths,
  } from './app/file-selection';

  export type {
    VerticalDragCancelReason,
    VerticalDragScope,
    VerticalDragSessionMeta,
    VerticalPointerEventLike,
    VerticalSplitterDragController,
    VerticalSplitterDragControllerOptions,
    VerticalWindowTargetLike,
  } from './app/vertical-splitter';
  export { createVerticalSplitterDragController } from './app/vertical-splitter';

  export { createProductionImagePreviewResolver } from './app/image-preview';
  export { bootstrapWindowRepositoryOnStartup } from './app/repo-bootstrap';

  export type {
    NativeWindowCloseController,
    NativeWindowCloseControllerOptions,
    NativeWindowCloseOutcome,
    NativeWindowCloseOutcomeKind,
  } from './app/window-close';
  export { createNativeWindowCloseController } from './app/window-close';

  export type {
    SyncActivityState,
    SyncBusinessOutcomeKind,
    SyncOutcomeResolution,
    SyncOperationKind,
  } from './app/sync-outcome';
  export {
    classifySyncOperationOutcome,
    createIdleSyncActivityState,
    isBranchConflictError,
    isLocalChangesOverwrittenConflict,
    isSnapshotInConflictOrOperation,
    isSyncAuthWaitingPhaseName,
  } from './app/sync-outcome';

  export { generateUniqueOperationId } from './app/operation-id';

  export type { BranchWritePartialOutcome } from './app/branch-input';
  export {
    isBranchTargetOidChangedError,
    normalizeOptionalCommitOid,
    parseBranchWritePartialOutcome,
    validatePlainBranchNameInput,
  } from './app/branch-input';

  export type { RepoUpstreamStatus } from './app/ref-tree';
  export {
    computeRefsFingerprint,
    deriveRepoHasUpstream,
    deriveRepoUpstreamStatus,
    isEmptyPlaceholderRefTree,
    isRefTreeConsistentWithSnapshot,
    resolveFullRefNameForEntry,
    shouldAcceptTransactionalRefs,
  } from './app/ref-tree';

  export {
    isAmendMessageOnlyReady,
    isRepoCommitReady,
  } from './app/commit-readiness';

  export type { ExternalOpenWindowRegistry } from './app/window-registry';
  export {
    applyWindowFocusToExternalRegistry,
    pruneExternalRegistryWithBookmarks,
    removeRepoFromExternalWindowRegistry,
    removeWindowFromExternalWindowRegistry,
  } from './app/window-registry';
</script>

<script lang="ts">
  // Turret 生产主应用壳：Tower 经典三栏可调布局、M1.0/M1.1 全组件生产接线（Toolbar/Activity/Sidebar/OpenQuickly/Bookmarks/CloneDialog/CommitList/CommitDetails/WorkingCopySplit/StatusBanner/AiControls/Composer/FileList/DiffViewer/ImageDiff/MetadataDiff/Settings/RepoIdentity）、双端动作路由、原生窗口几何同步与后端事件订阅
  import { onDestroy, onMount, untrack } from 'svelte';
  import {
    M11B_NATIVE_MENU_ACTION_IDS,
    M11B_SHELL_DELIVERED_ACTION_IDS,
  } from '$lib/actions';
  import {
    IPC_COMMANDS,
    getIpcTransportAdapter,
    invokeCommand,
    isTauriRuntime,
    normalizeCommandError,
    type BookmarkStoreSnapshot,
    type DiffBasis,
    type FileStatusEntry,
    type PullStrategy,
    type RefTreeSnapshot,
    type RepoSnapshot,
    type SyncOperationResponse,
  } from '$lib/ipc';
  import {
    PRODUCTION_DELIVERED_WAVES,
    actionsStore,
    registerProductionShellActions,
  } from '$stores/actions.svelte';
  import { draftStore } from '$stores/draft.svelte';
  import {
    createFocusStore,
    detectKeyboardPlatform,
    type KeyboardPlatform,
    type SidebarBranchInput,
    type SidebarRemoteInput,
    type SidebarTagInput,
  } from '$stores/focus.svelte';
  import {
    computeVerticalSplitterAriaBounds,
    layoutStore,
    type VerticalSplitterAriaBounds,
    type VerticalSplitterKind,
  } from '$stores/layout.svelte';
  import { repoStore } from '$stores/repo.svelte';
  import {
    settingsStore,
  } from '$stores/settings.svelte';
  import Bookmarks, {
    deriveDefaultBookmarkName,
    type BookmarksCloneRequest,
  } from './components/bookmarks/Bookmarks.svelte';
  import CloneDialog, {
    type CloneDialogCloseCoordinator,
  } from './components/bookmarks/CloneDialog.svelte';
  import OpenQuickly, {
    type OpenQuicklyOpenResult,
  } from './components/bookmarks/OpenQuickly.svelte';
  import CommitList from './components/commit-list/CommitList.svelte';
  import CommitDetails from './components/commit-list/CommitDetails.svelte';
  import Sidebar from './components/sidebar/Sidebar.svelte';
  import Toolbar, {
    invokeRefreshRepoSnapshot,
    sanitizeToolbarError,
    type ToolbarActivitySummary,
    type ToolbarController,
  } from './components/toolbar/Toolbar.svelte';
  import type {
    SyncFetchTriggerPayload,
    SyncPullTriggerPayload,
  } from './components/toolbar/Sync.svelte';
  import type { PushTriggerPayload } from './components/toolbar/Push.svelte';
  import Activity, {
    createActivityController,
    invokeCancelBackendOperation,
    redactActivityText,
    type ActivityControllerState,
  } from './components/toolbar/Activity.svelte';
  import WorkingCopySplit from './components/working-copy/WorkingCopySplit.svelte';
  import StatusBanner from './components/working-copy/StatusBanner.svelte';
  import AiControls from './components/working-copy/AiControls.svelte';
  import Composer from './components/working-copy/Composer.svelte';
  import FileList, {
    getStageablePaths,
    getUnstageablePaths,
    isStagedStatus,
    isUnstagedStatus,
  } from './components/working-copy/FileList.svelte';
  import DiffViewer, {
    type DiffSelectionTarget,
    type DiffViewMode,
  } from './components/diff-viewer/DiffViewer.svelte';
  import ImageDiff, {
    defaultReleaseImagePreview,
    type ImagePreviewReleaser,
    type ImagePreviewResolver,
  } from './components/diff-viewer/ImageDiff.svelte';
  import MetadataDiff from './components/diff-viewer/MetadataDiff.svelte';
  import BranchOpDialog from './app/BranchOpDialog.svelte';
  import SettingsDrawer from './app/SettingsDrawer.svelte';
  import ShellNotices from './app/ShellNotices.svelte';
  import ShellViewBar from './app/ShellViewBar.svelte';
  import { createBranchDialogController } from './app/branch-dialog-controller';
  import { createKeyboardFocusController } from './app/keyboard-focus-controller';
  import { createBookmarkCloneWorkflow } from './app/bookmark-clone-workflow';
  import { createShellViewNavigation } from './app/shell-view-navigation';
  import { createCommitAiController } from './app/commit-ai-controller';
  import {
    buildDiffTarget,
    buildSidebarBranches,
    buildSidebarRemotes,
    buildSidebarTags,
    collectOpenRepoPaths,
    deriveActiveHistoryRefLabel,
    deriveBootstrapHealthText,
    findSelectedFileEntry,
    mergeOpenWindowsByRepoId,
    resolveSidebarSelectedId,
  } from './app/shell-projections';
  import { createNativeLayoutController } from './app/native-layout-controller';
  import { attachNativeWindowLifecycle } from './app/native-window-lifecycle';
  import { attachShellIpcSubscriptions } from './app/shell-ipc-subscriptions';
  import {
    buildShellActionEffects,
    buildShellActionState,
    registerShellFallbackHandlers,
    type ShellActionRegistrationDeps,
  } from './app/shell-action-registration';
  import { buildNativeMenuSyncPayload } from './app/native-menu-sync';
  import { createRefsLoader } from './app/refs-loader';
  import { createSnapshotSyncController } from './app/snapshot-sync-controller';
  import { createRepoSnapshotController } from './app/repo-snapshot-controller';
  import { createRepoWriteOperations } from './app/repo-write-operations';
  import {
    buildCheckoutDialogOptions,
    evaluateRenameDialogValidation,
    type BranchOpDialogState,
    type CheckoutDialogOption,
  } from './app/branch-dialog-model';
  import type { AppProps } from './app/app-props';
  import { resolveCurrentWindowLabel } from './app/app-props';
  import type { AppAiConfigState } from './app/ai-config';
  import {
    computeAiSyncFingerprint,
    createAppAiConfigController,
  } from './app/ai-config';
  import { createAiActivityCoordinator } from './app/ai-activity-coordinator';
  import { createProductionImagePreviewResolver } from './app/image-preview';
  import { createRepoOperationState } from './app/repo-operation-state.svelte';
  import { createBranchOperationSupport } from './app/branch-operation-support';
  import { createBranchWriteOperations } from './app/branch-write-operations';
  import { createBranchDeleteOperations } from './app/branch-delete-operations';
  import { createBranchMergeOperations } from './app/branch-merge-operations';
  import { createSyncCancellation } from './app/sync-cancellation';
  import { createSyncOperations } from './app/sync-operations';
  import { bootstrapWindowRepositoryOnStartup } from './app/repo-bootstrap';
  import { generateUniqueOperationId } from './app/operation-id';
  import type { RepoUpstreamStatus } from './app/ref-tree';
  import {
    deriveRepoUpstreamStatus,
    isRefTreeConsistentWithSnapshot,
    resolveFullRefNameForEntry,
  } from './app/ref-tree';
  import { isAmendMessageOnlyReady, isRepoCommitReady } from './app/commit-readiness';
  import type { SyncActivityState } from './app/sync-outcome';
  import type { ExternalOpenWindowRegistry } from './app/window-registry';

  let {
    resolvePreview,
    releasePreview,
    windowBridge,
    windowLabel,
  }: AppProps = $props();

  type ThemeMode = 'auto' | 'light' | 'dark';
  type ShellActiveView = 'working_copy' | 'history' | 'bookmarks';

  /** Tower 侧边栏严格五分区标识常量 */
  const TOWER_SIDEBAR_SECTIONS = [
    'WORKSPACE',
    'BRANCHES',
    'REMOTES',
    'TAGS',
    'SUBMODULES',
  ] as const;

  /** 主应用壳当前已交付波次集合（在 10F/11B/11C 基线上正式纳入 11D.1 Clone 原生菜单与快捷键） */
  const APP_SHELL_DELIVERED_WAVES: ReadonlySet<string> = new Set([
    ...PRODUCTION_DELIVERED_WAVES,
    '11B.1',
    '11B.2',
    '11B.3',
    '11C.1',
    '11C.2',
    '11C.3',
    '11D.1',
  ]);

  /** 主壳放行动作白名单（统一包含 11B 动作、11C branch.new / branch.checkout 与 11D file.clone_repo） */
  const APP_SHELL_DELIVERED_ACTION_IDS: ReadonlySet<string> = new Set([
    ...M11B_SHELL_DELIVERED_ACTION_IDS,
    'branch.new',
    'branch.checkout',
    'file.clone_repo',
  ]);

  /** 原生菜单状态同步与唯一监听清单（纳入 file.clone_repo、branch.new / branch.checkout，与工具栏及按钮能力判断完全一致） */
  const APP_SHELL_NATIVE_MENU_ACTION_IDS: readonly string[] = [
    ...M11B_NATIVE_MENU_ACTION_IDS,
    'branch.new',
    'branch.checkout',
    'file.clone_repo',
  ];

  /** 后端仓库快照版本广播事件名（与 Rust REPO_SNAPSHOT_UPDATED_EVENT 对齐） */
  const REPO_SNAPSHOT_UPDATED_EVENT = 'turret:repo-snapshot-updated';

  /** 后端窗口关闭/仓库关闭可选通知事件名（用于运行期清理外部已打开窗口映射） */
  const WINDOW_CLOSED_EVENT = 'turret:window-closed';
  const REPO_CLOSED_EVENT = 'turret:repo-closed';

  const appFocusStore = createFocusStore({
    actions: actionsStore,
    deliveredWaves: APP_SHELL_DELIVERED_WAVES,
  });

  const repoOperationState = createRepoOperationState({
    setFocusBusy: (busy) => appFocusStore.setBusy(busy),
  });
  const activityController = createActivityController();
  const defaultProductionPreviewResolver = createProductionImagePreviewResolver();

  let themeMode = $state<ThemeMode>('auto');
  let systemPrefersDark = $state<boolean>(false);
  let activeView = $state<ShellActiveView>('working_copy');
  let activeShellNotice = $state<string | null>(null);
  let openQuicklyOpen = $state<boolean>(false);
  let openQuicklyGeneration = $state<number>(0);
  let bookmarksSnapshot = $state<BookmarkStoreSnapshot | null>(null);
  /** 由主壳外部变更（如 Clone 完成后）单向推送给 Bookmarks 的最新快照，避免回流触发多余重置 */
  let externalBookmarksSnapshot = $state<BookmarkStoreSnapshot | null>(null);
  let externalOpenWindowRegistry = $state<ExternalOpenWindowRegistry>({
    windowsByRepoId: {},
    pathsByRepoId: {},
  });
  let pendingCloneRequest = $state<BookmarksCloneRequest | null>(null);
  let activeCloneCloseCoordinator: CloneDialogCloseCoordinator | null = null;
  let repoIdentitySaving = $state<boolean>(false);
  let repoRefs = $state<RefTreeSnapshot | null>(null);
  let historyRefName = $state<string | null>(null);
  let selectedCommitOid = $state<string | null>(null);
  let historyRefreshSeq = $state<number>(0);
  let branchCreateDialogOpen = $state<boolean>(false);
  let branchDefaultStartPoint = $state<string | null>(null);
  let branchOpDialog = $state<BranchOpDialogState | null>(null);
  let activityOpen = $state<boolean>(false);
  let settingsOpen = $state<boolean>(false);
  let settingsTab = $state<'ai' | 'general' | 'identity'>('ai');
  let selectedFilePath = $state<string | null>(null);
  let diffBasis = $state<DiffBasis>('Unstaged');
  let diffViewMode = $state<DiffViewMode>('unified');
  let ignoreWhitespace = $state<boolean>(false);
  let sidebarVisible = $state<boolean>(true);
  let activityStateTick = $state<number>(0);
  let workspaceColumnsEl = $state<HTMLDivElement | null>(null);
  let activeVerticalSplitter = $state<VerticalSplitterKind | null>(null);
  let lastAppliedRepoMeta: {
    repoId: string;
    headKind: RepoSnapshot['headKind'];
    headBranch: string | null;
    headOid: string | null;
    stateVersion: number;
  } | null = null;
  let activeToolbarController: ToolbarController | null = null;

  // 原生桌面窗口几何同步内部状态（非 Tauri 环境自动保持静默降级）
  let isShellMounted = false;

  // AI 后端配置同步单调确认版本号、恢复阻断态与生成绑定协同状态（R2-NEW-P0-01 / 10E P0-04 / 10I P0-07）
  let aiConfigState = $state<AppAiConfigState>({
    latestConfigVersion: 0,
    authoritativeWatermark: 0,
    authoritativeActiveVersion: null,
    confirmedConfigVersion: 0,
    confirmedBaseUrl: null,
    confirmedModel: null,
    bootstrapped: false,
    syncInFlight: false,
    syncError: null,
    recoveryBlocked: false,
    recoveryBlockReason: null,
    endpointBindingRequired: false,
    configConfirmed: false,
  });

  const aiConfigController = createAppAiConfigController({
    settings: settingsStore,
    draft: draftStore,
    onStateChange: (nextState) => {
      aiConfigState = nextState;
    },
  });

  // 原生菜单状态同步去重缓存（10F P0-07）
  let lastMenuSyncSerialized: string | null = null;

  // 记录经 Toolbar 手动刷新签发的一次性 reloadToken，用于同版本刷新安全落库
  let pendingManualRefresh: {
    repoId: string;
    generation: number;
    reloadToken: string;
  } | null = null;

  // 10E P0-06 / 10I P0-09：由导出生产协同器统一管理活跃 AI Activity 任务与真实回调收口
  const aiActivityCoordinator = createAiActivityCoordinator({
    draft: draftStore,
    activity: activityController,
  });

  const currentWindowLabel = $derived<string>(resolveCurrentWindowLabel(windowLabel));

  const aiRecoveryBlocked = $derived.by<boolean>(() => {
    void settingsStore.aiSaveRevision;
    void settingsStore.endpointBindingRequired;
    void settingsStore.hasBoundEndpoint;
    void settingsStore.ai.apiKeyConfigured;
    void aiConfigState;
    return (
      settingsStore.endpointConfirmationRequired ||
      settingsStore.recoveryBlocked ||
      settingsStore.endpointBindingRequired ||
      aiConfigController.getState().recoveryBlocked
    );
  });

  const aiConfigConfirmed = $derived<boolean>(
    !aiRecoveryBlocked &&
      aiConfigState.configConfirmed &&
      !settingsStore.endpointBindingRequired &&
      !settingsStore.endpointBindingMismatch &&
      draftStore.confirmedAiConfigBinding !== null,
  );

  const keyboardPlatform = $derived<KeyboardPlatform>(detectKeyboardPlatform());

  const activeLayout = $derived(layoutStore.layout);

  const effectiveResolvePreview = $derived<ImagePreviewResolver>(
    resolvePreview ?? defaultProductionPreviewResolver,
  );

  const effectiveReleasePreview = $derived<ImagePreviewReleaser>(
    releasePreview ?? defaultReleaseImagePreview,
  );

  const leftCenterAria = $derived<VerticalSplitterAriaBounds>(
    computeVerticalSplitterAriaBounds(
      activeLayout,
      'left-center',
      layoutStore.viewportWidth,
    ),
  );

  const centerRightAria = $derived<VerticalSplitterAriaBounds>(
    computeVerticalSplitterAriaBounds(
      activeLayout,
      'center-right',
      layoutStore.viewportWidth,
    ),
  );

  const shellLayoutStyle = $derived(
    `--sidebar-ratio: ${activeLayout.sidebarRatio}; --middle-ratio: ${activeLayout.middleRatio}; --right-ratio: ${activeLayout.rightRatio}; --sidebar-width: ${activeLayout.sidebarWidth}px; --right-panel-width: ${activeLayout.rightPanelWidth}px; --working-copy-composer-ratio: ${activeLayout.workingCopyComposerRatio};`,
  );

  const resolvedDiffTheme = $derived<'light' | 'dark'>(
    themeMode === 'dark' || (themeMode === 'auto' && systemPrefersDark)
      ? 'dark'
      : 'light',
  );

  const activityState = $derived.by<ActivityControllerState>(() => {
    void activityStateTick;
    return activityController.getState();
  });

  const toolbarActivitySummary = $derived<ToolbarActivitySummary>({
    runningCount: activityState.summary.runningCount,
    failedCount: activityState.summary.failedCount,
    completedCount: activityState.summary.completedCount,
    cancelledCount: activityState.summary.cancelledCount,
    totalCount: activityState.summary.totalCount,
    activeTitle: activityState.summary.activeTitle,
    hasRunning: activityState.summary.hasRunning,
    hasFailure: activityState.summary.hasFailure,
  });

  const openWindowsByRepoId = $derived.by<Readonly<Record<string, string>>>(() =>
    mergeOpenWindowsByRepoId(
      externalOpenWindowRegistry,
      repoStore.activeRepoId,
      currentWindowLabel,
    ),
  );

  const openRepoIds = $derived.by<readonly string[]>(() =>
    Object.keys(openWindowsByRepoId),
  );

  const openRepoPaths = $derived.by<readonly string[]>(() =>
    collectOpenRepoPaths(
      externalOpenWindowRegistry,
      repoStore.snapshot?.worktreePath,
    ),
  );

  const activeRepoRefs = $derived<RefTreeSnapshot | null>(
    repoRefs !== null && repoRefs.repoId === repoStore.activeRepoId
      ? repoRefs
      : null,
  );

  /** 当前活跃仓库展示名称（供设置抽屉「仓库身份」页签显示，无活跃仓库时为 null） */
  const activeRepoLabel = $derived.by<string | null>(() => {
    const activeId = repoStore.activeRepoId;
    if (activeId === null) {
      return null;
    }
    const worktreePath = repoStore.snapshot?.worktreePath ?? '';
    if (worktreePath.trim().length > 0) {
      return deriveDefaultBookmarkName(worktreePath);
    }
    return activeId;
  });

  /** 按明确三态（'unknown' | 'configured' | 'none'）推导当前分支上游状态（修复 R2-P1-01） */
  const upstreamStatus = $derived<RepoUpstreamStatus>(
    deriveRepoUpstreamStatus(
      repoStore.snapshot,
      activeRepoRefs,
      draftStore.amendBaseline,
    ),
  );

  /** 从三态上游派生布尔 hasUpstream，供动作上下文与菜单同步统一消费 */
  const hasUpstream = $derived<boolean>(upstreamStatus === 'configured');

  /** 按仓库隔离的在途忙碌态：仅当当前活跃仓自身有在途操作时才判定忙碌，切仓后绝不被旧仓阻塞（C-R1-P1-09） */
  const activeRepoInFlightBusy = $derived<boolean>(
    repoOperationState.isActiveRepoInFlightBusy(repoStore.activeRepoId),
  );

  /** 当前活跃仓是否存在写后状态刷新失败导致的分支恢复阻断（C-R1-P1-04） */
  const activeRepoNeedsRecovery = $derived<boolean>(
    repoOperationState.isRepoNeedsRecovery(repoStore.activeRepoId),
  );

  const activeRepoRecoveryReason = $derived<string | null>(
    repoOperationState.getRecoveryReason(repoStore.activeRepoId),
  );

  /** 全局仓库写/同步忙碌态（按当前活跃仓严格隔离，供工具栏控件、分支右键菜单、快捷键与原生菜单共享） */
  const isAnyOperationBusy = $derived<boolean>(
    repoStore.activeRepoId !== null
      ? activeRepoInFlightBusy || repoStore.isBusy
      : repoStore.isBusy,
  );

  /** 按仓库隔离的 Pull 策略（缺省 'merge'） */
  const activePullStrategy = $derived<PullStrategy>(
    repoOperationState.getPullStrategy(repoStore.activeRepoId),
  );

  /** 按 (repoId, branchName, headOid) 绑定的非快进拒推状态（Pull 成功、切分支或切仓时自动失效，P2-03） */
  const activePushNffEntry = $derived.by(() =>
    repoOperationState.getActiveNffEntry(repoStore.snapshot),
  );

  const activePushRejectedNff = $derived<boolean>(activePushNffEntry !== null);

  const activePushNffDetail = $derived<string | null>(
    activePushNffEntry?.detail ?? null,
  );

  /** 按当前活动仓库隔离的同步活动状态（A 仓错误/进度绝不串显到 B 仓） */
  const activeSyncActivityForCurrentRepo = $derived<SyncActivityState>(
    repoOperationState.getSyncActivity(repoStore.activeRepoId),
  );

  /** 工具栏、原生菜单与快捷键共享的统一能力判定 */
  const canFetchNow = $derived<boolean>(
    repoStore.snapshot !== null && !isAnyOperationBusy,
  );

  const canPullNow = $derived.by<boolean>(() => {
    const snap = repoStore.snapshot;
    return (
      snap !== null &&
      !isAnyOperationBusy &&
      upstreamStatus === 'configured' &&
      snap.operationKind === 'None' &&
      snap.conflictCount === 0 &&
      snap.headKind !== 'Detached'
    );
  });

  const canPushNow = $derived.by<boolean>(() => {
    const snap = repoStore.snapshot;
    // P2-04：Detached HEAD 下普通 Push 必然被后端拒绝，提前在主壳与原生菜单同步禁用
    return (
      snap !== null &&
      !isAnyOperationBusy &&
      snap.headKind !== 'Unborn' &&
      snap.headKind !== 'Detached' &&
      snap.headOid !== null
    );
  });

  const canNewBranchNow = $derived.by<boolean>(() => {
    const snap = repoStore.snapshot;
    if (snap === null || isAnyOperationBusy || activeRepoNeedsRecovery) {
      return false;
    }
    return !(
      snap.headKind === 'Unborn' && !snap.allowedActions.canCreateBranchAtHead
    );
  });

  const canCheckoutBranchNow = $derived<boolean>(
    repoStore.snapshot !== null && !isAnyOperationBusy && !activeRepoNeedsRecovery,
  );

  /** 当前仓库本地分支短名列表（用于重命名重名校验） */
  const activeLocalBranchNames = $derived.by<readonly string[]>(() => {
    if (activeRepoRefs !== null && activeRepoRefs.localBranches.length > 0) {
      return activeRepoRefs.localBranches.map((entry) => entry.shortName);
    }
    const snap = repoStore.snapshot;
    if (snap !== null && snap.headKind === 'Normal' && snap.headBranch !== null) {
      return [snap.headBranch];
    }
    return [];
  });

  /** Checkout... 对话框可选引用列表（本地分支、远端分支与标签） */
  const checkoutDialogOptions = $derived.by<readonly CheckoutDialogOption[]>(() =>
    buildCheckoutDialogOptions(activeRepoRefs),
  );

  /** 重命名对话框实时校验结论 */
  const renameDialogValidation = $derived.by<{
    valid: boolean;
    error: string | null;
  }>(() => evaluateRenameDialogValidation(branchOpDialog, activeLocalBranchNames));

  /** 侧边栏 Branches / RefTree 当前高亮的引用标识（仅在历史视图时同步高亮浏览目标） */
  const sidebarSelectedRef = $derived<string | null>(
    activeView === 'history' ? historyRefName : null,
  );

  /** 侧边栏 BRANCHES 区块工作区脏标记（合并权威 refTree.dirty 与当前快照未提交文件数） */
  const sidebarBranchesDirty = $derived<boolean | undefined>(
    activeRepoRefs !== null
      ? activeRepoRefs.dirty || (repoStore.snapshot?.files.length ?? 0) > 0
      : repoStore.snapshot !== null
        ? repoStore.snapshot.files.length > 0
        : undefined,
  );

  /** 计算 AI 生产配置就绪态：覆盖恢复阻断、未绑定凭据、端点绑定一致、钥匙串元数据与后端最新 configVersion 确认（R2-NEW-P0-01 / 10E P0-04 / P0-07） */
  const aiReadiness = $derived.by(() => {
    void settingsStore.ai;
    void settingsStore.aiSaveRevision;
    void settingsStore.apiKeyUnavailable;
    void settingsStore.apiKeyError;
    void settingsStore.endpointConfirmationRequired;
    void settingsStore.recoveryBlocked;
    void settingsStore.recoveryBlockReason;
    void settingsStore.endpointBindingRequired;
    void settingsStore.endpointBindingMismatch;
    void draftStore.confirmedAiConfigBinding;
    void aiConfigState;
    return aiConfigController.evaluateReadiness();
  });

  /** 统一判定当前仓库是否处于就绪且允许仅修改提交说明的 Amend 模式（R1-P1-01 / R1-P1-04） */
  const allowMessageOnlyAmendNow = $derived<boolean>(
    isAmendMessageOnlyReady(draftStore, repoStore.snapshot),
  );

  /** 统一判定当前仓库是否允许提交（与 Toolbar / 原生菜单 / Composer 保持 100% 一致） */
  const canCommitNow = $derived<boolean>(
    isRepoCommitReady(draftStore, repoStore.snapshot),
  );

  /** 统一判定当前仓库是否允许发起 AI 提交信息生成（Amend 下强制校验基准匹配且未待确认） */
  const canAiGenerateNow = $derived.by<boolean>(() => {
    const snap = repoStore.snapshot;
    if (!snap || !aiReadiness.configured) {
      return false;
    }
    if (draftStore.amend) {
      return (
        !draftStore.amendBaselineLoading &&
        draftStore.isAmendBaselineReadyFor(snap) &&
        (snap.allowedActions.hasStagedChanges || draftStore.canAmendMessageOnlyNow)
      );
    }
    return snap.allowedActions.hasStagedChanges;
  });

  /** 绑定当前 OpenQuickly 会话代次的关闭回调（旧代次迟到回调绝不误关新打开面板，R1-P2-02） */
  const activeOpenQuicklyCloseHandler = $derived.by<() => void>(() => {
    const capturedGen = openQuicklyGeneration;
    return () => {
      closeOpenQuicklyPanel(capturedGen);
    };
  });

  /** 绑定当前 OpenQuickly 会话代次的选仓回调（隔离跨代次迟到响应，R1-P2-02） */
  const activeOpenQuicklyRepoHandler = $derived.by<(result: OpenQuicklyOpenResult) => void>(() => {
    const capturedGen = openQuicklyGeneration;
    return (result: OpenQuicklyOpenResult) => {
      handleOpenQuicklyRepoResult(result, capturedGen);
    };
  });

  const sidebarBranches = $derived.by<SidebarBranchInput[]>(() =>
    buildSidebarBranches(activeRepoRefs, repoStore.snapshot),
  );

  const sidebarRemotes = $derived.by<SidebarRemoteInput[]>(() =>
    buildSidebarRemotes(activeRepoRefs),
  );

  const sidebarTags = $derived.by<SidebarTagInput[]>(() =>
    buildSidebarTags(activeRepoRefs),
  );

  const sidebarSelectedId = $derived.by<string | null>(() =>
    resolveSidebarSelectedId(activeView, historyRefName),
  );

  const activeHistoryRefLabel = $derived.by<string>(() =>
    deriveActiveHistoryRefLabel(historyRefName, repoStore.snapshot),
  );

  const selectedFileEntry = $derived.by<FileStatusEntry | null>(() =>
    findSelectedFileEntry(repoStore.snapshot, selectedFilePath),
  );

  const diffTarget = $derived.by<DiffSelectionTarget | null>(() =>
    buildDiffTarget(repoStore.snapshot, selectedFileEntry),
  );

  const bootstrapHealthText = $derived.by(() =>
    deriveBootstrapHealthText(
      repoStore.lastError,
      repoStore.bootstrap,
      repoStore.isNonTauriFallback,
    ),
  );

  const {
    verticalDragController,
    resolveActiveWindowBridge,
    clearNativeBoundsCommitTimer,
    isCurrentRepoAndLayoutScope,
    scheduleNativeBoundsCommit,
    loadAndRestoreRepoLayout,
    resolveWorkspaceViewportWidth,
    handleVerticalSplitterPointerDown,
    handleVerticalSplitterKeyDown,
    handleVerticalSplitterDoubleClick,
    handleWorkingCopyRatioChange,
    handleWorkingCopyCommitRatio,
    handleWorkingCopyCancelDrag,
    isApplyingRestoredBounds,
  } = createNativeLayoutController({
    getWindowBridge: () => windowBridge,
    isShellMounted: () => isShellMounted,
    getWorkspaceColumnsEl: () => workspaceColumnsEl,
    setActiveVerticalSplitter: (splitter) => {
      activeVerticalSplitter = splitter;
    },
  });

  const refsLoader = createRefsLoader({
    isSameActiveRepoSession,
    getRepoRefs: () => repoRefs,
    setRepoRefs: (refs) => {
      repoRefs = refs;
    },
    bumpHistoryRefreshSeq: () => {
      historyRefreshSeq += 1;
    },
    repoOperationState,
  });
  const {
    loadRefsForActiveRepo,
    resetRefsForRepoSwitch,
    acceptTransactionalRefs,
  } = refsLoader;

  const snapshotSyncController = createSnapshotSyncController({
    focusStore: appFocusStore,
    repoOperationState,
    getHasUpstream: () => hasUpstream,
    getIsAnyOperationBusy: () => isAnyOperationBusy,
    getSelectedFilePath: () => selectedFilePath,
    setSelectedFilePath: (path) => {
      selectedFilePath = path;
    },
    getDiffBasis: () => diffBasis,
    setDiffBasis: (basis) => {
      diffBasis = basis;
    },
    getLastAppliedRepoMeta: () => lastAppliedRepoMeta,
    setLastAppliedRepoMeta: (meta) => {
      lastAppliedRepoMeta = meta;
    },
    cancelVerticalDrag: () => {
      verticalDragController.cancel('repo_switch');
    },
    resetRefsForRepoSwitch,
    bumpHistoryRefreshSeq: () => {
      historyRefreshSeq += 1;
    },
    setHistoryRefName: (ref) => {
      historyRefName = ref;
    },
    setSelectedCommitOid: (oid) => {
      selectedCommitOid = oid;
    },
    setBranchCreateDialogOpen: (open) => {
      branchCreateDialogOpen = open;
    },
    setBranchDefaultStartPoint: (startPoint) => {
      branchDefaultStartPoint = startPoint;
    },
    setBranchOpDialog: (dialog) => {
      branchOpDialog = dialog;
    },
    getActiveView: () => activeView,
    setBookmarksSnapshot: (snapshot) => {
      bookmarksSnapshot = snapshot;
    },
    setExternalBookmarksSnapshot: (snapshot) => {
      externalBookmarksSnapshot = snapshot;
    },
    getExternalOpenWindowRegistry: () => externalOpenWindowRegistry,
    setExternalOpenWindowRegistry: (next) => {
      externalOpenWindowRegistry = next;
    },
    loadRefsForActiveRepo,
    loadAndRestoreRepoLayout: (repoId, epoch) =>
      loadAndRestoreRepoLayout(repoId, epoch),
  });
  const { syncStoresAfterSnapshotApplied } = snapshotSyncController;

  const repoSnapshotController = createRepoSnapshotController({
    activityController,
    repoOperationState,
    isSameActiveRepoSession,
    getRepoRefs: () => repoRefs,
    acceptTransactionalRefs,
    syncStoresAfterSnapshotApplied,
    bumpHistoryRefreshSeq: () => {
      historyRefreshSeq += 1;
    },
    getExternalOpenWindowRegistry: () => externalOpenWindowRegistry,
    getWindowLabel: () => currentWindowLabel,
    setNotice: (notice) => {
      activeShellNotice = notice;
    },
    getPendingManualRefresh: () => pendingManualRefresh,
    setPendingManualRefresh: (next) => {
      pendingManualRefresh = next;
    },
    loadRefsForActiveRepo,
    nextOperationId: (prefix) => nextOperationId(prefix),
    invokeRefreshRepoSnapshot,
  });
  const {
    applyTransactionalRepoAndRefs,
    handleIncomingSnapshot,
    handleRefreshRepo,
    rescanRepoSnapshot,
    recoverSnapshotForRepo,
  } = repoSnapshotController;

  const {
    runRepoOperationExit,
    runStageOrUnstagePaths,
    executeRepoCommit,
  } = createRepoWriteOperations({
    activityController,
    repoOperationState,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    rescanRepoSnapshot,
    syncStoresAfterSnapshotApplied,
    nextOperationId: (prefix) => nextOperationId(prefix),
  });

  const {
    switchToWorkingCopyView,
    switchToHistoryView,
    switchToBookmarksView,
    handleSelectHistoryCommit,
    handleHistoryRefChange,
    handleSidebarBrowseRef,
    handleSidebarCheckoutRef,
    handleToolbarCheckoutBranch,
    handleSelectFile,
    handleSidebarSelect,
    setThemeMode,
  } = createShellViewNavigation({
    getActiveView: () => activeView,
    setActiveView: (view) => {
      activeView = view;
    },
    setNotice: (notice) => {
      activeShellNotice = notice;
    },
    getHistoryRefName: () => historyRefName,
    setHistoryRefName: (ref) => {
      historyRefName = ref;
    },
    setSelectedCommitOid: (oid) => {
      selectedCommitOid = oid;
    },
    getRepoRefs: () => repoRefs,
    loadRefsForActiveRepo,
    executeCheckoutRef: (ref, options) => executeCheckoutRef(ref, options),
    getSelectedFilePath: () => selectedFilePath,
    setSelectedFilePath: (path) => {
      selectedFilePath = path;
    },
    setDiffBasis: (basis) => {
      diffBasis = basis;
    },
    isStagedStatus,
    isUnstagedStatus,
    setThemeModeState: (mode) => {
      themeMode = mode;
    },
  });

  const {
    handleComposerAmendChange,
    handleToggleAmendAction,
    handleCommitSuccess,
    handleCommitAction,
    handleAiGenerateStart,
  } = createCommitAiController({
    aiConfigController,
    aiActivityCoordinator,
    sanitizeToolbarError,
    getIsAnyOperationBusy: () => isAnyOperationBusy,
    setNotice: (notice) => {
      activeShellNotice = notice;
    },
    handleIncomingSnapshot,
    executeRepoCommit,
    rescanRepoSnapshot,
    loadRefsForActiveRepo,
    bumpHistoryRefreshSeq: () => {
      historyRefreshSeq += 1;
    },
  });

  /** 分支写操作共享依赖与三类控制器（Create/Checkout/Rename、Delete、Merge/Rebase） */
  const branchOperationsSupport = createBranchOperationSupport({
    activityController,
    sanitizeToolbarError,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    isAnyOperationBusy: () => isAnyOperationBusy,
    repoOperationState,
    setNotice: (notice) => {
      activeShellNotice = notice;
    },
    getHistoryRefName: () => historyRefName,
    setHistoryRefName: (ref) => {
      historyRefName = ref;
    },
    clearSelectedCommitOid: () => {
      selectedCommitOid = null;
    },
    applyTransactionalRepoAndRefs,
    loadRefsForActiveRepo,
    rescanRepoSnapshot,
    switchToWorkingCopyView,
    closeAllBranchDialogs: () => {
      branchCreateDialogOpen = false;
      branchDefaultStartPoint = null;
      branchOpDialog = null;
    },
    clearBranchDefaultStartPoint: () => {
      branchDefaultStartPoint = null;
    },
  });
  const branchWriteOperations = createBranchWriteOperations({
    activityController,
    sanitizeToolbarError,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    isAnyOperationBusy: () => isAnyOperationBusy,
    repoOperationState,
    setNotice: (notice) => {
      activeShellNotice = notice;
    },
    getHistoryRefName: () => historyRefName,
    setHistoryRefName: (ref) => {
      historyRefName = ref;
    },
    clearSelectedCommitOid: () => {
      selectedCommitOid = null;
    },
    applyTransactionalRepoAndRefs,
    loadRefsForActiveRepo,
    rescanRepoSnapshot,
    switchToWorkingCopyView,
    closeAllBranchDialogs: () => {
      branchCreateDialogOpen = false;
      branchDefaultStartPoint = null;
      branchOpDialog = null;
    },
    clearBranchDefaultStartPoint: () => {
      branchDefaultStartPoint = null;
    },
  });
  const branchDeleteOperations = createBranchDeleteOperations({
    activityController,
    sanitizeToolbarError,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    isAnyOperationBusy: () => isAnyOperationBusy,
    repoOperationState,
    setNotice: (notice) => {
      activeShellNotice = notice;
    },
    getHistoryRefName: () => historyRefName,
    setHistoryRefName: (ref) => {
      historyRefName = ref;
    },
    clearSelectedCommitOid: () => {
      selectedCommitOid = null;
    },
    applyTransactionalRepoAndRefs,
    loadRefsForActiveRepo,
    rescanRepoSnapshot,
    switchToWorkingCopyView,
    closeAllBranchDialogs: () => {
      branchCreateDialogOpen = false;
      branchDefaultStartPoint = null;
      branchOpDialog = null;
    },
    clearBranchDefaultStartPoint: () => {
      branchDefaultStartPoint = null;
    },
  });
  const branchMergeOperations = createBranchMergeOperations({
    activityController,
    sanitizeToolbarError,
    invokeCancelBackendOperation,
    isSameActiveRepoSession,
    isAnyOperationBusy: () => isAnyOperationBusy,
    repoOperationState,
    setNotice: (notice) => {
      activeShellNotice = notice;
    },
    getHistoryRefName: () => historyRefName,
    setHistoryRefName: (ref) => {
      historyRefName = ref;
    },
    clearSelectedCommitOid: () => {
      selectedCommitOid = null;
    },
    applyTransactionalRepoAndRefs,
    loadRefsForActiveRepo,
    rescanRepoSnapshot,
    switchToWorkingCopyView,
    closeAllBranchDialogs: () => {
      branchCreateDialogOpen = false;
      branchDefaultStartPoint = null;
      branchOpDialog = null;
    },
    clearBranchDefaultStartPoint: () => {
      branchDefaultStartPoint = null;
    },
  });
  const syncCancellation = createSyncCancellation({
    activityController,
    sanitizeToolbarError,
    invokeCancelBackendOperation,
    repoOperationState,
  });
  const syncOperations = createSyncOperations({
    activityController,
    sanitizeToolbarError,
    redactActivityText,
    isSameActiveRepoSession,
    isAnyOperationBusy: () => isAnyOperationBusy,
    getActiveRepoRefs: () => activeRepoRefs,
    getActivePullStrategy: () => activePullStrategy,
    repoOperationState,
    setNotice: (notice) => {
      activeShellNotice = notice;
    },
    switchToWorkingCopyView,
    loadRefsForActiveRepo,
    rescanRepoSnapshot,
    applyTransactionalRepoAndRefs,
    cancelActiveSyncOperation: syncCancellation.cancelActiveSyncOperation,
  });
  const {
    runSyncFetch,
    runSyncPull,
    runSyncPush,
    handlePullStrategyChange,
    handleDismissSyncError,
    handleRequestPullAfterNff,
  } = syncOperations;
  const { cancelActiveSyncOperation } = syncCancellation;
  const { executeCreateBranch, executeCheckoutRef, executeRenameBranch } =
    branchWriteOperations;
  const { executeDeleteBranch } = branchDeleteOperations;
  const { executeMergeOrRebaseBranch } = branchMergeOperations;

  const {
    openNewBranchDialog,
    handleBranchCreateDialogOpenChange,
    openCheckoutBranchDialog,
    openRenameBranchDialog,
    openDeleteBranchDialog,
    openMergeBranchDialog,
    openRebaseBranchDialog,
    closeBranchOpDialog,
    handleBranchOpDialogSubmit,
  } = createBranchDialogController({
    guardBranchRecoveryBlocked: (repoId) =>
      branchOperationsSupport.guardBranchRecoveryBlocked(repoId),
    isAnyOperationBusy: () => isAnyOperationBusy,
    isCanNewBranchNow: () => canNewBranchNow,
    isCanCheckoutBranchNow: () => canCheckoutBranchNow,
    getActiveRepoRefs: () => activeRepoRefs,
    getActiveLocalBranchNames: () => activeLocalBranchNames,
    getBranchOpDialog: () => branchOpDialog,
    setBranchOpDialog: (dialog) => {
      branchOpDialog = dialog;
    },
    setBranchCreateDialogOpen: (open) => {
      branchCreateDialogOpen = open;
    },
    setBranchDefaultStartPoint: (startPoint) => {
      branchDefaultStartPoint = startPoint;
    },
    setNotice: (notice) => {
      activeShellNotice = notice;
    },
    switchToWorkingCopyView,
    sanitizeToolbarError,
    isSameActiveRepoSession,
    executeRenameBranch,
    executeDeleteBranch,
    executeMergeOrRebaseBranch,
    executeCheckoutRef,
  });

  const {
    openOpenQuicklyPanel,
    closeOpenQuicklyPanel,
    handleBookmarksSnapshotUpdated,
    handleToolbarWindowFocusResult,
    handleOpenQuicklyRepoResult,
    handleBookmarksOpenRepoResult,
    handleBookmarksRepoInitialized,
    handleBookmarksRequestClone,
    openCloneDialogFromAction,
    coordinateInFlightCloneBeforeWindowClose,
    handleCloneDialogClose,
    handleCloneDialogCloned,
    handleWindowClosedLabel,
    handleRepoClosedId,
    handleRepoIdentitySaved,
  } = createBookmarkCloneWorkflow({
    isShellMounted: () => isShellMounted,
    getWindowLabel: () => currentWindowLabel,
    getActiveView: () => activeView,
    getExternalOpenWindowRegistry: () => externalOpenWindowRegistry,
    setExternalOpenWindowRegistry: (next) => {
      externalOpenWindowRegistry = next;
    },
    setBookmarksSnapshot: (next) => {
      bookmarksSnapshot = next;
    },
    setExternalBookmarksSnapshot: (next) => {
      externalBookmarksSnapshot = next;
    },
    getOpenQuicklyGeneration: () => openQuicklyGeneration,
    setOpenQuicklyGeneration: (next) => {
      openQuicklyGeneration = next;
    },
    setOpenQuicklyOpen: (open) => {
      openQuicklyOpen = open;
    },
    getPendingCloneRequest: () => pendingCloneRequest,
    setPendingCloneRequest: (next) => {
      pendingCloneRequest = next;
    },
    getActiveCloneCloseCoordinator: () => activeCloneCloseCoordinator,
    setActiveCloneCloseCoordinator: (next) => {
      activeCloneCloseCoordinator = next;
    },
    setNotice: (notice) => {
      activeShellNotice = notice;
    },
    sanitizeToolbarError,
    nextOperationId: (prefix) => nextOperationId(prefix),
    deriveDefaultBookmarkName,
    switchToWorkingCopyView,
    handleIncomingSnapshot,
    getActiveRepoLabel: () => activeRepoLabel,
  });

  const {
    syncFocusFromDom,
    attachDomListeners,
  } = createKeyboardFocusController({
    focusStore: appFocusStore,
    isModalOpen: () =>
      openQuicklyOpen ||
      pendingCloneRequest !== null ||
      branchCreateDialogOpen ||
      branchOpDialog !== null,
    getKeyboardPlatform: () => keyboardPlatform,
    getActiveView: () => activeView,
    getActiveToolbarController: () => activeToolbarController,
    getSelectedFileEntry: () => selectedFileEntry,
    getAllowMessageOnlyAmendNow: () => allowMessageOnlyAmendNow,
    getHasUpstream: () => hasUpstream,
    getIsAnyOperationBusy: () => isAnyOperationBusy,
    getCanFetchNow: () => canFetchNow,
    getCanPullNow: () => canPullNow,
    getCanPushNow: () => canPushNow,
    getCanNewBranchNow: () => canNewBranchNow,
    getCanCheckoutBranchNow: () => canCheckoutBranchNow,
    getCanCommitNow: () => canCommitNow,
    getCanAiGenerateNow: () => canAiGenerateNow,
    getActivePullStrategy: () => activePullStrategy,
    runSyncFetch,
    runSyncPull,
    runSyncPush,
    openCloneDialogFromAction,
    switchToWorkingCopyView,
    switchToBookmarksView,
    switchToHistoryView,
    openNewBranchDialog,
    openCheckoutBranchDialog,
    handleToggleAmendAction,
    handleCommitAction,
  });


  function nextOperationId(prefix: string): string {
    return generateUniqueOperationId(prefix);
  }

  /** 在每一次异步 await 返回后重验组件挂载、活跃仓库与会话代次，彻底拦截切仓迟到结果（C-R1-P1-09） */
  function isSameActiveRepoSession(
    targetRepoId: string,
    capturedGen: number,
  ): boolean {
    return (
      isShellMounted &&
      repoStore.activeRepoId === targetRepoId &&
      repoStore.selectionGeneration === capturedGen
    );
  }

  /** 刷新并恢复指定仓库在写后刷新失败后的状态与引用树（C-R1-P1-04） */
  async function recoverRepoAfterBranchRefreshFailure(
    repoId: string,
  ): Promise<boolean> {
    const capturedGen = repoStore.selectionGeneration;
    if (!isSameActiveRepoSession(repoId, capturedGen)) {
      return false;
    }
    try {
      const refreshedSnap = await rescanRepoSnapshot(repoId);
      if (!isSameActiveRepoSession(repoId, capturedGen)) {
        return false;
      }
      const freshRefs = await loadRefsForActiveRepo(repoId, capturedGen, {
        invalidateHistoryOnRefChange: true,
        snapshotOverride: refreshedSnap,
      });
      if (
        freshRefs !== null &&
        isSameActiveRepoSession(repoId, capturedGen) &&
        isRefTreeConsistentWithSnapshot(refreshedSnap, freshRefs)
      ) {
        repoOperationState.clearRepoNeedsRecovery(repoId);
        repoStore.setError(null);
        activeShellNotice = `仓库状态与引用树已刷新恢复 (state v${refreshedSnap.stateVersion})，可继续执行分支操作。`;
        return true;
      }
      return false;
    } catch (err) {
      const normalized = sanitizeToolbarError(normalizeCommandError(err));
      if (isSameActiveRepoSession(repoId, capturedGen)) {
        repoStore.setError(normalized);
        activeShellNotice = `刷新恢复失败 [${normalized.code}]：${normalized.message}`;
      }
      return false;
    }
  }

  /** 单仓身份设置触发仓库恢复重扫：经由冻结 `repo_get_snapshot` 触发后端 `recover_snapshot` 并同步最新快照（RES-R1-P1-01） */
  async function handleRepoIdentityRecover(targetRepoId: string): Promise<void> {
    const recovered = await recoverSnapshotForRepo(targetRepoId);
    if (!isShellMounted || repoStore.activeRepoId !== targetRepoId) {
      return;
    }
    handleIncomingSnapshot(recovered, { verifiedCurrentWindowOwner: true });
  }

  /** Sync.svelte Fetch 按钮触发回调（严格透传 payload.prune === false） */
  async function handleToolbarSyncFetch(
    payload: SyncFetchTriggerPayload,
  ): Promise<SyncOperationResponse | null> {
    return await runSyncFetch({
      remoteName: payload.remoteName,
      prune: payload.prune,
    });
  }

  /** Sync.svelte Pull 按钮触发回调（C-R1-P1-01：普通 Pull 保持 remoteName/branchName 为 null 尊重异名上游，仅显式选定时才传目标） */
  async function handleToolbarSyncPull(
    payload: SyncPullTriggerPayload,
  ): Promise<SyncOperationResponse | null> {
    handlePullStrategyChange(payload.strategy);
    return await runSyncPull({
      remoteName: payload.remoteName ?? null,
      branchName: payload.branchName ?? null,
      strategy: payload.strategy,
    });
  }

  /** Push.svelte Push / 显式 Publish 按钮触发回调（C-R1-P0-03：普通 Push 恒传 remoteName: null，绝不从上游推导覆盖） */
  async function handleToolbarSyncPush(
    payload: PushTriggerPayload,
  ): Promise<SyncOperationResponse | null> {
    return await runSyncPush({
      remoteName: null,
      explicitRemote: false,
      branchName: payload.publish ? (payload.branchName ?? null) : null,
      setUpstream: payload.setUpstream,
      publish: payload.publish,
    });
  }

  // ==========================================================================
  // 11C 分支写操作统一执行与对话框协同（Create / Rename / Delete / Checkout / Merge / Rebase）
  // ==========================================================================

  // 订阅 ActivityController 状态变更以驱动工具栏活动徽章与抽屉同步
  $effect(() => {
    const unsubscribe = activityController.subscribe(() => {
      untrack(() => {
        activityStateTick += 1;
      });
    });
    return () => {
      unsubscribe();
    };
  });

  // 同步 AI 生成真实终态与底层取消确认状态到对应 Activity 任务（按三元组严格匹配，10E P0-06 / 10I P0-09）
  $effect(() => {
    void draftStore.streamPhase;
    void draftStore.lastTerminalRecord;
    void draftStore.cancelLifecycleVersion;
    void draftStore.lastCancelRecord;
    if (aiActivityCoordinator.getTrackedCount() === 0) {
      return;
    }
    untrack(() => {
      aiActivityCoordinator.reconcile();
    });
  });

  // 监测 AI 非敏感配置经任意入口变更：恢复阻断/端点未确认/旧凭据未绑定期间严禁自动同步默认端点，确认后再发起单调 configVersion 后端同步（R2-NEW-P0-01 / 10E P0-04 / 10I P0-07）
  $effect(() => {
    if (!settingsStore.isLoaded || !aiConfigState.bootstrapped) {
      return;
    }
    void settingsStore.aiSaveRevision;
    void settingsStore.endpointBindingRequired;
    if (aiRecoveryBlocked || settingsStore.endpointBindingRequired) {
      if (aiConfigState.configConfirmed || draftStore.confirmedAiConfigBinding !== null) {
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
              aiConfigState.recoveryBlockReason ??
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
  });

  // 将当前活动仓库、selectionEpoch、忙碌态、选中文件、allowedActions 与视图/Amend/分支/同步/侧栏/忽略空白开关同步至后端原生菜单（10F/11B/11C 与工具栏完全同源）
  $effect(() => {
    const built = buildNativeMenuSyncPayload({
      actionIds: APP_SHELL_NATIVE_MENU_ACTION_IDS,
      snapshot: repoStore.snapshot,
      repoId: repoStore.activeRepoId,
      selectionEpoch: repoStore.selectionGeneration,
      windowLabel: currentWindowLabel,
      focusScope: actionsStore.activeFocusScope,
      isTextInputFocused: actionsStore.isTextInputFocused,
      isBusy: isAnyOperationBusy,
      allowMessageOnlyAmend: allowMessageOnlyAmendNow,
      hasSelection: selectedFileEntry !== null,
      hasStagedChanges: repoStore.hasStagedChanges,
      hasUnstagedChanges:
        repoStore.snapshot !== null &&
        repoStore.snapshot.allowedActions.canStage,
      hasActiveOperation: repoStore.hasActiveOperation,
      hasUpstream,
      activeView,
      diffViewMode,
      ignoreWhitespace,
      sidebarVisible,
      amendActive: draftStore.amend,
      canAmendCurrentRepo: draftStore.canAmendCurrentRepo,
      amendBaselineLoading: draftStore.amendBaselineLoading,
      canCommitNow,
      canAiGenerateNow,
      canFetchNow,
      canPullNow,
      canPushNow,
      canNewBranchNow,
      canCheckoutBranchNow,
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
  });

  // 切仓或仓库选择代次变化时同步按仓忙碌态、取消垂直分隔线拖动会话并关闭旧仓分支操作对话框（P0-04 / C-R1-P1-09）
  let lastObservedBusyRepoId: string | null | undefined = undefined;
  $effect(() => {
    const activeId = repoStore.activeRepoId;
    const activeGen = repoStore.selectionGeneration;
    untrack(() => {
      if (lastObservedBusyRepoId !== undefined && activeId !== lastObservedBusyRepoId) {
        repoOperationState.syncRepoStoreBusyForActiveRepo();
      }
      lastObservedBusyRepoId = activeId;
      verticalDragController.cancel('repo_switch');
      if (
        branchOpDialog !== null &&
        (branchOpDialog.repoId !== activeId || branchOpDialog.generation !== activeGen)
      ) {
        branchOpDialog = null;
      }
      if (activeId === null) {
        branchCreateDialogOpen = false;
        branchDefaultStartPoint = null;
      }
    });
  });

  // 侧边栏折叠或切入 Bookmarks 视图时取消进行中的垂直分隔线拖动，避免隐藏分隔线仍持有监听
  $effect(() => {
    const visible = sidebarVisible;
    const view = activeView;
    void visible;
    if (view === 'bookmarks' || !visible) {
      untrack(() => {
        verticalDragController.cancel('dispose');
      });
    }
  });

  onDestroy(() => {
    isShellMounted = false;
    clearNativeBoundsCommitTimer();
    repoOperationState.closeAllSyncChannels();
    aiActivityCoordinator.dispose();
    verticalDragController.dispose();
    activityController.dispose();
  });

  onMount(() => {
    isShellMounted = true;
    // 挂载伊始同步对齐 layoutStore 与 repoStore 的初始作用域与 selectionEpoch，避免冷启动瞬间失配
    layoutStore.bindRepoScope(repoStore.activeRepoId, {
      selectionEpoch: repoStore.selectionGeneration,
    });
    syncFocusFromDom();

    const handleWindowResize = (): void => {
      layoutStore.setViewportWidth(resolveWorkspaceViewportWidth());
    };
    const handleBeforeUnload = (): void => {
      clearNativeBoundsCommitTimer();
      void layoutStore.flush();
    };
    if (typeof window !== 'undefined') {
      handleWindowResize();
      window.addEventListener('resize', handleWindowResize);
      window.addEventListener('beforeunload', handleBeforeUnload);
    }

    let mediaQuery: MediaQueryList | null = null;
    const handleColorSchemeChange = (event: MediaQueryListEvent): void => {
      systemPrefersDark = event.matches;
    };
    if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
      mediaQuery = window.matchMedia('(prefers-color-scheme: dark)');
      systemPrefersDark = mediaQuery.matches;
      mediaQuery.addEventListener?.('change', handleColorSchemeChange);
    }

    let mounted = true;
    const activeBridge = resolveActiveWindowBridge();
    const nativeWindowLifecycle = attachNativeWindowLifecycle({
      activeBridge,
      isMounted: () => mounted,
      coordinateInFlightCloneBeforeWindowClose,
      onBeforeClose: () => {
        clearNativeBoundsCommitTimer();
        verticalDragController.cancel('dispose');
      },
      resolveWorkspaceViewportWidth,
      isCurrentRepoAndLayoutScope,
      isApplyingRestoredBounds,
      scheduleNativeBoundsCommit,
    });

    const shellActionDeps: ShellActionRegistrationDeps = {
      getDiffViewMode: () => diffViewMode,
      setDiffViewMode: (mode) => {
        diffViewMode = mode;
      },
      getIgnoreWhitespace: () => ignoreWhitespace,
      setIgnoreWhitespace: (next) => {
        ignoreWhitespace = next;
      },
      getSidebarVisible: () => sidebarVisible,
      setSidebarVisible: (visible) => {
        sidebarVisible = visible;
      },
      getSettingsOpen: () => settingsOpen,
      setSettingsOpen: (open) => {
        settingsOpen = open;
      },
      getRepoIdentitySaving: () => repoIdentitySaving,
      getOpenQuicklyOpen: () => openQuicklyOpen,
      openOpenQuicklyPanel,
      closeOpenQuicklyPanel,
      getShellNotice: () => activeShellNotice,
      setShellNotice: (notice) => {
        activeShellNotice = notice;
      },
      getSelectedFileEntry: () => selectedFileEntry,
      getIsAnyOperationBusy: () => isAnyOperationBusy,
      getActivePullStrategy: () => activePullStrategy,
      getStageablePaths: (files) => getStageablePaths(files),
      getUnstageablePaths: (files) => getUnstageablePaths(files),
      switchToWorkingCopyView,
      switchToHistoryView: () => switchToHistoryView(),
      switchToBookmarksView,
      handleToggleAmendAction,
      handleCommitAction,
      runStageOrUnstagePaths,
      runRepoOperationExit,
      runSyncFetch,
      runSyncPull,
      runSyncPush,
      openNewBranchDialog,
      openCheckoutBranchDialog,
      openCloneDialogFromAction,
      minimizeNativeWindow: async () => {
        const bridge = resolveActiveWindowBridge();
        if (bridge !== null) {
          await bridge.minimize().catch(() => {});
        }
      },
      flushAndCloseNativeWindow: nativeWindowLifecycle.flushAndCloseNativeWindow,
        };
    const actionRegistration = registerProductionShellActions(
      actionsStore,
      buildShellActionState(shellActionDeps),
      buildShellActionEffects(shellActionDeps),
    );
    const unregisterShellFallbackActions = registerShellFallbackHandlers(shellActionDeps);

    const ipcSubscriptions = attachShellIpcSubscriptions({
      isMounted: () => mounted,
      handleWindowClosedLabel,
      handleRepoClosedId,
      syncStoresAfterSnapshotApplied,
      events: {
        snapshotUpdated: REPO_SNAPSHOT_UPDATED_EVENT,
        windowClosed: WINDOW_CLOSED_EVENT,
        repoClosed: REPO_CLOSED_EVENT,
      },
    });

    void bootstrapWindowRepositoryOnStartup({
      windowLabel: currentWindowLabel,
      isMounted: () => mounted,
      repo: repoStore,
      onBoundSnapshotLoaded: (boundSnap) => {
        syncStoresAfterSnapshotApplied(boundSnap, true);
      },
      onFallbackNoRepoLayout: (selectionEpoch) =>
        loadAndRestoreRepoLayout(null, selectionEpoch),
    });
    void aiConfigController.bootstrap({ isMounted: () => mounted });

    return () => {
      mounted = false;
      isShellMounted = false;
      nativeWindowLifecycle.cleanup();
      ipcSubscriptions.cleanup();
      clearNativeBoundsCommitTimer();
      verticalDragController.dispose();
      if (typeof window !== 'undefined') {
        window.removeEventListener('resize', handleWindowResize);
        window.removeEventListener('beforeunload', handleBeforeUnload);
      }
      mediaQuery?.removeEventListener?.('change', handleColorSchemeChange);
      unregisterShellFallbackActions();
      actionRegistration.dispose();
    };
  });

  $effect(() => attachDomListeners());
</script>



<div
  class="turret-shell"
  style={shellLayoutStyle}
  data-active-view={activeView}
  data-amend-active={draftStore.amend ? 'true' : 'false'}
  data-diff-view-mode={diffViewMode}
  data-sidebar-visible={sidebarVisible ? 'true' : 'false'}
  data-window-label={currentWindowLabel}
  data-layout-stale-conflict={layoutStore.isWritePaused ? 'true' : 'false'}
  data-ai-config-latest-version={aiConfigState.latestConfigVersion}
  data-ai-config-confirmed-version={aiConfigState.confirmedConfigVersion}
  data-ai-config-confirmed={aiConfigConfirmed ? 'true' : 'false'}
  data-ai-recovery-blocked={aiRecoveryBlocked ? 'true' : 'false'}
>
  <!-- 顶部工具栏：正式接入 Toolbar.svelte（窗口归属校验打开、手动刷新、11C Branch/Sync/Push 组合控件、同源菜单/快捷键防重与活动切换） -->
  <div class="turret-toolbar-slot" data-testid="toolbar-slot">
    <Toolbar
      snapshot={repoStore.snapshot}
      windowLabel={currentWindowLabel}
      selectionEpoch={repoStore.selectionGeneration}
      repoGeneration={repoStore.selectionGeneration}
      actions={actionsStore}
      focusScope={actionsStore.activeFocusScope}
      isTextInputFocused={actionsStore.isTextInputFocused}
      hasSelection={selectedFileEntry !== null}
      {hasUpstream}
      allowMessageOnlyAmend={allowMessageOnlyAmendNow}
      isBusy={isAnyOperationBusy}
      platform={keyboardPlatform}
      deliveredWaves={APP_SHELL_DELIVERED_WAVES}
      deliveredActionIds={APP_SHELL_DELIVERED_ACTION_IDS}
      {openWindowsByRepoId}
      enableM11cControls={true}
      refs={activeRepoRefs}
      {upstreamStatus}
      syncState={activeSyncActivityForCurrentRepo}
      pullStrategy={activePullStrategy}
      rejectedNonFastForward={activePushRejectedNff}
      nonFastForwardDetail={activePushNffDetail}
      {branchCreateDialogOpen}
      {branchDefaultStartPoint}
      canFetch={canFetchNow}
      canPull={canPullNow}
      canPush={canPushNow}
      canNewBranch={canNewBranchNow}
      canCheckoutBranch={canCheckoutBranchNow}
      {activityOpen}
      activitySummary={toolbarActivitySummary}
      nativeMenuActionIds={APP_SHELL_NATIVE_MENU_ACTION_IDS}
      onOpenQuickly={openOpenQuicklyPanel}
      onRefreshRepo={handleRefreshRepo}
      onFetchRepo={async () => {
        await runSyncFetch();
      }}
      onPullRepo={async () => {
        await runSyncPull({ strategy: activePullStrategy });
      }}
      onPushRepo={async () => {
        await runSyncPush();
      }}
      onNewBranchAction={() => {
        openNewBranchDialog(null);
      }}
      onCheckoutBranchAction={openCheckoutBranchDialog}
      onSyncFetch={handleToolbarSyncFetch}
      onSyncPull={handleToolbarSyncPull}
      onPullStrategyChange={handlePullStrategyChange}
      onSyncPush={handleToolbarSyncPush}
      onCancelSync={(opId) => cancelActiveSyncOperation(opId)}
      onDismissSyncError={handleDismissSyncError}
      onRequestPullAfterNff={handleRequestPullAfterNff}
      onCheckoutBranch={handleToolbarCheckoutBranch}
      onCreateBranch={executeCreateBranch}
      onBranchCreateDialogOpenChange={handleBranchCreateDialogOpenChange}
      onControllerReady={(ctrl) => {
        activeToolbarController = ctrl;
      }}
      onWindowFocusRepoResult={handleToolbarWindowFocusResult}
      onSnapshotUpdated={handleIncomingSnapshot}
      onToggleActivity={(nextOpen) => {
        activityOpen = nextOpen;
      }}
    />
  </div>

  <!-- 顶栏主视图切换条：支持 Working Copy / History / Bookmarks 快速切换（侧边栏折叠时仍可直接切换） -->
  <ShellViewBar
    {activeView}
    hasRepo={repoStore.hasRepo}
    amendActive={draftStore.amend}
    {activeHistoryRefLabel}
    onSwitchWorkingCopy={switchToWorkingCopyView}
    onSwitchHistory={() => switchToHistoryView()}
    onSwitchBookmarks={switchToBookmarksView}
  />

  <!-- 正式接入 OpenQuickly.svelte（listenGlobalShortcut=false 避免与 actionsStore 的 repo.open_quickly 双触发，每次激活均拉取权威快照） -->
  <OpenQuickly
    open={openQuicklyOpen}
    snapshot={bookmarksSnapshot}
    activeRepoId={repoStore.activeRepoId}
    activeWorktreePath={repoStore.snapshot?.worktreePath ?? null}
    {openRepoIds}
    {openRepoPaths}
    {openWindowsByRepoId}
    preferredWindowLabel={null}
    autoLoadOnOpen={true}
    listenGlobalShortcut={false}
    platform={keyboardPlatform}
    onRequestOpen={openOpenQuicklyPanel}
    onClose={activeOpenQuicklyCloseHandler}
    onSnapshotChange={handleBookmarksSnapshotUpdated}
    onOpenRepo={activeOpenQuicklyRepoHandler}
  />

  <!-- 11C 轻量分支操作确认/输入对话框（Rename / Delete / Merge / Rebase / Checkout，按仓库与代次隔离） -->
  {#if branchOpDialog !== null}
    <BranchOpDialog
      dialog={branchOpDialog}
      checkoutOptions={checkoutDialogOptions}
      renameValidation={renameDialogValidation}
      headBranch={repoStore.snapshot?.headBranch ?? null}
      onClose={closeBranchOpDialog}
      onSubmit={handleBranchOpDialogSubmit}
      onDialogChange={(next) => {
        branchOpDialog = next;
      }}
    />
  {/if}

  <!-- 11D.1 正式接入 CloneDialog（独立分组选择、原生窗口关闭协调在途 Clone 取消等待、成功校验交付身份并按单调序号刷新书签） -->
  <CloneDialog
    open={pendingCloneRequest !== null}
    folderId={pendingCloneRequest?.folderId ?? null}
    suggestedTargetPath={pendingCloneRequest?.suggestedTargetPath ?? null}
    folders={bookmarksSnapshot?.folders ?? []}
    onClose={handleCloneDialogClose}
    onCloseCoordinatorReady={(coordinator) => {
      activeCloneCloseCoordinator = coordinator;
    }}
    onCloned={(result) => {
      void handleCloneDialogCloned(result);
    }}
  />

  <ShellNotices
    showRecovery={activeRepoNeedsRecovery && repoStore.activeRepoId !== null}
    recoveryReason={activeRepoRecoveryReason}
    notice={activeShellNotice}
    onRecover={() => {
      if (repoStore.activeRepoId !== null) {
        void recoverRepoAfterBranchRefreshFailure(repoStore.activeRepoId);
      }
    }}
    onDismissNotice={() => {
      activeShellNotice = null;
    }}
  />

  {#if settingsOpen}
    <SettingsDrawer
      {settingsTab}
      {repoIdentitySaving}
      {aiRecoveryBlocked}
      aiConfigState={aiConfigState}
      settingsStore={settingsStore}
      repoId={repoStore.activeRepoId}
      {activeRepoLabel}
      onSelectTab={(tab) => {
        settingsTab = tab;
      }}
      onRequestClose={() => {
        settingsOpen = false;
      }}
      onNotice={(notice) => {
        activeShellNotice = notice;
      }}
      onAiSaved={(savedAi) => {
        void aiConfigController.handleUserExplicitAiSave(savedAi);
      }}
      onAiReset={(resetAi) => {
        void aiConfigController.handleUserResetAi(resetAi);
      }}
      onApiKeyChange={() => {
        void aiConfigController.handleUserApiKeyChange();
      }}
      onIdentitySaved={handleRepoIdentitySaved}
      onIdentityRecover={handleRepoIdentityRecover}
      onIdentitySavingChange={(saving) => {
        repoIdentitySaving = saving;
      }}
    />
  {/if}

  <!-- Tower 经典三栏主体区 -->
  <div
    class="workspace-columns"
    data-testid="workspace-columns"
    data-sidebar-visible={sidebarVisible ? 'true' : 'false'}
    {@attach (node) => { workspaceColumnsEl = node; return () => { workspaceColumnsEl = null; }; }}
  >
    {#if sidebarVisible}
      <!-- 左栏：严格按 Tower 五分区顺序组织（WORKSPACE / BRANCHES / REMOTES / TAGS / SUBMODULES），顶部提供 Bookmarks 视图入口 -->
      <div
        class="sidebar-column"
        data-testid="sidebar-slot"
        data-focus-scope="sidebar"
        data-sidebar-sections={TOWER_SIDEBAR_SECTIONS.join(',')}
      >
        <Sidebar
          workingCopyChangeCount={repoStore.snapshot?.files.length ?? 0}
          branches={sidebarBranches}
          remotes={sidebarRemotes}
          tags={sidebarTags}
          refTree={activeRepoRefs}
          selectedRef={sidebarSelectedRef}
          branchesDirty={sidebarBranchesDirty}
          isBusy={isAnyOperationBusy}
          branchesDisabled={activeRepoNeedsRecovery}
          selectedId={sidebarSelectedId}
          deliveredWaves={APP_SHELL_DELIVERED_WAVES}
          focus={appFocusStore}
          platform={keyboardPlatform}
          showBookmarksEntry={true}
          bookmarksSelected={activeView === 'bookmarks'}
          onSelect={handleSidebarSelect}
          onSelectBookmarks={switchToBookmarksView}
          onBrowseRef={handleSidebarBrowseRef}
          onCheckoutRef={handleSidebarCheckoutRef}
          onNewBranchFrom={(entry) =>
            openNewBranchDialog(resolveFullRefNameForEntry(entry))
          }
          onRenameBranch={openRenameBranchDialog}
          onDeleteBranch={openDeleteBranchDialog}
          onMergeIntoCurrent={openMergeBranchDialog}
          onRebaseCurrentOnto={openRebaseBranchDialog}
        />
      </div>

      {#if activeView !== 'bookmarks'}
        <!-- 左-中栏垂直可调分隔线（拖动实时更新、释放落盘、键盘微调与动态 ARIA 边界同步） -->
        <div
          class={[
            'splitter-vertical',
            activeVerticalSplitter === 'left-center' && 'splitter-vertical-active',
          ]}
          data-testid="splitter-left-center"
          role="separator"
          aria-orientation="vertical"
          aria-label="左侧栏与中栏分隔线"
          aria-valuenow={leftCenterAria.valueNow}
          aria-valuemin={leftCenterAria.valueMin}
          aria-valuemax={leftCenterAria.valueMax}
          tabindex="0"
          onpointerdown={(event) => handleVerticalSplitterPointerDown('left-center', event)}
          onkeydown={(event) => handleVerticalSplitterKeyDown('left-center', event)}
          ondblclick={handleVerticalSplitterDoubleClick}
        ></div>
      {/if}
    {/if}

    {#if activeView === 'bookmarks'}
      <!-- 书签与最近仓库管理视图：支持分组、差值摘要刷新、同仓聚焦、Init 新仓与 CloneDialog 入口 -->
      <main
        class="bookmarks-column"
        data-testid="bookmarks-slot"
        data-focus-scope="bookmarks"
        aria-label="仓库书签管理视图"
      >
        <Bookmarks
          active={activeView === 'bookmarks'}
          autoLoad={true}
          snapshot={externalBookmarksSnapshot}
          activeRepoId={repoStore.activeRepoId}
          activeWorktreePath={repoStore.snapshot?.worktreePath ?? null}
          {openRepoIds}
          {openRepoPaths}
          {openWindowsByRepoId}
          preferredWindowLabel={null}
          onSnapshotChange={handleBookmarksSnapshotUpdated}
          onOpenRepo={handleBookmarksOpenRepoResult}
          onRepoInitialized={handleBookmarksRepoInitialized}
          onRequestClone={handleBookmarksRequestClone}
        />
      </main>
    {:else if activeView === 'history'}
      <!-- 历史视图中栏：接入 CommitList 虚拟分页历史列表与 ref 筛选（使用 refreshSeq 定向刷新，保留有效提交选择，R1-P1-12 & R1-P1-15） -->
      <main
        class="center-column"
        data-testid="center-slot"
        data-focus-scope="commit_list"
        aria-label="提交历史列表区"
      >
        <div class="history-list-slot" data-testid="history-list-slot">
          <CommitList
            repoId={repoStore.activeRepoId}
            refName={historyRefName}
            refs={activeRepoRefs}
            refreshSeq={historyRefreshSeq}
            selectedOid={selectedCommitOid}
            autoSelectFirst={true}
            autoLoad={true}
            focus={appFocusStore}
            onSelectCommit={handleSelectHistoryCommit}
            onRefChange={handleHistoryRefChange}
          />
        </div>
      </main>

      <!-- 中-右栏垂直可调分隔线 -->
      <div
        class={[
          'splitter-vertical',
          activeVerticalSplitter === 'center-right' && 'splitter-vertical-active',
        ]}
        data-testid="splitter-center-right"
        role="separator"
        aria-orientation="vertical"
        aria-label="中栏与右栏分隔线"
        aria-valuenow={centerRightAria.valueNow}
        aria-valuemin={centerRightAria.valueMin}
        aria-valuemax={centerRightAria.valueMax}
        tabindex="0"
        onpointerdown={(event) => handleVerticalSplitterPointerDown('center-right', event)}
        onkeydown={(event) => handleVerticalSplitterKeyDown('center-right', event)}
        ondblclick={handleVerticalSplitterDoubleClick}
      ></div>

      <!-- 历史视图右栏：接入 CommitDetails 提交详情、多父切换与内置 DiffViewer -->
      <section
        class="right-column"
        data-testid="right-slot"
        data-focus-scope="diff_viewer"
        aria-label="提交详情与 Diff 检视区"
      >
        <div class="commit-details-slot" data-testid="commit-details-slot">
          <CommitDetails
            repoId={repoStore.activeRepoId}
            commitOid={selectedCommitOid}
            stateVersion={repoStore.stateVersion}
            indexVersion={repoStore.indexVersion}
            refs={activeRepoRefs}
            viewMode={diffViewMode}
            ignoreWhitespace={ignoreWhitespace}
            theme={resolvedDiffTheme}
            resolvePreview={effectiveResolvePreview}
            releasePreview={effectiveReleasePreview}
            focus={appFocusStore}
            onViewModeChange={(nextMode) => {
              diffViewMode = nextMode;
              actionsStore.setChecked('view.diff_unified', nextMode === 'unified');
              actionsStore.setChecked('view.diff_split', nextMode === 'split');
            }}
            onIgnoreWhitespaceChange={(nextIgnore) => {
              ignoreWhitespace = nextIgnore;
              actionsStore.setChecked('view.ignore_whitespace', nextIgnore);
            }}
          >
            {#snippet imageSlot(imageDiff)}
              <ImageDiff
                diff={imageDiff}
                resolvePreview={effectiveResolvePreview}
                releasePreview={effectiveReleasePreview}
              />
            {/snippet}
            {#snippet metadataSlot(metadataDiff)}
              <MetadataDiff diff={metadataDiff} />
            {/snippet}
          </CommitDetails>
        </div>
      </section>
    {:else}
      <!-- 中栏：Working Copy 垂直分栏（默认视图，100% 保持既有 10F / a01-a16 DOM 结构与 testid） -->
      <main
        class="center-column"
        data-testid="center-slot"
        data-focus-scope="working_copy"
      >
        <div class="working-copy-split" data-testid="working-copy-split">
          <WorkingCopySplit
            ratio={activeLayout.workingCopyComposerRatio}
            repoId={repoStore.activeRepoId}
            selectionGeneration={repoStore.selectionGeneration}
            onRatioChange={handleWorkingCopyRatioChange}
            onCommitRatio={handleWorkingCopyCommitRatio}
            onCancelDrag={handleWorkingCopyCancelDrag}
          >
            {#snippet banner()}
              <section
                class="status-banner-slot"
                data-testid="status-banner-slot"
                aria-label="仓库状态横幅"
              >
                {#if repoStore.snapshot || repoStore.lastError}
                  <StatusBanner
                    snapshot={repoStore.snapshot}
                    lastError={repoStore.lastError}
                    isBusy={isAnyOperationBusy}
                    onContinueOperation={() => runRepoOperationExit('continue')}
                    onSkipOperation={() => runRepoOperationExit('skip')}
                    onAbortOperation={() => runRepoOperationExit('abort')}
                    onRetryError={async () => {
                      if (repoStore.activeRepoId !== null) {
                        if (activeRepoNeedsRecovery) {
                          await recoverRepoAfterBranchRefreshFailure(repoStore.activeRepoId);
                        } else {
                          await rescanRepoSnapshot(repoStore.activeRepoId);
                        }
                      }
                    }}
                    onDismissError={() => repoStore.setError(null)}
                  />
                {:else}
                  <span class="muted-text">
                    Working Copy — Open a local repository to inspect status.
                  </span>
                {/if}
              </section>
            {/snippet}

            {#snippet composer()}
              <section
                class="composer-slot"
                data-testid="composer-slot"
                data-focus-scope="composer"
                aria-label="提交信息与 AI 生成面板"
              >
                <AiControls
                  store={draftStore}
                  actions={actionsStore}
                  snapshot={repoStore.snapshot}
                  aiConfigured={aiReadiness.configured}
                  aiUnconfiguredReason={aiReadiness.reason ?? undefined}
                  allowAmendWithoutStaged={true}
                  isBusy={isAnyOperationBusy}
                  platform={keyboardPlatform}
                  listenGlobalShortcut={false}
                  disableLocalShortcutListener={true}
                  onGenerateStart={handleAiGenerateStart}
                  onOpenAiSettings={() => {
                    settingsTab = 'ai';
                    settingsOpen = true;
                  }}
                />
                <Composer
                  store={draftStore}
                  snapshot={repoStore.snapshot}
                  refs={activeRepoRefs}
                  isBusy={isAnyOperationBusy}
                  commitExecutor={executeRepoCommit}
                  refreshSnapshot={rescanRepoSnapshot}
                  onCommitSuccess={handleCommitSuccess}
                  onSnapshotRefreshed={handleIncomingSnapshot}
                  onAmendChange={handleComposerAmendChange}
                />
              </section>
            {/snippet}

            {#snippet splitterGrip()}
              <span
                class="splitter-grip"
                data-testid="splitter-working-copy"
                aria-hidden="true"
              ></span>
            {/snippet}

            {#snippet files()}
              <section
                class="file-list-slot"
                data-testid="file-list-slot"
                data-focus-scope="file_list"
                aria-label="变更文件列表"
              >
                <FileList
                  repoId={repoStore.activeRepoId}
                  files={repoStore.snapshot?.files ?? []}
                  allowedActions={repoStore.snapshot?.allowedActions}
                  isBusy={isAnyOperationBusy}
                  selectedPath={selectedFilePath}
                  focus={appFocusStore}
                  onSelectFile={handleSelectFile}
                  onStagePaths={(paths) => runStageOrUnstagePaths('stage', paths)}
                  onUnstagePaths={(paths) => runStageOrUnstagePaths('unstage', paths)}
                  onStageAll={(paths) => runStageOrUnstagePaths('stage', paths)}
                  onUnstageAll={(paths) => runStageOrUnstagePaths('unstage', paths)}
                />
              </section>
            {/snippet}
          </WorkingCopySplit>
        </div>
      </main>

      <!-- 中-右栏垂直可调分隔线（拖动实时更新、释放落盘、键盘微调与动态 ARIA 边界同步） -->
      <div
        class={[
          'splitter-vertical',
          activeVerticalSplitter === 'center-right' && 'splitter-vertical-active',
        ]}
        data-testid="splitter-center-right"
        role="separator"
        aria-orientation="vertical"
        aria-label="中栏与右栏分隔线"
        aria-valuenow={centerRightAria.valueNow}
        aria-valuemin={centerRightAria.valueMin}
        aria-valuemax={centerRightAria.valueMax}
        tabindex="0"
        onpointerdown={(event) => handleVerticalSplitterPointerDown('center-right', event)}
        onkeydown={(event) => handleVerticalSplitterKeyDown('center-right', event)}
        ondblclick={handleVerticalSplitterDoubleClick}
      ></div>

      <!-- 右栏：正式接入 DiffViewer + ImageDiff（经 turret-preview 协议解析实际字节与审计） / MetadataDiff 与 Bootstrap 状态概览 -->
      <section
        class="right-column"
        data-testid="right-slot"
        data-focus-scope="diff_viewer"
        aria-label="Diff 与详情检视区"
      >
        <div class="diff-viewer-slot" data-testid="diff-viewer-slot">
          <div class="diff-viewer-surface">
            <DiffViewer
              target={diffTarget}
              basis={diffBasis}
              viewMode={diffViewMode}
              ignoreWhitespace={ignoreWhitespace}
              theme={resolvedDiffTheme}
              resolvePreview={effectiveResolvePreview}
              releasePreview={effectiveReleasePreview}
              onBasisChange={(nextBasis) => {
                diffBasis = nextBasis;
              }}
              onViewModeChange={(nextMode) => {
                diffViewMode = nextMode;
                actionsStore.setChecked('view.diff_unified', nextMode === 'unified');
                actionsStore.setChecked('view.diff_split', nextMode === 'split');
              }}
              onIgnoreWhitespaceChange={(nextIgnore) => {
                ignoreWhitespace = nextIgnore;
                actionsStore.setChecked('view.ignore_whitespace', nextIgnore);
              }}
            >
              {#snippet imageSlot(imageDiff)}
                <ImageDiff
                  diff={imageDiff}
                  resolvePreview={effectiveResolvePreview}
                  releasePreview={effectiveReleasePreview}
                />
              {/snippet}
              {#snippet metadataSlot(metadataDiff)}
                <MetadataDiff diff={metadataDiff} />
              {/snippet}
            </DiffViewer>
          </div>

          {#if !repoStore.hasRepo}
            <div class="bootstrap-card">
              <h2 class="panel-heading">Bootstrap &amp; Diff Inspector</h2>
              {#if repoStore.bootstrap}
                <dl class="meta-grid">
                  <dt>App</dt>
                  <dd>
                    {repoStore.bootstrap.appName} v{repoStore.bootstrap.appVersion}
                  </dd>
                  <dt>Platform</dt>
                  <dd>
                    {repoStore.bootstrap.platform} ({repoStore.bootstrap.arch})
                  </dd>
                  <dt>Git</dt>
                  <dd>
                    {repoStore.bootstrap.gitAvailable
                      ? repoStore.bootstrap.gitVersion ?? 'Available'
                      : 'Unavailable'}
                  </dd>
                  <dt>Diff Limits</dt>
                  <dd>
                    {repoStore.bootstrap.diffThresholds.maxDiffLines} lines /
                    {repoStore.bootstrap.diffThresholds.maxDiffBytes} bytes /
                    {repoStore.bootstrap.diffThresholds.maxDiffLineChars} chars
                  </dd>
                </dl>
              {:else if repoStore.lastError}
                <p class="error-banner">
                  [{repoStore.lastError.code}] {repoStore.lastError.message}
                </p>
              {:else}
                <p class="muted-text">
                  {repoStore.isNonTauriFallback
                    ? 'Running outside Tauri desktop shell. IPC runtime checks are in preview mode.'
                    : 'Waiting for Tauri app_bootstrap response...'}
                </p>
              {/if}
            </div>
          {/if}
        </div>
      </section>
    {/if}
  </div>

  <!-- 非模态活动输出与取消抽屉（操作期间不锁死工作区文件列表与 Diff 浏览） -->
  <section class="activity-slot" data-testid="activity-slot" aria-live="polite">
    <Activity
      controller={activityController}
      open={activityOpen}
      listenCommitHookEvents={true}
      disposeOnUnmount={false}
      onClose={() => {
        activityOpen = false;
      }}
    />
  </section>

  <!-- 底部状态栏与明暗主题切换器 -->
  <footer class="turret-statusbar" data-testid="statusbar-slot">
    <div class="statusbar-left">
      <span>{bootstrapHealthText}</span>
      <span class="statusbar-divider">|</span>
      <span>focusScope: {actionsStore.activeFocusScope}</span>
      <span class="statusbar-divider">|</span>
      <span>textInput: {actionsStore.isTextInputFocused ? 'true' : 'false'}</span>
      <span class="statusbar-divider">|</span>
      <span>stateVersion: {repoStore.stateVersion}</span>
    </div>

    <div class="theme-switcher" role="group" aria-label="界面主题切换">
      {#each ['auto', 'light', 'dark'] as mode (mode)}
        <button
          type="button"
          class={['theme-btn', themeMode === mode && 'theme-btn-active']}
          aria-pressed={themeMode === mode}
          onclick={() => setThemeMode(mode as ThemeMode)}
        >
          {mode}
        </button>
      {/each}
    </div>
  </footer>
</div>

<style>
  .turret-shell {
    display: flex;
    flex-direction: column;
    height: 100%;
    width: 100%;
    background: var(--bg-app);
    color: var(--text-primary);
  }

  .turret-toolbar-slot {
    flex-shrink: 0;
  }

  .workspace-columns {
    display: flex;
    flex: 1;
    min-width: 0;
    min-height: 0;
    overflow: hidden;
  }

  .sidebar-column {
    flex: var(--sidebar-ratio) 1 0%;
    min-width: var(--sidebar-min-width);
    background: var(--bg-sidebar);
    display: flex;
    flex-direction: column;
    overflow-y: auto;
  }

  .splitter-vertical {
    position: relative;
    width: var(--splitter-size);
    background: var(--splitter-color);
    flex-shrink: 0;
    cursor: col-resize;
    touch-action: none;
    z-index: 2;
  }

  .splitter-vertical::after {
    content: '';
    position: absolute;
    top: 0;
    bottom: 0;
    left: calc(var(--splitter-hit-area) * -0.5);
    right: calc(var(--splitter-hit-area) * -0.5);
  }

  .splitter-vertical:hover,
  .splitter-vertical:focus-visible,
  .splitter-vertical-active {
    background: var(--splitter-hover-color);
    outline: none;
  }

  .splitter-vertical:focus-visible {
    box-shadow: var(--focus-ring);
  }

  .splitter-grip {
    display: block;
    width: var(--splitter-grip-length);
    height: var(--splitter-grip-thickness);
    border-radius: var(--radius-pill);
    background: var(--border-strong);
  }

  .center-column {
    flex: var(--middle-ratio) 1 0%;
    min-width: var(--center-min-width);
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    overflow: hidden;
  }

  .bookmarks-column {
    flex: 1;
    min-width: 0;
    min-height: 0;
    display: flex;
    flex-direction: column;
    background: var(--bg-panel);
    overflow: hidden;
  }

  .history-list-slot {
    flex: 1;
    height: 100%;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .commit-details-slot {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  .working-copy-split {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
  }

  .status-banner-slot {
    padding: var(--space-1) var(--space-2);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    font-size: var(--font-size-sm);
    flex-shrink: 0;
  }

  .composer-slot {
    flex: 1;
    height: 100%;
    min-height: 0;
    padding: var(--space-2);
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    background: var(--bg-panel);
    overflow-y: auto;
    box-sizing: border-box;
  }

  .file-list-slot {
    flex: 1;
    height: 100%;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .right-column {
    flex: var(--right-ratio) 1 0%;
    min-width: var(--right-panel-min-width);
    background: var(--bg-panel);
    display: flex;
    flex-direction: column;
    overflow: hidden;
  }

  .diff-viewer-slot {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    gap: var(--space-2);
    padding: var(--space-2);
    overflow-y: auto;
  }

  .diff-viewer-surface {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
  }

  .panel-heading {
    margin: 0 0 var(--space-2) 0;
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .bootstrap-card {
    padding: var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    font-size: var(--font-size-sm);
    flex-shrink: 0;
  }

  .meta-grid {
    display: grid;
    grid-template-columns: var(--meta-label-width) 1fr;
    gap: var(--space-1) var(--space-3);
    margin: 0;
  }

  .meta-grid dt {
    color: var(--text-muted);
    font-weight: 500;
  }

  .meta-grid dd {
    margin: 0;
    font-family: var(--font-mono);
    word-break: break-word;
  }

  .error-banner {
    margin: 0;
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .muted-text {
    margin: 0;
    color: var(--text-muted);
    font-size: var(--font-size-sm);
  }

  .activity-slot {
    flex-shrink: 0;
  }

  .turret-statusbar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    height: var(--statusbar-height);
    padding: 0 var(--space-3);
    background: var(--bg-toolbar);
    border-top: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .statusbar-left {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    overflow: hidden;
    white-space: nowrap;
  }

  .statusbar-divider {
    color: var(--border-strong);
  }

  .theme-switcher {
    display: flex;
    align-items: center;
    gap: var(--space-1);
  }

  .theme-btn {
    padding: var(--space-hairline) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    text-transform: capitalize;
  }

  .theme-btn-active {
    background: var(--accent-primary);
    color: var(--accent-contrast);
    border-color: var(--accent-primary);
  }
</style>
