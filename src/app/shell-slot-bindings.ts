// 顶层核心插槽（Toolbar / Sidebar / Working Copy / DiffViewer）声明式 Props 适配器：
// - 动态响应式字段采用 getter 访问器直连 Svelte 5 Runes 状态，保留细粒度追踪；
// - 全部事件回调在工厂创建时一次性固化为稳定引用，避免子组件 $effect 因回调重建而重复卸载重绑。
import {
  normalizeCommandError,
  repoOpenInEditor,
  type CommandError,
  type DiffBasis,
  type RefEntry,
  type RemoteEntry,
  type TagEntry,
} from '$lib/ipc';
import { actionsStore } from '$stores/actions.svelte';
import { draftStore } from '$stores/draft.svelte';
import type { FocusStore } from '$stores/focus.svelte';
import { repoStore } from '$stores/repo.svelte';
import { undoStore } from '$stores/undo.svelte';
import type { DiffViewMode } from '../components/diff-viewer/diffViewerModel';
import type {
  HunkActionFeedback,
  HunkRefreshContext,
  HunkRefreshReason,
} from '../components/diff-viewer/hunkActionsModel';
import type { FileMenuFeedback } from '../components/working-copy/fileMenuModel';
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
import type { TagOperations } from './tag-operations';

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
  tagOps?: TagOperations;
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
    tagOps,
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
  const onStashSaveAction = (): void => {
    if (!repoStore.hasRepo || shellDerived.isWorkingCopyWriteBlocked) {
      return;
    }
    ui.openStashSaveDialog();
  };
  const onUndoAction = (): void => {
    // W1B-R1-P2-01 / W1B-R1-P1-03：将打开撤销预览与等待响应解耦，并同步传入当前快照版本基线
    if (!shellDerived.canUndoNow) {
      return;
    }
    const activeSnap =
      repoStore.snapshot !== null &&
      repoStore.snapshot.repoId === repoStore.activeRepoId
        ? repoStore.snapshot
        : null;
    void undoStore.openUndoPreview({
      baselineStateVersion: activeSnap?.stateVersion ?? null,
      baselineIndexVersion: activeSnap?.indexVersion ?? null,
    });
  };
  const onRetryUndoState = (): void => {
    // W1B-R1-P2-06：摘要查询失败态提供直接重新查询入口
    const activeId = repoStore.activeRepoId;
    if (
      activeId === null ||
      shellDerived.isModalOpen ||
      shellDerived.isAnyOperationBusy ||
      shellDerived.activeRepoNeedsRecovery
    ) {
      return;
    }
    void undoStore.refreshUndoState(activeId);
  };
  const onOpenForcePushDialog = (): void => {
    if (
      !repoStore.hasRepo ||
      shellDerived.isSyncWriteBlocked ||
      shellDerived.activeRepoNeedsRecovery
    ) {
      return;
    }
    ui.openForcePushDialog();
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
  const onContinueOperation = (): Promise<void> => {
    if (shellDerived.isWorkingCopyWriteBlocked || shellDerived.isModalOpen) {
      return Promise.resolve();
    }
    if (repoStore.snapshot?.operationKind === 'Reverting') {
      return repoPipeline.historyOps
        .revertContinue()
        .then(() => undefined)
        .catch(() => undefined);
    }
    return repoPipeline.runRepoOperationExit('continue');
  };
  const onSkipOperation = (): Promise<void> =>
    repoPipeline.runRepoOperationExit('skip');
  const onAbortOperation = (): Promise<void> => {
    if (shellDerived.isWorkingCopyWriteBlocked || shellDerived.isModalOpen) {
      return Promise.resolve();
    }
    if (repoStore.snapshot?.operationKind === 'Reverting') {
      ui.openRevertAbortDialog();
      return Promise.resolve();
    }
    return repoPipeline.runRepoOperationExit('abort');
  };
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
    repoPipeline.runStageOrUnstagePaths('stage', paths, {
      callerHandlesRecoveryRefresh: true,
    });
  const onUnstagePaths = (paths: string[]): Promise<void> =>
    repoPipeline.runStageOrUnstagePaths('unstage', paths, {
      callerHandlesRecoveryRefresh: true,
    });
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
  const onHunkFeedback = (feedback: HunkActionFeedback): void => {
    // 仅接受归属当前活动仓库与当前会话代次的 Hunk 反馈，防跨仓污染（P1-W2B-04）
    if (
      feedback.repoId !== undefined &&
      feedback.repoId !== null &&
      feedback.repoId !== repoStore.activeRepoId
    ) {
      return;
    }
    if (
      typeof feedback.selectionGeneration === 'number' &&
      feedback.selectionGeneration !== repoStore.selectionGeneration
    ) {
      return;
    }
    ui.setShellNotice({
      level: feedback.level,
      title: feedback.title,
      message: feedback.message,
      nextStep: null,
      errorCode: feedback.errorCode ?? null,
    });
  };
  const onRefreshAfterHunk = async (
    reason: HunkRefreshReason,
    context?: HunkRefreshContext,
  ): Promise<{
    readonly ok: boolean;
    readonly superseded?: boolean;
    readonly error?: CommandError;
  }> => {
    if (
      reason === 'stale' ||
      reason === 'failed' ||
      reason === 'recovery'
    ) {
      // R6-P1-01：Hunk 异常/过期补偿刷新失败或快照未接纳时，主壳直接绑定 requiresDiffConfirmation: true，不依赖 DiffViewer 存活
      const outcome = await repoPipeline.refreshRepoForM12({
        repoId: context?.repoId,
        selectionGeneration: context?.selectionGeneration,
        requiresDiffConfirmation: true,
      });
      return outcome.ok
        ? { ok: true }
        : {
            ok: false,
            superseded: outcome.superseded,
            error: outcome.error,
          };
    }
    return { ok: true };
  };
  const onHunkModalOpenChange = (open: boolean): void => {
    ui.hunkDiscardDialogOpen = open;
  };
  const onFileMenuFeedback = (feedback: FileMenuFeedback): void => {
    // 仅接受归属当前活动仓库与当前会话代次的文件菜单反馈，防卸载或 A→B→A 回切后迟到污染（P1-W2B-05 / R2-P1-02）
    if (
      feedback.repoId !== undefined &&
      feedback.repoId !== null &&
      feedback.repoId !== repoStore.activeRepoId
    ) {
      return;
    }
    if (
      typeof feedback.selectionGeneration === 'number' &&
      feedback.selectionGeneration !== repoStore.selectionGeneration
    ) {
      return;
    }
    ui.setShellNotice({
      level: feedback.level,
      title: feedback.title,
      message: feedback.message,
      nextStep: feedback.nextStep ?? null,
      errorCode: feedback.errorCode ?? null,
    });
  };
  const onRequestFileMenuRefresh = async (context?: {
    readonly repoId: string;
    readonly selectionGeneration?: number;
  }): Promise<{
    readonly ok: boolean;
    readonly superseded?: boolean;
    readonly error?: CommandError;
  }> => {
    const outcome = await repoPipeline.refreshRepoForM12(context);
    return outcome.ok
      ? { ok: true }
      : {
          ok: false,
          superseded: outcome.superseded,
          error: outcome.error,
        };
  };
  const onDiscardModalOpenChange = (open: boolean): void => {
    ui.fileDiscardDialogOpen = open;
  };
  /** FileList 专属恢复锁同步回调：仅拥有快照级恢复解锁权限，严禁越权声明 diffConfirmed: true，并同步校验最新 refreshAttemptSeq（R6-P1-02 / R9-P1-01） */
  const onFileListRecoveryBlockChange = (state: {
    readonly repoId: string;
    readonly selectionGeneration?: number;
    readonly blocked: boolean;
    readonly reason: string | null;
    readonly lockSeq?: number;
    readonly confirmedRefreshSeq?: number;
    readonly confirmedRefreshAttemptSeq?: number;
  }): number | void => {
    if (
      state.repoId.trim().length === 0 ||
      state.repoId !== repoStore.activeRepoId
    ) {
      return;
    }
    if (
      typeof state.selectionGeneration === 'number' &&
      state.selectionGeneration !== repoStore.selectionGeneration
    ) {
      return;
    }
    const targetGen = state.selectionGeneration ?? repoStore.selectionGeneration;
    if (state.blocked) {
      return repoOperationState.markRepoNeedsRecovery(
        state.repoId,
        state.reason ?? '自动补偿刷新失败，请手动刷新核对仓库状态后再继续写操作。',
        {
          scope: 'working_copy',
          generation: targetGen,
          requiresDiffConfirmation: false,
        },
      );
    }
    if (typeof state.lockSeq !== 'number' || state.lockSeq <= 0) {
      return;
    }
    // R6-P1-02 / R9-P1-01：FileList 仅能确认快照恢复，绝不传入 diffConfirmed: true，并透传最新确认代次防止过期自动补偿越权清锁
    repoOperationState.clearRepoNeedsRecovery(state.repoId, {
      scope: 'working_copy',
      generation: targetGen,
      lockSeq: state.lockSeq,
      diffConfirmed: false,
      confirmedRefreshSeq: state.confirmedRefreshSeq,
      confirmedRefreshAttemptSeq: state.confirmedRefreshAttemptSeq,
      requireSnapshotRefreshConfirmed: true,
    });
  };

  /** DiffViewer 专属恢复锁同步回调：仅在真实确认 Diff accepted 或 selection_cleared 后才允许提交 diffConfirmed: true 与对应 confirmedRefreshSeq / confirmedRefreshAttemptSeq 解锁（R4-P1-01 / R5-P1-01 / R5-P1-03 / R6-P1-02 / R6-P1-03） */
  const onDiffViewerRecoveryBlockChange = (state: {
    readonly repoId: string;
    readonly selectionGeneration?: number;
    readonly blocked: boolean;
    readonly reason: string | null;
    readonly lockSeq?: number;
    readonly requiresDiffConfirmation?: boolean;
    readonly diffConfirmed?: boolean;
    readonly confirmedRefreshSeq?: number;
    readonly confirmedRefreshAttemptSeq?: number;
    readonly releaseDiffConfirmationWait?: boolean;
  }): number | void => {
    if (
      state.repoId.trim().length === 0 ||
      state.repoId !== repoStore.activeRepoId
    ) {
      return;
    }
    if (
      typeof state.selectionGeneration === 'number' &&
      state.selectionGeneration !== repoStore.selectionGeneration
    ) {
      return;
    }
    const targetGen = state.selectionGeneration ?? repoStore.selectionGeneration;
    // R5-P1-01：同仓切换视图导致 DiffViewer 卸载时严禁清除或降级 requiresDiffConfirmation
    if (state.releaseDiffConfirmationWait === true) {
      return;
    }
    if (state.blocked) {
      return repoOperationState.markRepoNeedsRecovery(
        state.repoId,
        state.reason ?? '自动补偿刷新失败，请手动刷新核对仓库状态后再继续写操作。',
        {
          scope: 'working_copy',
          generation: targetGen,
          requiresDiffConfirmation: state.requiresDiffConfirmation === true,
        },
      );
    }
    // R4-P1-02 路径 B / R5-P1-03 / R6-P1-02 / R6-P1-03：组件解锁必须携带最新专属 lockSeq 令牌、diffConfirmed: true 与不早于当前最新 refreshSuccessSeq / refreshAttemptSeq 的确认代次
    if (typeof state.lockSeq !== 'number' || state.lockSeq <= 0) {
      return;
    }
    repoOperationState.clearRepoNeedsRecovery(state.repoId, {
      scope: 'working_copy',
      generation: targetGen,
      lockSeq: state.lockSeq,
      diffConfirmed: state.diffConfirmed === true,
      confirmedRefreshSeq: state.confirmedRefreshSeq,
      confirmedRefreshAttemptSeq: state.confirmedRefreshAttemptSeq,
      requireSnapshotRefreshConfirmed: true,
    });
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
    get canUndo() {
      return shellDerived.canUndoNow;
    },
    get undoDepth() {
      return shellDerived.undoDepth;
    },
    get undoSummary() {
      return shellDerived.undoTopEntry?.summary ?? null;
    },
    get undoStateLoading() {
      return shellDerived.undoStateLoading;
    },
    get undoStateError() {
      return shellDerived.undoStateError;
    },
    get undoStateStatus() {
      return shellDerived.undoStateStatus;
    },
    get undoTooltip() {
      return shellDerived.undoButtonTooltip;
    },
    get isUndoPreviewOpen() {
      return shellDerived.undoPreviewOpen;
    },
    get isModalOpen() {
      return shellDerived.isModalOpen;
    },
    get needsRecovery() {
      return shellDerived.activeRepoNeedsRecovery;
    },
    get allowFetchDuringRecovery() {
      return shellDerived.activeRepoCanVerifyRemoteFetch;
    },
    get isWorkingCopyWriteBlocked() {
      return shellDerived.isWorkingCopyWriteBlocked;
    },
    get isSyncWriteBlocked() {
      return shellDerived.isSyncWriteBlocked;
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
    onStashSaveAction,
    onUndoAction,
    onRetryUndoState,
    onOpenForcePushDialog,
    get canForcePushWithLease() {
      return (
        repoStore.snapshot !== null &&
        repoStore.snapshot.headKind === 'Normal' &&
        repoStore.snapshot.headOid !== null &&
        !shellDerived.isSyncWriteBlocked &&
        !shellDerived.activeRepoNeedsRecovery
      );
    },
    get forcePushDisabledReason() {
      if (shellDerived.activeRepoNeedsRecovery) {
        return (
          shellDerived.activeRepoRecoveryReason ??
          '仓库处于写后待恢复状态，请先刷新恢复后再执行安全强制推送'
        );
      }
      return null;
    },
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

  const onAddRemote = (): void => {
    if (!shellDerived.canManageRemotesNow) {
      return;
    }
    ui.openRemoteDialog({ mode: 'add' });
  };
  const onEditRemote = (remote: RemoteEntry): void => {
    if (!shellDerived.canManageRemotesNow) {
      return;
    }
    ui.openRemoteDialog({ mode: 'edit', remote });
  };
  const onRenameRemote = (remote: RemoteEntry): void => {
    if (!shellDerived.canManageRemotesNow) {
      return;
    }
    ui.openRemoteDialog({ mode: 'rename', remote });
  };
  const onDeleteRemote = (remote: RemoteEntry): void => {
    if (!shellDerived.canManageRemotesNow) {
      return;
    }
    ui.openRemoteDialog({ mode: 'delete', remote });
  };
  const onPruneRemote = (remote: RemoteEntry): void => {
    if (!shellDerived.canManageRemotesNow) {
      return;
    }
    ui.openRemoteDialog({ mode: 'prune', remote });
  };
  const onRefreshRemotes = (): void => {
    const activeId = repoStore.activeRepoId;
    if (activeId !== null) {
      void repoPipeline.loadRemotesForActiveRepo(
        activeId,
        repoStore.selectionGeneration,
      );
    }
  };
  const onCreateTag = (): void => {
    if (!shellDerived.canNewTagNow) {
      return;
    }
    ui.openTagDialog({ mode: 'create' });
  };
  const onCheckoutTag = (tag: TagEntry): void => {
    if (shellDerived.isWorkingCopyWriteBlocked || tagOps === undefined) {
      return;
    }
    void tagOps.checkoutTag(tag).catch(() => {});
  };
  const onDeleteTagLocal = (tag: TagEntry): void => {
    if (shellDerived.isWorkingCopyWriteBlocked) {
      return;
    }
    ui.openTagDialog({ mode: 'delete_local', tag });
  };
  const onPushTagSingle = (tag: TagEntry): void => {
    if (shellDerived.isWorkingCopyWriteBlocked) {
      return;
    }
    ui.openTagDialog({ mode: 'push', pushScope: 'single', tag });
  };
  const onPushTagsAll = (): void => {
    if (shellDerived.isWorkingCopyWriteBlocked) {
      return;
    }
    ui.openTagDialog({ mode: 'push', pushScope: 'all' });
  };
  const onDeleteTagRemote = (tag: TagEntry): void => {
    if (shellDerived.isWorkingCopyWriteBlocked) {
      return;
    }
    ui.openTagDialog({ mode: 'delete_remote', tag });
  };
  const onToggleVerifyTagSignatures = (nextVerify: boolean): void => {
    ui.repoTagsVerifySignatures = nextVerify;
    const activeId = repoStore.activeRepoId;
    if (activeId !== null) {
      void repoPipeline.loadTagsForActiveRepo(
        activeId,
        repoStore.selectionGeneration,
        { verifySignatures: nextVerify },
      );
    }
  };
  const onRefreshTags = (): void => {
    const activeId = repoStore.activeRepoId;
    if (activeId !== null) {
      void repoPipeline.loadTagsForActiveRepo(
        activeId,
        repoStore.selectionGeneration,
      );
    }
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
    get remoteEntries() {
      return shellDerived.activeRepoRemotes;
    },
    get remotesLoading() {
      return shellDerived.activeRepoRemotesLoading;
    },
    get remotesError() {
      return shellDerived.activeRepoRemotesError;
    },
    get tagEntries() {
      return shellDerived.activeRepoTags;
    },
    get tagsLoading() {
      return shellDerived.activeRepoTagsLoading;
    },
    get tagsError() {
      return shellDerived.activeRepoTagsError;
    },
    get verifyTagSignatures() {
      return ui.repoTagsVerifySignatures;
    },
    onAddRemote,
    onEditRemote,
    onRenameRemote,
    onDeleteRemote,
    onPruneRemote,
    onRefreshRemotes,
    onCreateTag,
    onCheckoutTag,
    onDeleteTagLocal,
    onPushTagSingle,
    onPushTagsAll,
    onDeleteTagRemote,
    onToggleVerifyTagSignatures,
    onRefreshTags,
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
      return shellDerived.isWorkingCopyWriteBlocked;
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
      return shellDerived.isWorkingCopyWriteBlocked;
    },
    get platform() {
      return shellDerived.keyboardPlatform;
    },
    listenGlobalShortcut: false,
    disableLocalShortcutListener: true,
    onGenerateStart: repoPipeline.handleAiGenerateStart,
    onOpenAiSettings,
  };

  /** Composer 专用重扫适配器：直接复用主壳结构化裁决结果，拒绝未获接纳快照且不再二次回流至 handleIncomingSnapshot（R5-P1-02） */
  const refreshSnapshotForComposer = async (repoId: string) => {
    const result = await repoPipeline.rescanRepoSnapshotWithStatus(repoId);
    return {
      snapshot: result.snapshot,
      applied: result.applied,
      staleSession: result.staleSession,
      alreadyHandledByController: true,
    };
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
      return shellDerived.isWorkingCopyWriteBlocked;
    },
    commitExecutor: repoPipeline.executeRepoCommit,
    refreshSnapshot: refreshSnapshotForComposer,
    onCommitSuccess: repoPipeline.handleCommitSuccess,
    onAmendChange: repoPipeline.handleComposerAmendChange,
  };

  /** Working Copy 变更文件列表 Props 适配器 */
  const fileListProps = {
    get repoId() {
      return repoStore.activeRepoId;
    },
    get selectionGeneration() {
      return repoStore.selectionGeneration;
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
    get needsRecovery() {
      return shellDerived.activeRepoNeedsRecovery;
    },
    get recoveryReason() {
      return shellDerived.activeRepoRecoveryReason;
    },
    get refreshSuccessGeneration() {
      return shellDerived.activeRepoRefreshSuccessSeq;
    },
    get refreshAttemptGeneration() {
      return shellDerived.activeRepoRefreshAttemptSeq;
    },
    get externalModalOpen() {
      return (
        ui.hunkDiscardDialogOpen ||
        ui.openQuicklyOpen ||
        ui.pendingCloneRequest !== null ||
        ui.branchCreateDialogOpen ||
        ui.branchOpDialog !== null ||
        ui.stashSaveDialogOpen ||
        ui.stashDropDialogOpen ||
        ui.revertDialogTarget !== null ||
        ui.resetDialogTarget !== null ||
        ui.revertAbortDialogOpen ||
        ui.forcePushDialogOpen
      );
    },
    get worktreePath() {
      return repoStore.snapshot?.worktreePath ?? null;
    },
    get stateVersion() {
      return repoStore.snapshot?.stateVersion ?? 1;
    },
    get indexVersion() {
      return repoStore.snapshot?.indexVersion ?? 1;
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
    onPrepareDiscardFiles: repoPipeline.prepareDiscardFiles,
    onDiscardFiles: repoPipeline.discardFiles,
    onAppendGitignore: repoPipeline.appendGitignore,
    onRequestRefresh: onRequestFileMenuRefresh,
    onFileMenuFeedback,
    onDiscardModalOpenChange,
    onRecoveryBlockChange: onFileListRecoveryBlockChange,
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
    enableHunkActions: true,
    get hunkActionsBusy() {
      return (
        shellDerived.isAnyOperationBusy ||
        ui.fileDiscardDialogOpen ||
        ui.openQuicklyOpen ||
        ui.pendingCloneRequest !== null ||
        ui.branchCreateDialogOpen ||
        ui.branchOpDialog !== null ||
        ui.stashSaveDialogOpen ||
        ui.stashDropDialogOpen ||
        ui.revertDialogTarget !== null ||
        ui.resetDialogTarget !== null ||
        ui.revertAbortDialogOpen ||
        ui.forcePushDialogOpen
      );
    },
    get selectionGeneration() {
      return repoStore.selectionGeneration;
    },
    get hunkRecoveryBlocked() {
      return shellDerived.activeRepoNeedsRecovery;
    },
    get hunkRecoveryReason() {
      return shellDerived.activeRepoRecoveryReason;
    },
    get hunkRecoveryRepoId() {
      return repoStore.activeRepoId;
    },
    get hunkDiffConfirmationRequired() {
      return shellDerived.activeRepoRequiresDiffConfirmation;
    },
    get hunkRecoveryLockSeq() {
      return shellDerived.activeRepoWorkingCopyRecoveryLockSeq;
    },
    get refreshSuccessGeneration() {
      return shellDerived.activeRepoRefreshSuccessSeq;
    },
    get refreshAttemptGeneration() {
      return shellDerived.activeRepoRefreshAttemptSeq;
    },
    get acceptedRefreshAttemptGeneration() {
      return shellDerived.activeRepoAcceptedRefreshAttemptSeq;
    },
    get acceptedRefreshBinding() {
      return shellDerived.activeRepoAcceptedRefreshBinding;
    },
    onBasisChange,
    onViewModeChange: handleDiffViewModeChange,
    onIgnoreWhitespaceChange: handleIgnoreWhitespaceChange,
    onApplyHunk: repoPipeline.applyHunk,
    onRefreshAfterHunk,
    onHunkFeedback,
    onHunkModalOpenChange,
    onRecoveryBlockChange: onDiffViewerRecoveryBlockChange,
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
