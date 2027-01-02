// 应用壳只读响应式派生投影（Svelte 5 Runes）：集中聚合视图、能力、侧栏、历史、Diff 与 AI 就绪态派生，零写操作与零副作用。
import {
  getIpcTransportAdapter,
  isTauriRuntime,
  type CommandError,
  type FileStatusEntry,
  type PullStrategy,
  type RefTreeSnapshot,
  type RemoteEntry,
  type TagEntry,
} from '$lib/ipc';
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
import { undoStore, type UndoStateLoadStatus } from '$stores/undo.svelte';
import type { UndoEntrySummary } from '$lib/ipc_m2';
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

  /** 当前活跃仓库的权威远端列表（严格按 activeRepoId 隔离，切仓绝不串写） */
  const activeRepoRemotes = $derived<readonly RemoteEntry[] | null>(
    repoStore.activeRepoId !== null &&
      ui.repoRemotesRepoId === repoStore.activeRepoId
      ? ui.repoRemotes
      : null,
  );

  /** 当前活跃仓库权威远端配置变化单调代次（用于识别异步建通道期间完整 A->B->A 翻转，W4B-R1-P1-03） */
  const activeRepoRemotesRevision = $derived<number>(
    repoStore.activeRepoId !== null &&
      ui.repoRemotesRepoId === repoStore.activeRepoId
      ? ui.repoRemotesRevision
      : 0,
  );

  /** 当前活跃仓库的权威标签列表（严格按 activeRepoId 隔离，切仓绝不串写） */
  const activeRepoTags = $derived<readonly TagEntry[] | null>(
    repoStore.activeRepoId !== null &&
      ui.repoTagsRepoId === repoStore.activeRepoId
      ? ui.repoTags
      : null,
  );

  const activeRepoRemotesLoading = $derived<boolean>(
    repoStore.activeRepoId !== null &&
      ui.repoRemotesRepoId === repoStore.activeRepoId &&
      ui.repoRemotesLoading,
  );

  const activeRepoRemotesError = $derived<string | null>(
    repoStore.activeRepoId !== null &&
      ui.repoRemotesRepoId === repoStore.activeRepoId
      ? ui.repoRemotesError
      : null,
  );

  const activeRepoTagsLoading = $derived<boolean>(
    repoStore.activeRepoId !== null &&
      ui.repoTagsRepoId === repoStore.activeRepoId &&
      ui.repoTagsLoading,
  );

  const activeRepoTagsError = $derived<string | null>(
    repoStore.activeRepoId !== null &&
      ui.repoTagsRepoId === repoStore.activeRepoId
      ? ui.repoTagsError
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

  /** 当前活跃仓库会话是否存在显式手动刷新或恢复刷新在途（供恢复横幅按钮同步忙碌态，独立于写/同步忙碌态，W3B-R1-P1-05） */
  const activeRepoManualRefreshBusy = $derived<boolean>(
    repoOperationState.isManualRefreshInFlight(
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );

  const activeRepoNeedsRecovery = $derived<boolean>(
    repoOperationState.isRepoNeedsRecovery(
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );

  const activeRepoRecoveryReason = $derived<string | null>(
    repoOperationState.getRecoveryReason(
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );

  /** 当前活跃仓库在恢复锁期间是否允许执行只读 Fetch 核验远端实际状态（仅强推远端不确定态为 true，W3B-R1-P1-05） */
  const activeRepoCanVerifyRemoteFetch = $derived<boolean>(
    repoOperationState.canVerifyRemoteWithFetchDuringRecovery(
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );

  /** 当前活跃仓库远端不确定态恢复锁建议核验的目标远端名 */
  const activeRepoRecoveryVerificationRemoteName = $derived<string | null>(
    repoOperationState.getRecoveryVerificationRemoteName(
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );

  /** 当前仓库会话生效的工作副本恢复锁是否仍要求等待 Diff 视图确认新批次落定（R5-P1-01 / R5-P1-03） */
  const activeRepoRequiresDiffConfirmation = $derived<boolean>(
    repoOperationState.isWorkingCopyDiffConfirmationRequired(
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );

  /** 当前仓库会话生效的工作副本恢复锁单调代次（供 DiffViewer 继承与锁升级同步，R5-P1-01 / R5-P1-03） */
  const activeRepoWorkingCopyRecoveryLockSeq = $derived<number>(
    repoOperationState.getWorkingCopyRecoveryLockSeq(
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );

  /** 同仓同会话已通过锁代次校验的有效恢复刷新成功代次（与普通快照接纳计数彻底分离，R4-P1-02） */
  const activeRepoRefreshSuccessSeq = $derived<number>(
    repoOperationState.getRepoRefreshSuccessSeq(
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );

  /** 同仓同会话最新显式手动刷新尝试代次（发起瞬间即推进，与快照接纳成功代次彻底分离，R6-P1-03 路径 A） */
  const activeRepoRefreshAttemptSeq = $derived<number>(
    repoOperationState.getRepoRefreshAttemptSeq(
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );

  /** 同仓同会话最近一次已接纳刷新的不可拆分原子绑定（绑定 lockSeq / refreshSeq / refreshAttemptSeq，供 DiffViewer 严格同批次消费，R10-P1-01） */
  const activeRepoAcceptedRefreshBinding = $derived(
    repoOperationState.getRepoAcceptedRefreshBinding(
      repoStore.activeRepoId,
      repoStore.selectionGeneration,
    ),
  );

  /** 同仓同会话最近一次已接纳刷新对应的尝试代次（与 activeRepoRefreshSuccessSeq 成对产生，严禁与最新尝试代次混用，R10-P1-01） */
  const activeRepoAcceptedRefreshAttemptSeq = $derived<number>(
    activeRepoAcceptedRefreshBinding?.refreshAttemptSeq ?? 0,
  );

  const isAnyOperationBusy = $derived<boolean>(
    repoStore.activeRepoId !== null
      ? activeRepoInFlightBusy || repoStore.isBusy
      : repoStore.isBusy,
  );

  /** 统一模态状态：任一确认框或模态层打开期间禁止无关背景工作区写入（R2-P1-07） */
  const isModalOpen = $derived<boolean>(ui.isModalOpen());

  /** 工作副本危险确认模态状态：仅在 Hunk/文件丢弃确认框打开期间生效，避免误伤分支重命名等对话框下的工具栏同步 */
  const isWorkingCopyDiscardModalOpen = $derived<boolean>(
    ui.isWorkingCopyDiscardModalOpen(),
  );

  /** 远端同步阻断模态状态：包含工作副本丢弃弹窗及全部 Wave 3B 高危模态（Stash / Revert / Reset / Abort / Force-Push，W3B-R2-P1-02） */
  const isSyncBlockingModalOpen = $derived<boolean>(
    ui.isSyncBlockingModalOpen(),
  );

  /** 统一工作区写能力总阻断开关（综合忙碌态、前后端恢复锁与模态打开态；保留 Refresh 可用，R2-P1-07） */
  const isWorkingCopyWriteBlocked = $derived<boolean>(
    isAnyOperationBusy || activeRepoNeedsRecovery || isModalOpen,
  );

  /** 远端同步操作精准阻断开关（覆盖忙碌态、恢复锁、工作副本丢弃模态与全部 Wave 3B 高危模态，避免 branch-op-dialog 误伤，R3-P1-05 / W3B-R2-P1-02） */
  const isSyncWriteBlocked = $derived<boolean>(
    isAnyOperationBusy ||
      activeRepoNeedsRecovery ||
      isSyncBlockingModalOpen,
  );

  const canStageWorkingCopyNow = $derived<boolean>(
    repoStore.snapshot !== null &&
      repoStore.snapshot.allowedActions.canStage &&
      !isWorkingCopyWriteBlocked,
  );

  const canUnstageWorkingCopyNow = $derived<boolean>(
    repoStore.snapshot !== null &&
      repoStore.snapshot.allowedActions.canUnstage &&
      !isWorkingCopyWriteBlocked,
  );

  const canContinueOperationNow = $derived<boolean>(
    repoStore.snapshot !== null &&
      repoStore.snapshot.allowedActions.canContinueOperation &&
      !isWorkingCopyWriteBlocked,
  );

  const canSkipOperationNow = $derived<boolean>(
    repoStore.snapshot !== null &&
      repoStore.snapshot.operationKind !== 'Merging' &&
      repoStore.snapshot.allowedActions.canSkipOperation &&
      !isWorkingCopyWriteBlocked,
  );

  const canAbortOperationNow = $derived<boolean>(
    repoStore.snapshot !== null &&
      repoStore.snapshot.allowedActions.canAbortOperation &&
      !isWorkingCopyWriteBlocked,
  );

  const canAmendToggleNow = $derived<boolean>(
    repoStore.snapshot !== null &&
      !isWorkingCopyWriteBlocked &&
      (draftStore.amend || draftStore.canAmendCurrentRepo),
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
    repoOperationState.getActiveNffEntry(
      repoStore.snapshot,
      repoStore.selectionGeneration,
    ),
  );

  const activePushRejectedNff = $derived<boolean>(activePushNffEntry !== null);

  const activePushNffDetail = $derived<string | null>(
    activePushNffEntry?.detail ?? null,
  );

  const activePushNffRefreshFailed = $derived<boolean>(
    activePushNffEntry?.refreshFailed === true,
  );

  const activePushNffRefreshError = $derived<string | null>(
    activePushNffEntry?.refreshError ?? null,
  );

  const activePushNffRefreshStatus = $derived(
    activePushNffEntry?.refreshFailed === true
      ? (activePushNffEntry.refreshStatus ?? 'retrying')
      : ('idle' as const),
  );

  /**
   * 冷启动隔离态尚未就绪判断（P2-03）：
   * - 仅当存在真实 Tauri 或 IPC 适配器且 `bootstrap` 尚未返回（status 为 idle/loading）时为 true；
   * - 一旦 `bootstrap` 返回（即使旧版本省略 `isolatedMode` 字段），立即解除等待并按非隔离兼容处理；
   * - 非 Tauri 浏览器预览回退态（`isNonTauriFallback`）不阻塞。
   */
  const isCloneIsolationStatePending = $derived<boolean>(
    repoStore.bootstrap === null &&
      !repoStore.isNonTauriFallback &&
      (isTauriRuntime() || getIpcTransportAdapter() !== null) &&
      (repoStore.bootstrapStatus === 'idle' ||
        repoStore.bootstrapStatus === 'loading'),
  );

  /**
   * 冷启动引导失败保护（P2-01）：
   * - 当存在真实 Tauri 或 IPC 适配器且 `bootstrapStatus === 'failed'`（ping 握手失败、引导 IPC 拒绝或响应契约非法）时，
   *   仍无法确认运行环境隔离状态，必须继续阻止前台交互认证与提交，并展示中文错误与重试入口；
   * - 成功返回但缺少 `isolatedMode` 字段的旧版载荷进入 `ready` 后仍按非隔离兼容开放。
   */
  const isCloneIsolationStateFailed = $derived<boolean>(
    repoStore.bootstrap === null &&
      !repoStore.isNonTauriFallback &&
      (isTauriRuntime() || getIpcTransportAdapter() !== null) &&
      repoStore.bootstrapStatus === 'failed',
  );

  const cloneIsolationErrorMessage = $derived<string | null>(
    isCloneIsolationStateFailed
      ? (repoStore.lastError?.message ??
          '运行环境初始化失败，无法确认隔离认证策略。')
      : null,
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
      allowFetchDuringRecovery: activeRepoCanVerifyRemoteFetch,
      isSyncWriteBlocked,
      isWorkingCopyDiscardModalOpen: isSyncBlockingModalOpen,
    }),
  );

  const canNewTagNow = $derived<boolean>(
    repoStore.snapshot !== null &&
      repoStore.snapshot.headKind !== 'Unborn' &&
      repoStore.snapshot.headOid !== null &&
      !isWorkingCopyWriteBlocked,
  );

  const canManageRemotesNow = $derived<boolean>(
    repoStore.snapshot !== null && !isWorkingCopyWriteBlocked,
  );

  /** 当前活跃仓库是否存在可供撤销的栈顶记录（按 repoId 严格隔离） */
  const activeRepoUndoState = $derived(
    repoStore.activeRepoId !== null
      ? undoStore.getRepoState(repoStore.activeRepoId)
      : null,
  );

  const undoDepth = $derived<number>(activeRepoUndoState?.depth ?? 0);

  const undoTopEntry = $derived<UndoEntrySummary | null>(
    activeRepoUndoState?.topEntry ?? null,
  );

  const undoStateLoading = $derived<boolean>(
    activeRepoUndoState?.loading === true,
  );

  const undoStateError = $derived<CommandError | null>(
    activeRepoUndoState?.stateError ?? null,
  );

  const undoStateStatus = $derived<UndoStateLoadStatus>(
    activeRepoUndoState?.stateStatus ?? 'idle',
  );

  const undoPreviewOpen = $derived<boolean>(undoStore.previewOpen);

  const canUndoNow = $derived<boolean>(
    repoStore.hasRepo &&
      repoStore.activeRepoId !== null &&
      activeRepoUndoState !== null &&
      !undoStateLoading &&
      undoStateError === null &&
      activeRepoUndoState.canUndo &&
      !isWorkingCopyWriteBlocked &&
      !isModalOpen &&
      !activeRepoUndoState.executing,
  );

  const undoButtonTooltip = $derived.by<string>(() => {
    const shortcut = keyboardPlatform === 'macos' ? 'Cmd+Z' : 'Ctrl+Z';
    if (!repoStore.hasRepo) {
      return `撤销 (${shortcut}) — 请先打开本地仓库`;
    }
    if (activeRepoNeedsRecovery) {
      return `撤销 (${shortcut}) — 仓库处于写后待恢复状态，请先刷新恢复`;
    }
    if (isAnyOperationBusy || activeRepoUndoState?.executing === true) {
      return `撤销 (${shortcut}) — 当前有其他操作正在执行，请稍候`;
    }
    if (isModalOpen) {
      return `撤销 (${shortcut}) — 请先关闭当前对话框`;
    }
    // W1B-R1-P2-06：明确区分加载中、查询失败、空栈三种状态，失败态绝不误报“当前没有可撤销的本地操作”
    if (undoStateLoading) {
      return `撤销 (${shortcut}) — 正在查询撤销栈状态…`;
    }
    if (undoStateError !== null) {
      return `撤销状态查询失败（${undoStateError.code}）：${undoStateError.message} — 点击重新查询`;
    }
    if (!activeRepoUndoState?.canUndo) {
      const skipped = activeRepoUndoState?.lastSkippedReason;
      if (skipped && skipped.trim().length > 0) {
        return `撤销 (${shortcut}) — 暂无可撤销操作（最近跳过：${skipped}）`;
      }
      return `撤销 (${shortcut}) — 当前没有可撤销的本地操作`;
    }
    const summary = activeRepoUndoState.topEntry?.summary;
    if (summary && summary.trim().length > 0) {
      return `撤销：${summary}（可撤销 ${activeRepoUndoState.depth} 步，${shortcut}）`;
    }
    return `撤销本地操作（可撤销 ${activeRepoUndoState.depth} 步，${shortcut}）`;
  });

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
    !isWorkingCopyWriteBlocked && isRepoCommitReady(draftStore, repoStore.snapshot),
  );

  const canAiGenerateNow = $derived<boolean>(
    !isWorkingCopyWriteBlocked &&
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
    get activeRepoRemotes() {
      return activeRepoRemotes;
    },
    get activeRepoRemotesRevision() {
      return activeRepoRemotesRevision;
    },
    get activeRepoTags() {
      return activeRepoTags;
    },
    get activeRepoRemotesLoading() {
      return activeRepoRemotesLoading;
    },
    get activeRepoRemotesError() {
      return activeRepoRemotesError;
    },
    get activeRepoTagsLoading() {
      return activeRepoTagsLoading;
    },
    get activeRepoTagsError() {
      return activeRepoTagsError;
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
    get activeRepoCanVerifyRemoteFetch() {
      return activeRepoCanVerifyRemoteFetch;
    },
    get activeRepoRecoveryVerificationRemoteName() {
      return activeRepoRecoveryVerificationRemoteName;
    },
    get activeRepoRequiresDiffConfirmation() {
      return activeRepoRequiresDiffConfirmation;
    },
    get activeRepoWorkingCopyRecoveryLockSeq() {
      return activeRepoWorkingCopyRecoveryLockSeq;
    },
    get activeRepoRefreshSuccessSeq() {
      return activeRepoRefreshSuccessSeq;
    },
    get activeRepoRefreshAttemptSeq() {
      return activeRepoRefreshAttemptSeq;
    },
    get activeRepoAcceptedRefreshBinding() {
      return activeRepoAcceptedRefreshBinding;
    },
    get activeRepoAcceptedRefreshAttemptSeq() {
      return activeRepoAcceptedRefreshAttemptSeq;
    },
    get isAnyOperationBusy() {
      return isAnyOperationBusy;
    },
    get activeRepoManualRefreshBusy() {
      return activeRepoManualRefreshBusy;
    },
    get isModalOpen() {
      return isModalOpen;
    },
    get isWorkingCopyDiscardModalOpen() {
      return isWorkingCopyDiscardModalOpen;
    },
    get isSyncBlockingModalOpen() {
      return isSyncBlockingModalOpen;
    },
    get isWorkingCopyWriteBlocked() {
      return isWorkingCopyWriteBlocked;
    },
    get isSyncWriteBlocked() {
      return isSyncWriteBlocked;
    },
    get canStageWorkingCopyNow() {
      return canStageWorkingCopyNow;
    },
    get canUnstageWorkingCopyNow() {
      return canUnstageWorkingCopyNow;
    },
    get canContinueOperationNow() {
      return canContinueOperationNow;
    },
    get canSkipOperationNow() {
      return canSkipOperationNow;
    },
    get canAbortOperationNow() {
      return canAbortOperationNow;
    },
    get canAmendToggleNow() {
      return canAmendToggleNow;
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
    get activePushNffRefreshFailed() {
      return activePushNffRefreshFailed;
    },
    get activePushNffRefreshError() {
      return activePushNffRefreshError;
    },
    get activePushNffRefreshStatus() {
      return activePushNffRefreshStatus;
    },
    get isCloneIsolationStatePending() {
      return isCloneIsolationStatePending;
    },
    get isCloneIsolationStateFailed() {
      return isCloneIsolationStateFailed;
    },
    get cloneIsolationErrorMessage() {
      return cloneIsolationErrorMessage;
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
    get canNewTagNow() {
      return canNewTagNow;
    },
    get canManageRemotesNow() {
      return canManageRemotesNow;
    },
    get canUndoNow() {
      return canUndoNow;
    },
    get undoDepth() {
      return undoDepth;
    },
    get undoTopEntry() {
      return undoTopEntry;
    },
    get undoStateLoading() {
      return undoStateLoading;
    },
    get undoStateError() {
      return undoStateError;
    },
    get undoStateStatus() {
      return undoStateStatus;
    },
    get undoPreviewOpen() {
      return undoPreviewOpen;
    },
    get undoButtonTooltip() {
      return undoButtonTooltip;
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
