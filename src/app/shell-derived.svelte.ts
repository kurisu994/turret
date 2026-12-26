// 应用壳只读响应式派生投影（Svelte 5 Runes）：集中聚合视图、能力、侧栏、历史、Diff 与 AI 就绪态派生，零写操作与零副作用。
import type { FileStatusEntry, PullStrategy, RefTreeSnapshot } from '$lib/ipc';
import { draftStore } from '$stores/draft.svelte';
import {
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
} from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import { settingsStore } from '$stores/settings.svelte';
import type { DiffSelectionTarget } from '../components/diff-viewer/diffViewerModel';
import type { ActivityControllerState } from '../components/toolbar/Activity.types';
import type { ToolbarActivitySummary } from '../components/toolbar/Toolbar.types';
import type {
  ImagePreviewReleaser,
  ImagePreviewResolver,
} from './preview-types';
import type { AppAiConfigController } from './ai-config';
import {
  buildCheckoutDialogOptions,
  evaluateRenameDialogValidation,
  type CheckoutDialogOption,
  type RenameDialogValidation,
} from './branch-dialog-model';
import { isAmendMessageOnlyReady, isRepoCommitReady } from './commit-readiness';
import { deriveRepoUpstreamStatus, type RepoUpstreamStatus } from './ref-tree';
import type { RepoOperationState } from './repo-operation-state.svelte';
import {
  buildToolbarActivitySummary,
  computeCanAiGenerateNow,
  computeShellLayoutStyle,
  computeSyncAndBranchCapabilities,
  deriveActiveLocalBranchNames,
  deriveActiveRepoLabel,
  deriveSidebarBranchesDirty,
} from './shell-capabilities';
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
} from './shell-projections';
import type { ShellViewState } from './shell-view-state.svelte';
import {
  deriveScopedSyncActivity,
  type SyncActivityState,
} from './sync-outcome';
import { resolveCurrentWindowLabel } from './app-props';

/** 派生投影所需的最小只读依赖 */
export interface ShellDerivedDeps {
  ui: ShellViewState;
  repoOperationState: RepoOperationState;
  aiConfigController: AppAiConfigController;
  getActivityState: () => ActivityControllerState;
  getWindowLabelProp: () => string | undefined;
  getResolvePreviewProp: () => ImagePreviewResolver | undefined;
  getReleasePreviewProp: () => ImagePreviewReleaser | undefined;
  defaultResolvePreview: ImagePreviewResolver;
  defaultReleasePreview: ImagePreviewReleaser;
  deriveDefaultBookmarkName: (worktreePath: string) => string;
}

/** 创建应用壳只读响应式派生投影对象 */
export function createShellDerivedState(deps: ShellDerivedDeps) {
  const { ui, repoOperationState, aiConfigController } = deps;

  const currentWindowLabel = $derived<string>(
    resolveCurrentWindowLabel(deps.getWindowLabelProp()),
  );

  const aiRecoveryBlocked = $derived.by<boolean>(() => {
    void settingsStore.aiSaveRevision;
    void settingsStore.endpointBindingRequired;
    void settingsStore.hasBoundEndpoint;
    void settingsStore.ai.apiKeyConfigured;
    void ui.aiConfigState;
    return (
      settingsStore.endpointConfirmationRequired ||
      settingsStore.recoveryBlocked ||
      settingsStore.endpointBindingRequired ||
      aiConfigController.getState().recoveryBlocked
    );
  });

  const aiConfigConfirmed = $derived<boolean>(
    !aiRecoveryBlocked &&
      ui.aiConfigState.configConfirmed &&
      !settingsStore.endpointBindingRequired &&
      !settingsStore.endpointBindingMismatch &&
      draftStore.confirmedAiConfigBinding !== null,
  );

  const keyboardPlatform = $derived<KeyboardPlatform>(detectKeyboardPlatform());
  const activeLayout = $derived(layoutStore.layout);

  const effectiveResolvePreview = $derived<ImagePreviewResolver>(
    deps.getResolvePreviewProp() ?? deps.defaultResolvePreview,
  );

  const effectiveReleasePreview = $derived<ImagePreviewReleaser>(
    deps.getReleasePreviewProp() ?? deps.defaultReleasePreview,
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

  const shellLayoutStyle = $derived<string>(
    computeShellLayoutStyle(activeLayout, layoutStore.columnWidths),
  );

  const resolvedDiffTheme = $derived<'light' | 'dark'>(
    ui.themeMode === 'dark' || (ui.themeMode === 'auto' && ui.systemPrefersDark)
      ? 'dark'
      : 'light',
  );

  const activityState = $derived.by<ActivityControllerState>(() => {
    void ui.activityStateTick;
    return deps.getActivityState();
  });

  const toolbarActivitySummary = $derived<ToolbarActivitySummary>(
    buildToolbarActivitySummary(activityState, {
      activeRepoId: repoStore.activeRepoId,
      activeSnapshot: repoStore.snapshot,
    }),
  );

  const openWindowsByRepoId = $derived.by<Readonly<Record<string, string>>>(() =>
    mergeOpenWindowsByRepoId(
      ui.externalOpenWindowRegistry,
      repoStore.activeRepoId,
      currentWindowLabel,
    ),
  );

  const openRepoIds = $derived.by<readonly string[]>(() =>
    Object.keys(openWindowsByRepoId),
  );

  const openRepoPaths = $derived.by<readonly string[]>(() =>
    collectOpenRepoPaths(
      ui.externalOpenWindowRegistry,
      repoStore.snapshot?.worktreePath,
    ),
  );

  const activeRepoRefs = $derived<RefTreeSnapshot | null>(
    ui.repoRefs !== null && ui.repoRefs.repoId === repoStore.activeRepoId
      ? ui.repoRefs
      : null,
  );

  const activeRepoLabel = $derived.by<string | null>(() =>
    deriveActiveRepoLabel(
      repoStore.activeRepoId,
      repoStore.snapshot,
      deps.deriveDefaultBookmarkName,
    ),
  );

  /** 按明确三态（'unknown' | 'configured' | 'none'）推导当前分支上游状态（修复 R2-P1-01） */
  const upstreamStatus = $derived<RepoUpstreamStatus>(
    deriveRepoUpstreamStatus(
      repoStore.snapshot,
      activeRepoRefs,
      draftStore.amendBaseline,
    ),
  );

  const hasUpstream = $derived<boolean>(upstreamStatus === 'configured');

  /** 按仓库隔离的在途忙碌态（C-R1-P1-09） */
  const activeRepoInFlightBusy = $derived<boolean>(
    repoOperationState.isActiveRepoInFlightBusy(repoStore.activeRepoId),
  );

  const activeRepoNeedsRecovery = $derived<boolean>(
    repoOperationState.isRepoNeedsRecovery(repoStore.activeRepoId),
  );

  const activeRepoRecoveryReason = $derived<string | null>(
    repoOperationState.getRecoveryReason(repoStore.activeRepoId),
  );

  const isAnyOperationBusy = $derived<boolean>(
    repoStore.activeRepoId !== null
      ? activeRepoInFlightBusy || repoStore.isBusy
      : repoStore.isBusy,
  );

  /** 当前活跃仓库会话正在通过外部编辑器打开的冲突文件路径（供 StatusBanner 与 FileList 共享在途态与跨入口防重入） */
  const activePendingEditorPath = $derived<string | null>(
    repoOperationState.getPendingEditorPath(
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );

  const activePullStrategy = $derived<PullStrategy>(
    repoOperationState.getPullStrategy(repoStore.activeRepoId),
  );

  const activePushNffEntry = $derived.by(() =>
    repoOperationState.getActiveNffEntry(repoStore.snapshot),
  );

  const activePushRejectedNff = $derived<boolean>(activePushNffEntry !== null);

  const activePushNffDetail = $derived<string | null>(
    activePushNffEntry?.detail ?? null,
  );

  const activeSyncActivityForCurrentRepo = $derived<SyncActivityState>(
    deriveScopedSyncActivity(
      repoOperationState.getSyncActivity(repoStore.activeRepoId),
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );

  const syncAndBranchCapabilities = $derived.by(() =>
    computeSyncAndBranchCapabilities({
      snapshot: repoStore.snapshot,
      upstreamStatus,
      isAnyOperationBusy,
      activeRepoNeedsRecovery,
    }),
  );

  const activeLocalBranchNames = $derived.by<readonly string[]>(() =>
    deriveActiveLocalBranchNames(activeRepoRefs, repoStore.snapshot),
  );

  const checkoutDialogOptions = $derived.by<readonly CheckoutDialogOption[]>(() =>
    buildCheckoutDialogOptions(activeRepoRefs),
  );

  const renameDialogValidation = $derived.by<RenameDialogValidation>(() =>
    evaluateRenameDialogValidation(ui.branchOpDialog, activeLocalBranchNames),
  );

  const sidebarSelectedRef = $derived<string | null>(
    ui.activeView === 'history' ? ui.historyRefName : null,
  );

  const sidebarBranchesDirty = $derived<boolean | undefined>(
    deriveSidebarBranchesDirty(activeRepoRefs, repoStore.snapshot),
  );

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
    void ui.aiConfigState;
    return aiConfigController.evaluateReadiness();
  });

  const allowMessageOnlyAmendNow = $derived<boolean>(
    isAmendMessageOnlyReady(draftStore, repoStore.snapshot),
  );

  const canCommitNow = $derived<boolean>(
    isRepoCommitReady(draftStore, repoStore.snapshot),
  );

  const canAiGenerateNow = $derived<boolean>(
    computeCanAiGenerateNow({
      snapshot: repoStore.snapshot,
      aiConfigured: aiReadiness.configured,
      amend: draftStore.amend,
      amendBaselineLoading: draftStore.amendBaselineLoading,
      isAmendBaselineReadyFor: (snap) => draftStore.isAmendBaselineReadyFor(snap),
      canAmendMessageOnlyNow: draftStore.canAmendMessageOnlyNow,
    }),
  );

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
    resolveSidebarSelectedId(ui.activeView, ui.historyRefName),
  );

  const activeHistoryRefLabel = $derived.by<string>(() =>
    deriveActiveHistoryRefLabel(ui.historyRefName, repoStore.snapshot),
  );

  const selectedFileEntry = $derived.by<FileStatusEntry | null>(() =>
    findSelectedFileEntry(repoStore.snapshot, ui.selectedFilePath),
  );

  const diffTarget = $derived.by<DiffSelectionTarget | null>(() =>
    buildDiffTarget(repoStore.snapshot, selectedFileEntry),
  );

  const bootstrapHealthText = $derived.by<string>(() =>
    deriveBootstrapHealthText(
      repoStore.lastError,
      repoStore.bootstrap,
      repoStore.isNonTauriFallback,
    ),
  );

  return {
    get currentWindowLabel() {
      return currentWindowLabel;
    },
    get aiRecoveryBlocked() {
      return aiRecoveryBlocked;
    },
    get aiConfigConfirmed() {
      return aiConfigConfirmed;
    },
    get keyboardPlatform() {
      return keyboardPlatform;
    },
    get activeLayout() {
      return activeLayout;
    },
    get effectiveResolvePreview() {
      return effectiveResolvePreview;
    },
    get effectiveReleasePreview() {
      return effectiveReleasePreview;
    },
    get leftCenterAria() {
      return leftCenterAria;
    },
    get centerRightAria() {
      return centerRightAria;
    },
    get shellLayoutStyle() {
      return shellLayoutStyle;
    },
    get resolvedDiffTheme() {
      return resolvedDiffTheme;
    },
    get toolbarActivitySummary() {
      return toolbarActivitySummary;
    },
    get openWindowsByRepoId() {
      return openWindowsByRepoId;
    },
    get openRepoIds() {
      return openRepoIds;
    },
    get openRepoPaths() {
      return openRepoPaths;
    },
    get activeRepoRefs() {
      return activeRepoRefs;
    },
    get activeRepoLabel() {
      return activeRepoLabel;
    },
    get upstreamStatus() {
      return upstreamStatus;
    },
    get hasUpstream() {
      return hasUpstream;
    },
    get activeRepoNeedsRecovery() {
      return activeRepoNeedsRecovery;
    },
    get activeRepoRecoveryReason() {
      return activeRepoRecoveryReason;
    },
    get isAnyOperationBusy() {
      return isAnyOperationBusy;
    },
    get activePendingEditorPath() {
      return activePendingEditorPath;
    },
    get activePullStrategy() {
      return activePullStrategy;
    },
    get activePushRejectedNff() {
      return activePushRejectedNff;
    },
    get activePushNffDetail() {
      return activePushNffDetail;
    },
    get activeSyncActivityForCurrentRepo() {
      return activeSyncActivityForCurrentRepo;
    },
    get canFetchNow() {
      return syncAndBranchCapabilities.canFetchNow;
    },
    get canPullNow() {
      return syncAndBranchCapabilities.canPullNow;
    },
    get canPushNow() {
      return syncAndBranchCapabilities.canPushNow;
    },
    get canNewBranchNow() {
      return syncAndBranchCapabilities.canNewBranchNow;
    },
    get canCreateBranchFromExplicitRefNow() {
      return syncAndBranchCapabilities.canCreateBranchFromExplicitRefNow;
    },
    get canCheckoutBranchNow() {
      return syncAndBranchCapabilities.canCheckoutBranchNow;
    },
    get activeLocalBranchNames() {
      return activeLocalBranchNames;
    },
    get checkoutDialogOptions() {
      return checkoutDialogOptions;
    },
    get renameDialogValidation() {
      return renameDialogValidation;
    },
    get sidebarSelectedRef() {
      return sidebarSelectedRef;
    },
    get sidebarBranchesDirty() {
      return sidebarBranchesDirty;
    },
    get aiReadiness() {
      return aiReadiness;
    },
    get allowMessageOnlyAmendNow() {
      return allowMessageOnlyAmendNow;
    },
    get canCommitNow() {
      return canCommitNow;
    },
    get canAiGenerateNow() {
      return canAiGenerateNow;
    },
    get sidebarBranches() {
      return sidebarBranches;
    },
    get sidebarRemotes() {
      return sidebarRemotes;
    },
    get sidebarTags() {
      return sidebarTags;
    },
    get sidebarSelectedId() {
      return sidebarSelectedId;
    },
    get activeHistoryRefLabel() {
      return activeHistoryRefLabel;
    },
    get selectedFileEntry() {
      return selectedFileEntry;
    },
    get diffTarget() {
      return diffTarget;
    },
    get bootstrapHealthText() {
      return bootstrapHealthText;
    },
  };
}

/** 应用壳只读响应式派生投影类型 */
export type ShellDerivedState = ReturnType<typeof createShellDerivedState>;
