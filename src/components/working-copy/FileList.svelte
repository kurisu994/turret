<script module lang="ts">
  // 纯逻辑已按职责拆分至同级 .ts 模块，此处保留原具名导出与模块作用域绑定
  import * as __mod_fileListModel from './fileListModel';
  import type {
    FileListViewMode,
    FileCheckboxState,
    FileToggleIntent,
    StatusBadgeInfo,
    FileDisplayLabel,
    FileTreeDirNode,
    FileTreeFileNode,
    FileTreeNode,
    FileListVisibleDirRow,
    FileListVisibleFileRow,
    FileListVisibleRow,
    ScrollAnchorSnapshot,
    FileListKeyAction,
    FileListBulkActionKind,
    FileListActionState,
    FileListActionResult,
    FileStageToggleEligibilityInput,
    FileStageToggleDisableReason,
    FileStageToggleEligibility,
    ResolveFileListKeyActionOptions,
    FileListToggleActionOptions,
    FileListBulkActionOptions,
    FileListActionHandlers,
    FileListActionCoordinator,
  } from './fileListModel';
  import * as __mod_fileListTree from './fileListTree';
  import * as __mod_fileListActions from './fileListActions';
  import * as __mod_fileListDirModel from './fileListDirModel';
  import type {
    AllowedActions,
    AppendGitignoreRequest,
    AppendGitignoreResponse,
    CommandError,
    DiscardFilesRequest,
    DiscardFilesResponse,
    FileStatusEntry,
    PrepareDiscardFilesRequest,
    PrepareDiscardFilesResponse,
    RepoSnapshot,
  } from '$lib/ipc';
  export const computeDirectoryCheckboxState = __mod_fileListDirModel.computeDirectoryCheckboxState;
  export const summarizeDirectoryEntries = __mod_fileListDirModel.summarizeDirectoryEntries;
  export const resolveDirectoryToggleIntent = __mod_fileListDirModel.resolveDirectoryToggleIntent;
  export const resolveDirectoryToggleTargetPaths =
    __mod_fileListDirModel.resolveDirectoryToggleTargetPaths;
  export const evaluateDirectoryStageToggleEligibility =
    __mod_fileListDirModel.evaluateDirectoryStageToggleEligibility;
  export const isStagedStatus = __mod_fileListModel.isStagedStatus;
  export const isUnstagedStatus = __mod_fileListModel.isUnstagedStatus;
  export const isConflictedEntry = __mod_fileListModel.isConflictedEntry;
  export const computeCheckboxState = __mod_fileListModel.computeCheckboxState;
  export const resolveSpaceToggleAction = __mod_fileListModel.resolveSpaceToggleAction;
  export const resolveUnstagePathsForEntry = __mod_fileListModel.resolveUnstagePathsForEntry;
  export const resolveToggleTargetPaths = __mod_fileListModel.resolveToggleTargetPaths;
  export const evaluateFileStageToggleEligibility = __mod_fileListModel.evaluateFileStageToggleEligibility;
  export const getFileChangeStatusBadge = __mod_fileListModel.getFileChangeStatusBadge;
  export const formatFileDisplayLabel = __mod_fileListModel.formatFileDisplayLabel;
  export const buildFileTree = __mod_fileListTree.buildFileTree;
  export const flattenVisibleFileItems = __mod_fileListTree.flattenVisibleFileItems;
  export const resolveNextSelectionAfterSnapshot = __mod_fileListTree.resolveNextSelectionAfterSnapshot;
  export const captureScrollAnchor = __mod_fileListTree.captureScrollAnchor;
  export const restoreScrollTopAfterSnapshot = __mod_fileListTree.restoreScrollTopAfterSnapshot;
  export const resolveFileListKeyAction = __mod_fileListTree.resolveFileListKeyAction;
  export const getStageablePaths = __mod_fileListTree.getStageablePaths;
  export const getUnstageablePaths = __mod_fileListTree.getUnstageablePaths;
  export const createFileListActionCoordinator = __mod_fileListActions.createFileListActionCoordinator;
  export type {
    FileListViewMode,
    FileCheckboxState,
    FileToggleIntent,
    StatusBadgeInfo,
    FileDisplayLabel,
    FileTreeDirNode,
    FileTreeFileNode,
    FileTreeNode,
    FileListVisibleDirRow,
    FileListVisibleFileRow,
    FileListVisibleRow,
    ScrollAnchorSnapshot,
    FileListKeyAction,
    FileListBulkActionKind,
    FileListActionState,
    FileListActionResult,
    FileStageToggleEligibilityInput,
    FileStageToggleDisableReason,
    FileStageToggleEligibility,
    ResolveFileListKeyActionOptions,
    FileListToggleActionOptions,
    FileListBulkActionOptions,
    FileListActionHandlers,
    FileListActionCoordinator,
  };
</script>

<script lang="ts">
  // Working Copy 变更文件列表组件：树形/扁平切换、两列状态、三态复选框、键盘导航、锚点保位与失败回滚
  import { onDestroy, untrack } from 'svelte';
  import {
    focusStore,
    type FocusStore,
    type FocusablePaneTarget,
  } from '$stores/focus.svelte';
  import {
    buildCollapsedDirSet,
    buildRenderedFileListRows,
    computeFileListSummaryCounts,
    evaluateBulkActionsViewModel,
    resolveEffectiveFocusedRowId,
    resolveEffectiveSelectedPath,
    type FileListBulkActionsViewModel,
    type FileListSummaryCounts,
    type RenderedFileListRow,
  } from './fileListViewModel';
  import {
    createConflictEditorLauncher,
    createFileListKeyboardDispatcher,
    createFileListSnapshotTracker,
    queryFileListRowElement,
    type ConflictEditorLaunchState,
  } from './fileListSession';
  import FileListToolbar from './FileListToolbar.svelte';
  import FileListRow from './FileListRow.svelte';
  import FileMenu from './FileMenu.svelte';
  import FileDiscardDialog from './FileDiscardDialog.svelte';
  import {
    buildFileContextMenuModel,
    buildFileEntryDiscardFingerprint,
    computeFileMenuPositionStyle,
    handleFileMenuKeyDown,
    isSamePendingFileDiscardConfirm,
    restoreFocusToFileRow,
    validatePendingDiscardBeforeConfirm,
    validatePreparedDiscardConsistency,
    type ClipboardTextWriter,
    type FileContextMenuItem,
    type FileContextMenuModel,
    type FileContextMenuState,
    type FileMenuFeedback,
    type FileMenuInvocationContext,
    type PendingFileDiscardConfirm,
  } from './fileMenuModel';
  import type { IgnoreTargetKind } from './gitignoreRuleModel';
  import { normalizeCommandError } from '$lib/ipc';
  import {
    attachFileMenuDismissListeners,
    extractFileMenuErrorRecoveryDetails,
    formatStageOrUnstageErrorFeedback,
    runAppendGitignoreAction,
    runConfirmDiscardStep,
    runCopyFilePathAction,
    runOpenFileInEditorAction,
    runPrepareDiscardStep,
  } from './fileMenuController';

  interface FileListProps {
    /** 当前仓库标识（跨仓切换时自动清理选中、折叠、pending 与错误状态） */
    repoId?: string | null;
    /** 外部仓库选择会话代次（用于切仓/A→B→A 切回后严格隔离异步文件菜单在途态、反馈与刷新） */
    selectionGeneration?: number;
    /** 变更文件条目列表（源自 RepoSnapshot.files） */
    files: readonly FileStatusEntry[];
    /** 当前仓库允许动作能力集合（用于门控 Stage All / Unstage All） */
    allowedActions?: AllowedActions;
    /** 仓库是否处于全局忙碌态 */
    isBusy?: boolean;
    /** 当前仓库是否处于写后重扫失败待恢复阻断态（恢复前阻止盲目重复提交写操作） */
    needsRecovery?: boolean;
    /** 当前仓库待恢复阻断原因说明 */
    recoveryReason?: string | null;
    /** 同仓同会话已接纳的显式刷新成功代次（即使返回同版本快照也能解除本地恢复锁，R2-P1-06） */
    refreshSuccessGeneration?: number;
    /** 同仓同会话最新显式手动刷新尝试代次（发起瞬间即推进，用于作废早于本次尝试的过期自动补偿解锁资格，R9-P1-01） */
    refreshAttemptGeneration?: number;
    /** 前端补偿刷新失败建立/解除本地恢复锁时通知主壳同步按仓快照级恢复状态（建锁返回专属 lockSeq 令牌，解锁仅限快照确认并透传最新刷新尝试代次，绝不确认 Diff，R2-P1-06 / R2-P1-07 / R4-P1-02 / R6-P1-02 / R9-P1-01） */
    onRecoveryBlockChange?: (state: {
      readonly repoId: string;
      readonly selectionGeneration?: number;
      readonly blocked: boolean;
      readonly reason: string | null;
      readonly lockSeq?: number;
      readonly confirmedRefreshSeq?: number;
      readonly confirmedRefreshAttemptSeq?: number;
    }) => number | void;
    /** 外部是否有其他模态确认框处于打开状态（打开期间禁用背景文件写操作，R2-P1-07） */
    externalModalOpen?: boolean;
    /** 当前仓库工作区根目录绝对路径（供右键菜单复制绝对路径使用） */
    worktreePath?: string | null;
    /** 当前仓库状态版本号（供右键菜单 .gitignore 追加与 Discard 一致性校验） */
    stateVersion?: number;
    /** 当前仓库索引版本号（供右键菜单 .gitignore 追加与 Discard 一致性校验） */
    indexVersion?: number;
    /** 可选外部可信目标文件/目录类型判定函数（用于 .gitignore 目录类型对齐） */
    resolveTargetKind?: (entry: FileStatusEntry) => IgnoreTargetKind;
    /** 跨入口共享的外部编辑器在途目标路径（由应用壳在 StatusBanner 与 FileList 间同步以防并发重入） */
    pendingEditorPath?: string | null;
    /** 外部受控视图模式（'tree' | 'flat'） */
    viewMode?: FileListViewMode;
    /** 非受控模式下的初始视图模式（默认 'tree'） */
    defaultViewMode?: FileListViewMode;
    /** 外部受控选中文件路径（repoPath）；省略时组件内部管理选中态 */
    selectedPath?: string | null;
    /** 非受控模式下的初始选中路径 */
    defaultSelectedPath?: string | null;
    /** 初始折叠目录路径列表（仅树形视图有效） */
    initialCollapsedDirs?: readonly string[];
    /** 外部透传的最近一次错误（动作失败错误优先呈现） */
    lastError?: CommandError | null;
    /** 估算单行高度像素（供滚动锚点恢复计算使用，默认 28） */
    estimatedRowHeight?: number;
    /** 绑定的焦点 Store 实例（默认全局 focusStore） */
    focus?: FocusStore;
    /** 选中文件变化回调 */
    onSelectFile?: (entry: FileStatusEntry | null) => void;
    /** 视图模式切换回调 */
    onViewModeChange?: (mode: FileListViewMode) => void;
    /** 暂存指定路径回调（Promise reject 时立即回滚 pending 态并展示错误，绝不显示假勾选） */
    onStagePaths?: (paths: string[]) => void | Promise<void>;
    /** 取消暂存指定路径回调 */
    onUnstagePaths?: (paths: string[]) => void | Promise<void>;
    /** 全部暂存动作桩回调 */
    onStageAll?: (paths: string[]) => void | Promise<void>;
    /** 全部取消暂存动作桩回调 */
    onUnstageAll?: (paths: string[]) => void | Promise<void>;
    /** 在外部编辑器打开文件回调 */
    onOpenInEditor?: (repoPath: string) => void | Promise<void>;
    /** 准备文件 Discard 两步流第一步回调（未传时默认调用 repoPrepareDiscardFiles） */
    onPrepareDiscardFiles?: (
      request: PrepareDiscardFilesRequest,
    ) => Promise<PrepareDiscardFilesResponse>;
    /** 确认执行文件 Discard 两步流第二步回调（未传时默认调用 repoDiscardFiles） */
    onDiscardFiles?: (
      request: DiscardFilesRequest,
    ) => Promise<DiscardFilesResponse>;
    /** 执行追加 .gitignore 规则回调（未传时默认调用 repoAppendGitignore） */
    onAppendGitignore?: (
      request: AppendGitignoreRequest,
    ) => Promise<AppendGitignoreResponse>;
    /** 文件菜单写操作返回新快照后的外部同步回调（独立单测使用；主壳生产接线由 M1.2 操作控制器统一按代次落库） */
    onSnapshotApplied?: (snapshot: RepoSnapshot) => void;
    /** 文件菜单操作失败/过期/刷新失败后的外部重扫回调（返回 false 或 `{ ok: false }` 或抛错表示补偿刷新失败） */
    onRequestRefresh?: (context?: {
      readonly repoId: string;
      readonly selectionGeneration?: number;
    }) =>
      | void
      | boolean
      | {
          readonly ok: boolean;
          readonly superseded?: boolean;
          readonly error?: { readonly message?: string } | string | null;
        }
      | Promise<
          | boolean
          | {
              readonly ok: boolean;
              readonly superseded?: boolean;
              readonly error?: { readonly message?: string } | string | null;
            }
          | void
        >;
    /** 文件菜单执行结果反馈回调（供主壳同步至顶部通知条） */
    onFileMenuFeedback?: (feedback: FileMenuFeedback) => void;
    /** 文件 Discard 二次确认框打开态变更回调（供主壳抑制全局快捷键） */
    onDiscardModalOpenChange?: (open: boolean) => void;
    /** 可选剪贴板写入器（用于测试注入，缺省走系统剪贴板） */
    writeClipboardText?: ClipboardTextWriter;
  }

  let {
    repoId = null,
    selectionGeneration = undefined,
    files,
    allowedActions = undefined,
    isBusy = false,
    needsRecovery = false,
    recoveryReason = null,
    refreshSuccessGeneration = 0,
    refreshAttemptGeneration = 0,
    onRecoveryBlockChange,
    externalModalOpen = false,
    worktreePath = null,
    stateVersion = 1,
    indexVersion = 1,
    resolveTargetKind = undefined,
    pendingEditorPath = null,
    viewMode = undefined,
    defaultViewMode = 'tree',
    selectedPath = undefined,
    defaultSelectedPath = null,
    initialCollapsedDirs = [],
    lastError = null,
    estimatedRowHeight = 28,
    focus = focusStore,
    onSelectFile,
    onViewModeChange,
    onStagePaths,
    onUnstagePaths,
    onStageAll,
    onUnstageAll,
    onOpenInEditor,
    onPrepareDiscardFiles,
    onDiscardFiles,
    onAppendGitignore,
    onSnapshotApplied,
    onRequestRefresh,
    onFileMenuFeedback,
    onDiscardModalOpenChange,
    writeClipboardText,
  }: FileListProps = $props();

  let localViewMode = $state<FileListViewMode | undefined>(undefined);
  let localSelectedPath = $state<string | null | undefined>(undefined);
  let focusedRowId = $state<string | null>(null);
  let toggledCollapsedDirs = $state<Record<string, boolean>>({});
  let listElement = $state<HTMLDivElement | null>(null);
  let rootElement = $state<HTMLElement | null>(null);
  interface InFlightFileMenuOp {
    readonly token: number;
    readonly repoId: string;
    readonly sessionKey: string;
    readonly kind:
      | 'stage'
      | 'unstage'
      | 'prepare_discard'
      | 'execute_discard'
      | 'ignore'
      | 'editor';
    readonly targetPath?: string;
  }

  // 非响应式组件存活标记、单调异步操作令牌与当前活动菜单/确认框令牌：
  // 卸载、关闭或切换目标时第一时间置空活动令牌，阻断旧监听器向新目标错派（R2-P1-02 / R3-P1-01）
  let componentAlive = true;
  let asyncMenuTokenSeq = 0;
  const liveAsyncMenuTokens = new Set<number>();
  let fileDiscardConfirmTokenSeq = 0;
  let activeFileMenuToken: string | null = null;
  let activeDiscardConfirmToken: string | null = null;
  let lastNotifiedDiscardModalOpen: boolean | null = null;

  /** 去重同步上报 FileDiscardDialog 打开态，避免 Svelte $effect 微任务延迟导致同步操作窗口漏判（R5-P1-04） */
  function notifyDiscardModalOpenChange(open: boolean): void {
    if (lastNotifiedDiscardModalOpen === open) {
      return;
    }
    lastNotifiedDiscardModalOpen = open;
    untrack(() => onDiscardModalOpenChange)?.(open);
  }

  onDestroy(() => {
    componentAlive = false;
    activeFileMenuToken = null;
    activeDiscardConfirmToken = null;
    liveAsyncMenuTokens.clear();
    if (lastNotifiedDiscardModalOpen === true) {
      notifyDiscardModalOpenChange(false);
    }
  });

  function acquireAsyncMenuToken(): number {
    asyncMenuTokenSeq += 1;
    const token = asyncMenuTokenSeq;
    liveAsyncMenuTokens.add(token);
    return token;
  }

  function releaseAsyncMenuToken(token: number): void {
    liveAsyncMenuTokens.delete(token);
  }

  function isAsyncMenuTokenAlive(token: number): boolean {
    return componentAlive && liveAsyncMenuTokens.has(token);
  }

  let fileContextMenu = $state<FileContextMenuState | null>(null);
  let fileMenuSessionSeq = $state<number>(0);
  let lastFocusedMenuSessionSeq = 0;
  let fileMenuElement = $state<HTMLDivElement | null>(null);
  let pendingDiscardConfirm = $state<PendingFileDiscardConfirm | null>(null);
  let inFlightFileMenuOps = $state<readonly InFlightFileMenuOp[]>([]);
  let nextFileMenuOpToken = 0;
  let fileMenuRepoSessionGen = $state<number>(1);
  let observedMenuRepoId: string | null | undefined = undefined;
  let observedMenuExternalGen: number | undefined = undefined;
  let localRecoveryBlockedBySession = $state<
    Record<
      string,
      {
        readonly repoId: string;
        readonly selectionGeneration: number | undefined;
        readonly reason: string;
        readonly blockedStateVersion: number;
        readonly blockedRefreshGeneration: number;
        readonly lockSeq: number | undefined;
      }
    >
  >({});
  let fileMenuFeedback = $state<FileMenuFeedback | null>(null);
  let editorState = $state<ConflictEditorLaunchState>({
    pendingPath: null,
    error: null,
    lastFailedPath: null,
  });

  let actionState = $state<FileListActionState>({
    generation: 1,
    repoId: null,
    pendingPaths: [],
    pendingBulkAction: null,
    lastActionError: null,
    optimisticCheckboxMutated: false,
  });

  const actionCoordinator = createFileListActionCoordinator((nextState) => {
    actionState = nextState;
  });

  const activeViewMode = $derived<FileListViewMode>(
    viewMode ?? localViewMode ?? defaultViewMode,
  );
  const hasActiveRepo = $derived<boolean>(
    repoId !== null && repoId.trim().length > 0,
  );

  const collapsedDirSet = $derived<ReadonlySet<string>>(
    buildCollapsedDirSet(initialCollapsedDirs, toggledCollapsedDirs),
  );
  const visibleRows = $derived<FileListVisibleRow[]>(
    flattenVisibleFileItems(files, activeViewMode, collapsedDirSet),
  );
  const pendingPathSet = $derived<ReadonlySet<string>>(
    new Set(actionState.pendingPaths),
  );
  const effectiveSelectedPath = $derived<string | null>(
    resolveEffectiveSelectedPath(
      files,
      selectedPath,
      localSelectedPath,
      defaultSelectedPath,
    ),
  );
  const effectiveFocusedRowId = $derived<string | null>(
    resolveEffectiveFocusedRowId(visibleRows, focusedRowId, effectiveSelectedPath),
  );

  // 切仓（含 A→B→A）或外部 selectionGeneration 变化时在渲染前同步递增会话代次，彻底隔离跨仓异步菜单结果（P1-W2B-05）
  $effect.pre(() => {
    const repoIdNow = repoId;
    const extGenNow = selectionGeneration;
    untrack(() => {
      if (observedMenuRepoId === undefined) {
        observedMenuRepoId = repoIdNow;
        observedMenuExternalGen = extGenNow;
        return;
      }
      if (
        observedMenuRepoId !== repoIdNow ||
        observedMenuExternalGen !== extGenNow
      ) {
        observedMenuRepoId = repoIdNow;
        observedMenuExternalGen = extGenNow;
        fileMenuRepoSessionGen += 1;
        activeFileMenuToken = null;
        activeDiscardConfirmToken = null;
        liveAsyncMenuTokens.clear();
      }
    });
  });

  const currentMenuSessionKey = $derived<string>(
    `${repoId ?? ''}|${selectionGeneration ?? 0}|${fileMenuRepoSessionGen}`,
  );

  const hasCurrentSessionMenuOpInFlight = $derived<boolean>(
    inFlightFileMenuOps.some(
      (op) =>
        op.sessionKey === currentMenuSessionKey &&
        op.repoId === (repoId ?? '') &&
        op.kind !== 'editor',
    ),
  );

  const isDiscardConfirmSubmitting = $derived<boolean>(
    inFlightFileMenuOps.some(
      (op) =>
        op.sessionKey === currentMenuSessionKey &&
        op.repoId === (repoId ?? '') &&
        op.kind === 'execute_discard',
    ),
  );

  const currentSessionMenuEditorPath = $derived<string | null>(
    inFlightFileMenuOps.find(
      (op) =>
        op.sessionKey === currentMenuSessionKey &&
        op.repoId === (repoId ?? '') &&
        op.kind === 'editor',
    )?.targetPath ?? null,
  );

  const localRecoveryBlockedEntry = $derived<
    {
      readonly repoId: string;
      readonly selectionGeneration: number | undefined;
      readonly reason: string;
      readonly blockedStateVersion: number;
      readonly blockedRefreshGeneration: number;
      readonly lockSeq: number | undefined;
    } | null
  >(localRecoveryBlockedBySession[currentMenuSessionKey] ?? null);

  const effectiveNeedsRecovery = $derived<boolean>(
    needsRecovery || localRecoveryBlockedEntry !== null,
  );

  const effectiveRecoveryReason = $derived<string | null>(
    recoveryReason ?? localRecoveryBlockedEntry?.reason ?? null,
  );

  const effectivePendingEditorPath = $derived<string | null>(
    pendingEditorPath ?? editorState.pendingPath ?? currentSessionMenuEditorPath,
  );
  const isEditorOpening = $derived<boolean>(effectivePendingEditorPath !== null);

  const stageablePaths = $derived<string[]>(getStageablePaths(files));
  const unstageablePaths = $derived<string[]>(getUnstageablePaths(files));
  const effectiveBusy = $derived<boolean>(
    isBusy ||
      focus.isBusy ||
      hasCurrentSessionMenuOpInFlight ||
      pendingDiscardConfirm !== null ||
      externalModalOpen,
  );
  const isActionBusy = $derived<boolean>(
    effectiveBusy ||
      effectiveNeedsRecovery ||
      actionState.pendingBulkAction !== null ||
      actionState.pendingPaths.length > 0,
  );
  const activeFileMenuModel = $derived<FileContextMenuModel | null>(
    fileContextMenu === null
      ? null
      : buildFileContextMenuModel({
          entry: fileContextMenu.entry,
          hasActiveRepo,
          isBusy: effectiveBusy,
          isPending: isPathInFlight(fileContextMenu.entry.repoPath),
          allowedActions,
          worktreePath,
          hasStageHandler: Boolean(onStagePaths),
          hasUnstageHandler: Boolean(onUnstagePaths),
          hasDiscardHandler: hasActiveRepo,
          hasIgnoreHandler: hasActiveRepo,
          hasOpenInEditorHandler: hasActiveRepo,
          targetKind: resolveTargetKind?.(fileContextMenu.entry),
          siblingEntries: files,
          isEditorOpening,
          pendingEditorPath: effectivePendingEditorPath,
          needsRecovery: effectiveNeedsRecovery,
          recoveryReason: effectiveRecoveryReason,
        }),
  );
  const activeFileMenuPositionStyle = $derived<string | undefined>(
    fileContextMenu === null || activeFileMenuModel === null
      ? undefined
      : computeFileMenuPositionStyle(fileContextMenu, {
          items: activeFileMenuModel.items,
          hasTrackedIgnoreNotice:
            (activeFileMenuModel.ignoreEvaluation.trackedNotice ??
              activeFileMenuModel.ignoreEvaluation.targetKindNotice) !== null,
        }),
  );
  const bulkActions = $derived<FileListBulkActionsViewModel>(
    evaluateBulkActionsViewModel({
      hasActiveRepo,
      isActionBusy,
      stageableCount: stageablePaths.length,
      unstageableCount: unstageablePaths.length,
      allowedActions,
      hasStageAllHandler: Boolean(onStageAll),
      hasUnstageAllHandler: Boolean(onUnstageAll),
    }),
  );

  const effectiveError = $derived<CommandError | null>(
    actionState.lastActionError ?? editorState.error ?? lastError,
  );
  const canRetryEditorError = $derived<boolean>(
    actionState.lastActionError === null &&
      editorState.error !== null &&
      editorState.error.retryable &&
      editorState.lastFailedPath !== null &&
      hasActiveRepo &&
      !effectiveBusy &&
      !isEditorOpening &&
      Boolean(onOpenInEditor) &&
      files.some(
        (file) =>
          file.repoPath === editorState.lastFailedPath &&
          isConflictedEntry(file),
      ),
  );
  const summaryCounts = $derived<FileListSummaryCounts>(
    computeFileListSummaryCounts(files),
  );

  function isRowPending(repoPath: string): boolean {
    return actionState.pendingBulkAction !== null || pendingPathSet.has(repoPath);
  }

  function isPathInFlight(repoPath: string): boolean {
    return (
      isRowPending(repoPath) ||
      focus.isActionInFlight('working_copy.toggle_stage_selected', repoPath)
    );
  }

  function getRowToggleEligibility(
    entry: FileStatusEntry,
    requireSelected: boolean,
  ): FileStageToggleEligibility {
    const intent = resolveSpaceToggleAction(entry);
    const hasHandler =
      intent === 'stage' ? Boolean(onStagePaths) : Boolean(onUnstagePaths);
    return evaluateFileStageToggleEligibility({
      entry,
      hasRepo: hasActiveRepo,
      allowedActions,
      isBusy: effectiveBusy,
      isPending: isPathInFlight(entry.repoPath),
      hasHandler,
      requireSelected,
      selectedPath: effectiveSelectedPath,
    });
  }

  // 使用纯 $derived 构建文件行渲染派生数据，彻底替代模板内已弃用的模板局部常量
  const renderedRows = $derived<RenderedFileListRow[]>(
    buildRenderedFileListRows({
      visibleRows,
      hasActiveRepo,
      allowedActions,
      isBusy: effectiveBusy,
      effectiveSelectedPath,
      hasStageHandler: Boolean(onStagePaths),
      hasUnstageHandler: Boolean(onUnstagePaths),
      isPathInFlight,
    }),
  );

  const snapshotTracker = createFileListSnapshotTracker();
  const editorLauncher = createConflictEditorLauncher((nextState) => {
    editorState = nextState;
  });

  // 同步当前文件选中路径到三栏焦点 Store
  $effect(() => {
    const nextPaths = effectiveSelectedPath !== null ? [effectiveSelectedPath] : [];
    focus.setSelectedFilePaths(nextPaths);
  });

  // 跨仓切换递增代际并重置异步状态，同仓快照刷新时保持选中路径（或平稳落至相邻项）并恢复滚动锚点
  $effect(() => {
    const currentRepoId = repoId;
    const currentFiles = files;

    const outcome = snapshotTracker.processUpdate({
      repoId: currentRepoId,
      files: currentFiles,
      getEffectiveSelectedPath: () => untrack(() => effectiveSelectedPath),
      getListElement: () => untrack(() => listElement),
      getVisibleRows: () => untrack(() => visibleRows),
      getEstimatedRowHeight: () => untrack(() => estimatedRowHeight),
    });

    if (outcome.kind === 'initialized') {
      actionCoordinator.setRepoId(currentRepoId);
      return;
    }

    if (outcome.kind === 'repo_switched') {
      localSelectedPath = null;
      focusedRowId = null;
      toggledCollapsedDirs = {};
      clearFileContextMenuState();
      clearPendingDiscardConfirmState();
      fileMenuFeedback = null;
      editorLauncher.reset();
      actionCoordinator.setRepoId(currentRepoId);
      return;
    }

    // 同仓快照刷新时同步右键菜单条目：目标文件消失立即关闭，状态指纹或版本漂移则签发新令牌使旧监听器作废（R3-P1-01）
    const currentMenu = untrack(() => fileContextMenu);
    if (currentMenu !== null) {
      const matched = currentFiles.find(
        (item) => item.repoPath === currentMenu.entry.repoPath,
      );
      if (!matched) {
        clearFileContextMenuState();
      } else {
        const nextFingerprint = buildFileEntryDiscardFingerprint(matched);
        const curSv = untrack(() => stateVersion);
        const curIv = untrack(() => indexVersion);
        const curSessionKey = untrack(() => currentMenuSessionKey);
        if (
          matched !== currentMenu.entry ||
          currentMenu.entryFingerprint !== nextFingerprint ||
          currentMenu.stateVersion !== curSv ||
          currentMenu.indexVersion !== curIv ||
          currentMenu.sessionKey !== curSessionKey
        ) {
          fileMenuSessionSeq += 1;
          const nextMenuToken = `file-menu-${fileMenuSessionSeq}`;
          activeFileMenuToken = nextMenuToken;
          fileContextMenu = Object.freeze({
            ...currentMenu,
            menuToken: nextMenuToken,
            repoId: currentRepoId,
            sessionKey: curSessionKey,
            stateVersion: curSv,
            indexVersion: curIv,
            entryFingerprint: nextFingerprint,
            entry: matched,
          });
        }
      }
    }

    const isUncontrolled = untrack(() => selectedPath === undefined);
    if (isUncontrolled && outcome.selectionChanged) {
      localSelectedPath = outcome.nextSelectedPath;
    }
    if (outcome.selectionChanged) {
      const selectHandler = untrack(() => onSelectFile);
      selectHandler?.(outcome.nextSelectedEntry);
    }

    // 同仓快照刷新后若目标冲突文件已不存在（冲突消除或合并中止），自动清理过期的外部编辑器错误与重试目标
    const failedEditorPath = untrack(() => editorState.lastFailedPath);
    const hasEditorError = untrack(() => editorState.error !== null);
    if (
      hasEditorError &&
      failedEditorPath !== null &&
      !currentFiles.some(
        (file) =>
          file.repoPath === failedEditorPath && isConflictedEntry(file),
      )
    ) {
      editorLauncher.clearError();
    }
  });

  // 打开 Discard 确认框后，若快照版本推进、切仓、代次变化或目标文件消失/状态变更，立即关闭并作废旧准备凭据（P1-W2B-02）
  $effect(() => {
    const curRepoId = repoId;
    const curSessionKey = currentMenuSessionKey;
    const curSv = stateVersion;
    const curIv = indexVersion;
    const curFiles = files;
    const pending = untrack(() => pendingDiscardConfirm);
    const submittingNow = untrack(() => isDiscardConfirmSubmitting);
    if (pending === null || submittingNow) {
      return;
    }
    const switchedSession =
      curRepoId !== pending.repoId ||
      (pending.sessionKey !== undefined && pending.sessionKey !== curSessionKey);
    if (switchedSession) {
      clearPendingDiscardConfirmState();
      return;
    }
    const consistency = validatePendingDiscardBeforeConfirm({
      pending,
      currentRepoId: curRepoId,
      currentSessionKey: curSessionKey,
      currentStateVersion: curSv,
      currentIndexVersion: curIv,
      currentFiles: curFiles,
    });
    if (!consistency.ok) {
      clearPendingDiscardConfirmState();
      publishFileMenuFeedbackForSession(
        curRepoId,
        curSessionKey,
        {
          level: 'warning',
          title: '文件状态或仓库版本已变化（已关闭旧确认框）',
          message: consistency.reason,
          nextStep: '已作废旧确认凭据，请核对最新文件列表后重新右键确认。',
          needsRefresh: false,
          needsRecovery: false,
          outcomeKind: 'rejected',
          errorCode: 'StaleState',
        },
        selectionGeneration ?? null,
      );
    }
  });

  // 同会话有效恢复刷新成功时解除本地恢复阻断（接主壳模式仅认 refreshSuccessGeneration 推进，严禁仅凭裸快照升版解锁，R2-P1-06 / R4-P1-02 / R9-P1-01）
  $effect(() => {
    const curSessionKey = currentMenuSessionKey;
    const curSv = stateVersion;
    const curRefreshGen = refreshSuccessGeneration;
    const curRefreshAttemptGen = refreshAttemptGeneration;
    const opInFlight = hasCurrentSessionMenuOpInFlight;
    const hasHostRecoveryCallback = onRecoveryBlockChange !== undefined;
    const blocked = untrack(() => localRecoveryBlockedBySession[curSessionKey]);
    if (
      blocked !== undefined &&
      !needsRecovery &&
      (curRefreshGen > blocked.blockedRefreshGeneration ||
        (!hasHostRecoveryCallback && curSv > blocked.blockedStateVersion)) &&
      !opInFlight
    ) {
      clearLocalMenuRecoveryBlock(
        curSessionKey,
        blocked.lockSeq,
        curRefreshGen,
        curRefreshAttemptGen,
      );
    }
  });

  // 置于快照刷新 $effect 之后：待快照刷新消费完旧选中路径后，再记录最新有效选中路径
  $effect(() => {
    snapshotTracker.syncKnownSelectedPath(effectiveSelectedPath);
  });

  // 每次打开新的文件右键菜单会话时聚焦首个可用项（全部禁用时聚焦菜单容器）
  $effect(() => {
    const el = fileMenuElement;
    const session = fileMenuSessionSeq;
    const isOpen = fileContextMenu !== null;
    if (!isOpen || el === null || session === lastFocusedMenuSessionSeq) {
      return;
    }
    lastFocusedMenuSessionSeq = session;
    const items = untrack(() => activeFileMenuModel?.items ?? []);
    const firstEnabled = items.find((item) => !item.disabled);
    const targetEl: unknown = firstEnabled
      ? el.querySelector(`[data-action="${firstEnabled.id}"]`)
      : el;
    const focusTarget = targetEl ?? el;
    if (
      focusTarget !== null &&
      typeof focusTarget === 'object' &&
      typeof Reflect.get(focusTarget, 'focus') === 'function'
    ) {
      (Reflect.get(focusTarget, 'focus') as () => void).call(focusTarget);
    }
  });

  // 菜单打开期间绑定窗口级 Escape、外部点击、外部右键、滚动与窗口失焦关闭监听（按当次菜单令牌绑定，防旧监听误关新菜单）
  $effect(() => {
    const activeMenuToken = fileContextMenu?.menuToken ?? null;
    if (fileContextMenu === null || activeMenuToken === null) {
      return;
    }
    return attachFileMenuDismissListeners({
      getMenuElement: () => fileMenuElement,
      onClose: (restoreFocus) =>
        closeFileContextMenu(restoreFocus, activeMenuToken),
    });
  });

  // 通知宿主 Discard 二次确认弹框开关状态（抑制底层全局快捷键；配合同步上报做到零微任务延迟，R5-P1-04）
  $effect(() => {
    const isOpen = pendingDiscardConfirm !== null;
    notifyDiscardModalOpenChange(isOpen);
    return () => {
      if (isOpen) {
        notifyDiscardModalOpenChange(false);
      }
    };
  });

  // 注册中栏 file_list 真实 DOM 聚焦目标到三栏焦点链
  $effect(() => {
    const targetFocusStore = focus;
    const currentList = listElement;
    if (!currentList) {
      return;
    }
    const paneTarget: FocusablePaneTarget = {
      focus: () => {
        focusActiveRow();
      },
    };
    return targetFocusStore.registerPaneTarget('file_list', paneTarget);
  });

  function focusRowElement(rowId: string): void {
    focusedRowId = rowId;
    queryFileListRowElement(listElement, rowId)?.focus();
  }

  function focusActiveRow(): void {
    const targetId = effectiveFocusedRowId;
    if (targetId !== null) {
      focusRowElement(targetId);
      return;
    }
    listElement?.focus();
  }

  function handleListFocusIn(): void {
    focus.setScope('file_list', { isTextInputFocused: false });
  }

  function handleListScroll(): void {
    if (!listElement) {
      return;
    }
    snapshotTracker.recordScrollAnchor(
      visibleRows,
      listElement.scrollTop,
      estimatedRowHeight,
    );
  }

  function handleSwitchViewMode(nextMode: FileListViewMode): void {
    if (viewMode === undefined) {
      localViewMode = nextMode;
    }
    onViewModeChange?.(nextMode);
  }

  function setDirCollapsed(dirPath: string, collapsed: boolean): void {
    toggledCollapsedDirs = {
      ...toggledCollapsedDirs,
      [dirPath]: collapsed,
    };
  }

  function toggleDirCollapsed(dirPath: string): void {
    const currentlyCollapsed =
      collapsedDirSet.has(dirPath) || collapsedDirSet.has(`dir:${dirPath}`);
    setDirCollapsed(dirPath, !currentlyCollapsed);
  }

  function selectFileRow(row: FileListVisibleFileRow): void {
    focus.setScope('file_list', { isTextInputFocused: false });
    focusedRowId = row.id;
    if (selectedPath === undefined) {
      localSelectedPath = row.repoPath;
    }
    onSelectFile?.(row.entry);
  }

  function selectDirRow(row: FileListVisibleDirRow): void {
    focus.setScope('file_list', { isTextInputFocused: false });
    focusedRowId = row.id;
    toggleDirCollapsed(row.dirPath);
  }

  function ensureCoordinatorRepoSynced(): void {
    const currentRepoId = repoId ?? null;
    if (actionCoordinator.getRepoId() !== currentRepoId) {
      actionCoordinator.setRepoId(currentRepoId);
    }
  }

  /** 统一处理文件行、目录及全量暂存/取消暂存动作返回的结构化写后恢复错误（R2-P1-04） */
  async function handleStageCoordinatorRecoveryIfNeeded(params: {
    readonly intent: 'stage' | 'unstage';
    readonly targetLabel: string;
    readonly result: FileListActionResult;
    readonly capturedRepoId: string | null;
    readonly capturedSessionKey: string;
    readonly capturedSelectionGen: number | undefined;
    readonly asyncToken: number;
  }): Promise<void> {
    const {
      intent,
      targetLabel,
      result,
      capturedRepoId,
      capturedSessionKey,
      capturedSelectionGen,
      asyncToken,
    } = params;
    if (
      result.ok ||
      result.skipped ||
      result.stale ||
      result.error === null ||
      !capturedRepoId
    ) {
      return;
    }
    if (
      !isAsyncMenuTokenAlive(asyncToken) ||
      !isSameMenuSession(capturedRepoId, capturedSessionKey)
    ) {
      return;
    }
    const recovery = extractFileMenuErrorRecoveryDetails(result.error);
    if (!recovery.needsRecovery) {
      return;
    }
    const feedback = formatStageOrUnstageErrorFeedback(
      intent,
      targetLabel,
      result.error,
    );
    const ownedLockSeq = setLocalMenuRecoveryBlock(
      capturedSessionKey,
      recovery.writeSucceeded || recovery.refreshFailed
        ? '上次暂存/取消暂存已完成，但写后重扫刷新失败，需完成刷新恢复后再继续写操作。'
        : '上次暂存/取消暂存后重扫失败，需完成刷新恢复后再继续写操作。',
    );
    publishFileMenuFeedbackForSession(
      capturedRepoId,
      capturedSessionKey,
      feedback,
      capturedSelectionGen ?? null,
    );
    if (feedback.needsRefresh) {
      await runVerifiedMenuRefresh({
        capturedRepoId,
        capturedSessionKey,
        capturedSelectionGen,
        baseFeedback: feedback,
        asyncToken,
        ownedLockSeq,
      });
    }
  }

  function triggerToggleFile(
    entry: FileStatusEntry,
    requireSelected = false,
  ): void {
    if (pendingDiscardConfirm !== null || effectiveNeedsRecovery) {
      return;
    }
    const eligibility = getRowToggleEligibility(entry, requireSelected);
    if (!eligibility.allowed) {
      return;
    }
    const capturedRepoId = repoId;
    const capturedSessionKey = currentMenuSessionKey;
    const capturedSelectionGen = selectionGeneration;
    const intent = resolveSpaceToggleAction(entry);
    const asyncToken = acquireAsyncMenuToken();
    // 发起暂存/取消暂存前清理旧外部编辑器错误，防止异源错误残留或遮蔽最新结果
    editorLauncher.clearError();
    ensureCoordinatorRepoSynced();
    void actionCoordinator
      .runStageToggle(
        entry,
        {
          onStagePaths,
          onUnstagePaths,
        },
        {
          repoId,
          hasRepo: hasActiveRepo,
          allowedActions,
          isBusy: effectiveBusy,
          requireSelected,
          selectedPath: effectiveSelectedPath,
        },
      )
      .then((res) =>
        handleStageCoordinatorRecoveryIfNeeded({
          intent,
          targetLabel: entry.displayPath,
          result: res,
          capturedRepoId,
          capturedSessionKey,
          capturedSelectionGen,
          asyncToken,
        }),
      )
      .finally(() => {
        releaseAsyncMenuToken(asyncToken);
      });
  }

  function triggerToggleDirectory(row: FileListVisibleDirRow): void {
    if (pendingDiscardConfirm !== null || effectiveNeedsRecovery) {
      return;
    }
    const capturedRepoId = repoId;
    const capturedSessionKey = currentMenuSessionKey;
    const capturedSelectionGen = selectionGeneration;
    const intent = resolveDirectoryToggleIntent(row.checkboxState);
    const asyncToken = acquireAsyncMenuToken();
    // 发起目录暂存/取消暂存前清理旧外部编辑器错误，确保最新操作结果可见
    editorLauncher.clearError();
    ensureCoordinatorRepoSynced();
    void actionCoordinator
      .runDirectoryStageToggle(
        row,
        {
          onStagePaths,
          onUnstagePaths,
        },
        {
          repoId,
          hasRepo: hasActiveRepo,
          allowedActions,
          isBusy: effectiveBusy,
        },
      )
      .then((res) =>
        handleStageCoordinatorRecoveryIfNeeded({
          intent,
          targetLabel: row.dirPath,
          result: res,
          capturedRepoId,
          capturedSessionKey,
          capturedSelectionGen,
          asyncToken,
        }),
      )
      .finally(() => {
        releaseAsyncMenuToken(asyncToken);
      });
  }

  function handleStageAllClick(): void {
    if (pendingDiscardConfirm !== null || effectiveNeedsRecovery || !bulkActions.canStageAll) {
      return;
    }
    const capturedRepoId = repoId;
    const capturedSessionKey = currentMenuSessionKey;
    const capturedSelectionGen = selectionGeneration;
    const asyncToken = acquireAsyncMenuToken();
    editorLauncher.clearError();
    ensureCoordinatorRepoSynced();
    void actionCoordinator
      .runStageAll(files, allowedActions, onStageAll, {
        repoId,
        hasRepo: hasActiveRepo,
        isBusy: effectiveBusy,
      })
      .then((res) =>
        handleStageCoordinatorRecoveryIfNeeded({
          intent: 'stage',
          targetLabel: '全部未暂存文件',
          result: res,
          capturedRepoId,
          capturedSessionKey,
          capturedSelectionGen,
          asyncToken,
        }),
      )
      .finally(() => {
        releaseAsyncMenuToken(asyncToken);
      });
  }

  function handleUnstageAllClick(): void {
    if (pendingDiscardConfirm !== null || effectiveNeedsRecovery || !bulkActions.canUnstageAll) {
      return;
    }
    const capturedRepoId = repoId;
    const capturedSessionKey = currentMenuSessionKey;
    const capturedSelectionGen = selectionGeneration;
    const asyncToken = acquireAsyncMenuToken();
    editorLauncher.clearError();
    ensureCoordinatorRepoSynced();
    void actionCoordinator
      .runUnstageAll(files, allowedActions, onUnstageAll, {
        repoId,
        hasRepo: hasActiveRepo,
        isBusy: effectiveBusy,
      })
      .then((res) =>
        handleStageCoordinatorRecoveryIfNeeded({
          intent: 'unstage',
          targetLabel: '全部已暂存文件',
          result: res,
          capturedRepoId,
          capturedSessionKey,
          capturedSelectionGen,
          asyncToken,
        }),
      )
      .finally(() => {
        releaseAsyncMenuToken(asyncToken);
      });
  }

  function handleOpenConflictInEditor(repoPath: string): void {
    if (
      pendingDiscardConfirm !== null ||
      !hasActiveRepo ||
      effectiveBusy ||
      isEditorOpening ||
      !onOpenInEditor
    ) {
      return;
    }
    // 发起外部编辑器打开前清理旧暂存/取消暂存错误，避免旧暂存错误吞没后续外部编辑器失败提示与重试入口
    actionCoordinator.clearError();
    void editorLauncher.open(repoPath, {
      repoId,
      hasActiveRepo,
      isBusy: effectiveBusy || isEditorOpening,
      handler: onOpenInEditor,
      getCurrentRepoId: () => repoId,
    });
  }

  function handleRetryEditorError(): void {
    const targetPath = editorState.lastFailedPath;
    if (!canRetryEditorError || targetPath === null) {
      return;
    }
    handleOpenConflictInEditor(targetPath);
  }

  function handleDismissError(): void {
    editorLauncher.clearError();
    actionCoordinator.clearError();
    fileMenuFeedback = null;
  }

  function isSameMenuSession(
    capturedRepoId: string | null,
    capturedSessionKey: string,
  ): boolean {
    // 卸载后严禁读取任何 $derived，第一时间静默拦截（R2-P1-02）
    if (!componentAlive) {
      return false;
    }
    return (
      repoId === capturedRepoId && currentMenuSessionKey === capturedSessionKey
    );
  }

  function beginMenuOp(
    capturedRepoId: string,
    capturedSessionKey: string,
    kind: InFlightFileMenuOp['kind'],
    targetPath?: string,
  ): number {
    nextFileMenuOpToken += 1;
    const token = nextFileMenuOpToken;
    inFlightFileMenuOps = [
      ...inFlightFileMenuOps,
      {
        token,
        repoId: capturedRepoId,
        sessionKey: capturedSessionKey,
        kind,
        targetPath,
      },
    ];
    return token;
  }

  function finishMenuOp(token: number): void {
    if (!componentAlive) {
      return;
    }
    inFlightFileMenuOps = inFlightFileMenuOps.filter(
      (item) => item.token !== token,
    );
  }

  function setLocalMenuRecoveryBlock(
    sessionKey: string,
    reason: string,
    blockedStateVersion = stateVersion,
    targetRepoId = repoId ?? '',
    targetSelectionGeneration = selectionGeneration,
  ): number | undefined {
    const blockedRefreshGeneration = refreshSuccessGeneration;
    let assignedLockSeq: number | undefined = undefined;
    if (targetRepoId.length > 0) {
      const result = onRecoveryBlockChange?.({
        repoId: targetRepoId,
        selectionGeneration: targetSelectionGeneration,
        blocked: true,
        reason,
      });
      if (typeof result === 'number' && result > 0) {
        assignedLockSeq = result;
      }
    }
    localRecoveryBlockedBySession = {
      ...localRecoveryBlockedBySession,
      [sessionKey]: {
        repoId: targetRepoId,
        selectionGeneration: targetSelectionGeneration,
        reason,
        blockedStateVersion,
        blockedRefreshGeneration,
        lockSeq: assignedLockSeq,
      },
    };
    return assignedLockSeq;
  }

  function clearLocalMenuRecoveryBlock(
    sessionKey: string,
    expectedLockSeq?: number,
    confirmedRefreshSeq?: number,
    confirmedRefreshAttemptSeq?: number,
  ): void {
    const existing = localRecoveryBlockedBySession[sessionKey];
    if (existing === undefined) {
      return;
    }
    if (
      expectedLockSeq !== undefined &&
      existing.lockSeq !== expectedLockSeq
    ) {
      return;
    }
    const next = { ...localRecoveryBlockedBySession };
    delete next[sessionKey];
    localRecoveryBlockedBySession = next;
    onRecoveryBlockChange?.({
      repoId: existing.repoId,
      selectionGeneration: existing.selectionGeneration,
      blocked: false,
      reason: null,
      lockSeq: existing.lockSeq,
      confirmedRefreshSeq,
      confirmedRefreshAttemptSeq,
    });
  }

  function publishFileMenuFeedbackForSession(
    capturedRepoId: string | null,
    capturedSessionKey: string,
    feedback: FileMenuFeedback,
    capturedSelectionGen?: number | null,
  ): void {
    if (!componentAlive || !isSameMenuSession(capturedRepoId, capturedSessionKey)) {
      return;
    }
    const scoped: FileMenuFeedback = {
      ...feedback,
      repoId: capturedRepoId,
      selectionGeneration:
        capturedSelectionGen !== undefined
          ? capturedSelectionGen
          : (selectionGeneration ?? null),
    };
    fileMenuFeedback = scoped;
    onFileMenuFeedback?.(scoped);
  }

  /**
   * 为文件菜单过期、部分失败或写后重扫失败执行补偿刷新，并返回可核实结果（P1-W2B-05 / P1-W2B-07 / R2-P1-02）：
   * - 刷新前先核验组件存活、令牌与会话代次，绝不把新仓当成旧仓刷新；
   * - 绝不吞掉补偿刷新失败，失败时保留本地恢复阻断并明确提示用户手动刷新核对。
   */
  async function runVerifiedMenuRefresh(params: {
    readonly capturedRepoId: string;
    readonly capturedSessionKey: string;
    readonly capturedSelectionGen: number | undefined;
    readonly baseFeedback: FileMenuFeedback;
    readonly asyncToken?: number;
    readonly ownedLockSeq?: number;
  }): Promise<void> {
    const {
      capturedRepoId,
      capturedSessionKey,
      capturedSelectionGen,
      baseFeedback,
      ownedLockSeq,
    } = params;
    const ownedToken =
      params.asyncToken === undefined ? acquireAsyncMenuToken() : null;
    const effectiveToken = params.asyncToken ?? ownedToken!;
    try {
      if (
        !isAsyncMenuTokenAlive(effectiveToken) ||
        !isSameMenuSession(capturedRepoId, capturedSessionKey)
      ) {
        return;
      }
      if (!onRequestRefresh) {
        return;
      }

      const initialRefreshAttemptGen = refreshAttemptGeneration;
      let refreshOk = true;
      let refreshSuperseded = false;
      let refreshErrorMsg: string | null = null;
      try {
        const res = await onRequestRefresh({
          repoId: capturedRepoId,
          selectionGeneration: capturedSelectionGen,
        });
        if (!isAsyncMenuTokenAlive(effectiveToken)) {
          return;
        }
        if (res === false) {
          refreshOk = false;
          refreshErrorMsg = '仓库快照补偿刷新未完成';
        } else if (
          res !== null &&
          res !== undefined &&
          typeof res === 'object' &&
          res.ok === false
        ) {
          refreshOk = false;
          refreshSuperseded = res.superseded === true;
          refreshErrorMsg =
            typeof res.error === 'string'
              ? res.error
              : res.error && typeof res.error.message === 'string'
                ? res.error.message
                : '仓库快照补偿刷新失败';
        }
      } catch (err) {
        if (!isAsyncMenuTokenAlive(effectiveToken)) {
          return;
        }
        refreshOk = false;
        refreshErrorMsg =
          err !== null && typeof err === 'object' && 'message' in err
            ? String(Reflect.get(err, 'message'))
            : err instanceof Error
              ? err.message
              : String(err);
      }

      if (
        !isAsyncMenuTokenAlive(effectiveToken) ||
        !isSameMenuSession(capturedRepoId, capturedSessionKey)
      ) {
        return;
      }

      const supersededByAttempt =
        refreshAttemptGeneration > initialRefreshAttemptGen;
      if (refreshSuperseded || supersededByAttempt) {
        // R9-P1-01：补偿期间已发起更新的手动刷新尝试，过期自动补偿绝不得解除本地或主壳恢复锁，
        // 也绝不得再次建锁递增 lockSeq（避免误伤在途手动刷新）；若更新手动刷新已成功解除主壳锁则仅同步清理过期本地条目。
        const existingLocalBlock =
          localRecoveryBlockedBySession[capturedSessionKey];
        if (
          existingLocalBlock !== undefined &&
          !needsRecovery &&
          refreshSuccessGeneration > existingLocalBlock.blockedRefreshGeneration
        ) {
          const next = { ...localRecoveryBlockedBySession };
          delete next[capturedSessionKey];
          localRecoveryBlockedBySession = next;
        }
        return;
      }

      if (refreshOk) {
        if (ownedLockSeq !== undefined) {
          clearLocalMenuRecoveryBlock(
            capturedSessionKey,
            ownedLockSeq,
            refreshSuccessGeneration,
            initialRefreshAttemptGen,
          );
        } else if (
          localRecoveryBlockedBySession[capturedSessionKey] !== undefined &&
          localRecoveryBlockedBySession[capturedSessionKey].lockSeq === undefined
        ) {
          clearLocalMenuRecoveryBlock(
            capturedSessionKey,
            undefined,
            refreshSuccessGeneration,
            initialRefreshAttemptGen,
          );
        }
        const hostStillRecovering = needsRecovery;
        publishFileMenuFeedbackForSession(
          capturedRepoId,
          capturedSessionKey,
          {
            ...baseFeedback,
            needsRecovery: hostStillRecovering,
            message: hostStillRecovering
              ? `${baseFeedback.message} 已完成仓库快照刷新，但仓库仍存在待确认恢复项（如 Diff 校验），核对完成前继续暂停写操作。`
              : `${baseFeedback.message} 已完成仓库状态刷新，请核对最新文件列表。`,
          },
          capturedSelectionGen ?? null,
        );
        return;
      }

      setLocalMenuRecoveryBlock(
        capturedSessionKey,
        '自动补偿刷新失败，请先手动点击刷新核对仓库状态后再继续写操作。',
      );
      const suffix =
        refreshErrorMsg !== null && refreshErrorMsg.trim().length > 0
          ? `（${refreshErrorMsg.trim()}）`
          : '';
      publishFileMenuFeedbackForSession(
        capturedRepoId,
        capturedSessionKey,
        {
          ...baseFeedback,
          level: 'error',
          title: `${baseFeedback.title}（自动刷新失败）`,
          message: `${baseFeedback.message} 自动补偿刷新失败${suffix}，当前文件列表可能已过时，请勿重复提交。`,
          nextStep: '请先手动点击 Refresh 刷新并核对仓库状态，恢复完成前已暂停后续写操作。',
          needsRecovery: true,
        },
        capturedSelectionGen ?? null,
      );
    } finally {
      if (ownedToken !== null) {
        releaseAsyncMenuToken(ownedToken);
      }
    }
  }

  function clearFileContextMenuState(): void {
    activeFileMenuToken = null;
    fileContextMenu = null;
  }

  function clearPendingDiscardConfirmState(): void {
    activeDiscardConfirmToken = null;
    pendingDiscardConfirm = null;
    notifyDiscardModalOpenChange(false);
  }

  function closeFileContextMenu(
    restoreFocus = false,
    expectedToken?: string,
  ): void {
    if (
      expectedToken !== undefined &&
      activeFileMenuToken !== expectedToken
    ) {
      return;
    }
    const prevTriggerId = fileContextMenu?.triggerRowId ?? null;
    if (fileContextMenu === null) {
      activeFileMenuToken = null;
      return;
    }
    clearFileContextMenuState();
    if (restoreFocus && prevTriggerId !== null) {
      restoreFocusToFileRow(rootElement, prevTriggerId);
    }
  }

  function handleOpenFileContextMenu(
    row: FileListVisibleFileRow,
    event: MouseEvent,
  ): void {
    // 确认框打开期间拦截背景右键菜单，避免背景再触发写操作（P2-W2B-02）
    if (pendingDiscardConfirm !== null) {
      return;
    }
    focus.setScope('file_list', { isTextInputFocused: false });
    focusedRowId = row.id;
    if (selectedPath === undefined) {
      localSelectedPath = row.repoPath;
    }
    onSelectFile?.(row.entry);
    fileMenuSessionSeq += 1;
    const menuToken = `file-menu-${fileMenuSessionSeq}`;
    activeFileMenuToken = menuToken;
    fileContextMenu = Object.freeze({
      menuToken,
      repoId,
      sessionKey: currentMenuSessionKey,
      stateVersion,
      indexVersion,
      entryFingerprint: buildFileEntryDiscardFingerprint(row.entry),
      entry: row.entry,
      triggerRowId: row.id,
      clientX: event.clientX,
      clientY: event.clientY,
    });
  }

  async function runMenuStageOrUnstage(
    entry: FileStatusEntry,
    intent: 'stage' | 'unstage',
  ): Promise<void> {
    const capturedRepoId = repoId;
    const capturedSessionKey = currentMenuSessionKey;
    const capturedSelectionGen = selectionGeneration;
    const targetPaths = resolveToggleTargetPaths(entry, intent);
    const handler = intent === 'stage' ? onStagePaths : onUnstagePaths;
    if (
      !capturedRepoId ||
      !hasActiveRepo ||
      !handler ||
      targetPaths.length === 0 ||
      hasCurrentSessionMenuOpInFlight ||
      pendingDiscardConfirm !== null ||
      effectiveNeedsRecovery
    ) {
      return;
    }
    const asyncToken = acquireAsyncMenuToken();
    const opToken = beginMenuOp(capturedRepoId, capturedSessionKey, intent);
    try {
      await handler([...targetPaths]);
    } catch (err) {
      if (
        !isAsyncMenuTokenAlive(asyncToken) ||
        !isSameMenuSession(capturedRepoId, capturedSessionKey)
      ) {
        return;
      }
      const normalized = normalizeCommandError(err);
      const feedback = formatStageOrUnstageErrorFeedback(
        intent,
        entry.displayPath,
        normalized,
      );
      let ownedLockSeq: number | undefined = undefined;
      if (feedback.needsRecovery) {
        ownedLockSeq = setLocalMenuRecoveryBlock(
          capturedSessionKey,
          feedback.outcomeKind === 'write_succeeded_refresh_failed'
            ? '上次暂存/取消暂存已完成，但写后重扫刷新失败，需完成刷新恢复后再继续写操作。'
            : '上次暂存/取消暂存后重扫失败，需完成刷新恢复后再继续写操作。',
        );
      }
      publishFileMenuFeedbackForSession(
        capturedRepoId,
        capturedSessionKey,
        feedback,
        capturedSelectionGen ?? null,
      );
      if (feedback.needsRefresh) {
        await runVerifiedMenuRefresh({
          capturedRepoId,
          capturedSessionKey,
          capturedSelectionGen,
          baseFeedback: feedback,
          asyncToken,
          ownedLockSeq,
        });
      }
    } finally {
      releaseAsyncMenuToken(asyncToken);
      finishMenuOp(opToken);
    }
  }

  async function handleStartDiscardFile(entry: FileStatusEntry): Promise<void> {
    const capturedRepoId = repoId;
    const capturedSessionKey = currentMenuSessionKey;
    const capturedSelectionGen = selectionGeneration;
    const capturedStateVersion = stateVersion;
    const capturedIndexVersion = indexVersion;
    const capturedEntries = [entry];
    if (
      !capturedRepoId ||
      hasCurrentSessionMenuOpInFlight ||
      pendingDiscardConfirm !== null ||
      effectiveNeedsRecovery
    ) {
      return;
    }
    const asyncToken = acquireAsyncMenuToken();
    const opToken = beginMenuOp(
      capturedRepoId,
      capturedSessionKey,
      'prepare_discard',
    );
    try {
      const prepared = await runPrepareDiscardStep({
        repoId: capturedRepoId,
        entries: capturedEntries,
        sessionKey: capturedSessionKey,
        capturedStateVersion,
        capturedIndexVersion,
        prepareExecutor: onPrepareDiscardFiles,
      });
      if (
        !isAsyncMenuTokenAlive(asyncToken) ||
        !isSameMenuSession(capturedRepoId, capturedSessionKey)
      ) {
        return;
      }
      if (!prepared.ok) {
        let ownedLockSeq: number | undefined = undefined;
        if (prepared.feedback.needsRecovery) {
          ownedLockSeq = setLocalMenuRecoveryBlock(
            capturedSessionKey,
            '准备丢弃确认失败且仓库需刷新恢复，请先完成刷新后再操作。',
          );
        }
        publishFileMenuFeedbackForSession(
          capturedRepoId,
          capturedSessionKey,
          prepared.feedback,
          capturedSelectionGen ?? null,
        );
        if (prepared.feedback.needsRefresh) {
          await runVerifiedMenuRefresh({
            capturedRepoId,
            capturedSessionKey,
            capturedSelectionGen,
            baseFeedback: prepared.feedback,
            asyncToken,
            ownedLockSeq,
          });
        }
        return;
      }

      // P1-W2B-02 节点 1：严格校验 Prepare 返回版本号与目标分类是否与点击时及当前界面快照完全一致
      const consistency = validatePreparedDiscardConsistency({
        repoId: capturedRepoId,
        capturedStateVersion,
        capturedIndexVersion,
        capturedEntries,
        currentStateVersion: stateVersion,
        currentIndexVersion: indexVersion,
        currentFiles: files,
        prepared: prepared.pending.prepared,
      });
      if (!consistency.ok) {
        clearPendingDiscardConfirmState();
        const driftFeedback: FileMenuFeedback = {
          level: 'warning',
          title: '仓库状态已变更，请重新确认丢弃',
          message: consistency.reason,
          nextStep: '需要刷新仓库快照后核对最新文件状态，再重新执行丢弃确认。',
          needsRefresh: true,
          needsRecovery: false,
          outcomeKind: 'rejected',
          errorCode: 'StaleState',
        };
        publishFileMenuFeedbackForSession(
          capturedRepoId,
          capturedSessionKey,
          driftFeedback,
          capturedSelectionGen ?? null,
        );
        await runVerifiedMenuRefresh({
          capturedRepoId,
          capturedSessionKey,
          capturedSelectionGen,
          baseFeedback: driftFeedback,
          asyncToken,
        });
        return;
      }

      fileDiscardConfirmTokenSeq += 1;
      const confirmToken = `file-discard-${fileDiscardConfirmTokenSeq}`;
      const frozenPending: PendingFileDiscardConfirm = Object.freeze({
        ...prepared.pending,
        confirmToken,
        paths: Object.freeze([...prepared.pending.paths]),
        entries: Object.freeze([...prepared.pending.entries]),
        entryFingerprints: Object.freeze({
          ...prepared.pending.entryFingerprints,
        }),
      });
      activeDiscardConfirmToken = confirmToken;
      pendingDiscardConfirm = frozenPending;
      notifyDiscardModalOpenChange(true);
    } finally {
      releaseAsyncMenuToken(asyncToken);
      finishMenuOp(opToken);
    }
  }

  function handleCancelDiscardDialog(expectedToken?: string): void {
    if (
      !componentAlive ||
      isDiscardConfirmSubmitting ||
      (expectedToken !== undefined &&
        activeDiscardConfirmToken !== expectedToken)
    ) {
      return;
    }
    clearPendingDiscardConfirmState();
  }

  async function handleConfirmDiscardDialog(
    expectedToken: string,
    expectedPending: PendingFileDiscardConfirm,
  ): Promise<void> {
    // 第一关（非响应式）：旧对话框确认监听器在关闭/取消/重开/切目标/卸载后必须静默拒绝且零写请求（R3-P1-01）
    if (
      !componentAlive ||
      activeDiscardConfirmToken === null ||
      expectedToken.length === 0 ||
      activeDiscardConfirmToken !== expectedToken
    ) {
      return;
    }
    const pending = pendingDiscardConfirm;
    if (
      pending === null ||
      !isSamePendingFileDiscardConfirm(expectedPending, pending) ||
      hasCurrentSessionMenuOpInFlight ||
      effectiveNeedsRecovery
    ) {
      return;
    }
    const capturedRepoId = expectedPending.repoId;
    const capturedSessionKey = expectedPending.sessionKey ?? currentMenuSessionKey;
    const capturedSelectionGen = selectionGeneration;

    // P1-W2B-02 节点 3：最终点击确认瞬间再次核验仓库代次、双版本与目标文件一致性，严禁混用旧说明与新凭据
    const consistency = validatePendingDiscardBeforeConfirm({
      pending: expectedPending,
      currentRepoId: repoId,
      currentSessionKey: currentMenuSessionKey,
      currentStateVersion: stateVersion,
      currentIndexVersion: indexVersion,
      currentFiles: files,
    });
    if (!consistency.ok) {
      clearPendingDiscardConfirmState();
      if (isSameMenuSession(capturedRepoId, capturedSessionKey)) {
        const staleFeedback: FileMenuFeedback = {
          level: 'warning',
          title: '仓库状态或目标文件已变化，已取消旧确认',
          message: consistency.reason,
          nextStep: '已作废旧确认凭据，需要刷新核对最新文件列表后再重新确认。',
          needsRefresh: true,
          needsRecovery: false,
          outcomeKind: 'rejected',
          errorCode: 'StaleState',
        };
        publishFileMenuFeedbackForSession(
          capturedRepoId,
          capturedSessionKey,
          staleFeedback,
          capturedSelectionGen ?? null,
        );
        await runVerifiedMenuRefresh({
          capturedRepoId,
          capturedSessionKey,
          capturedSelectionGen,
          baseFeedback: staleFeedback,
        });
      }
      return;
    }

    // 确认提交后立刻消费该次不可变令牌，防止在途重放
    activeDiscardConfirmToken = null;
    const asyncToken = acquireAsyncMenuToken();
    const opToken = beginMenuOp(
      capturedRepoId,
      capturedSessionKey,
      'execute_discard',
    );
    try {
      const result = await runConfirmDiscardStep({
        pending: expectedPending,
        discardExecutor: onDiscardFiles,
      });
      if (
        !isAsyncMenuTokenAlive(asyncToken) ||
        !isSameMenuSession(capturedRepoId, capturedSessionKey)
      ) {
        return;
      }
      clearPendingDiscardConfirmState();
      if (result.ok && result.response.refreshFailed !== true) {
        onSnapshotApplied?.(result.response.snapshot);
      }
      let ownedLockSeq: number | undefined = undefined;
      if (result.feedback.needsRecovery) {
        ownedLockSeq = setLocalMenuRecoveryBlock(
          capturedSessionKey,
          '上次丢弃更改后状态刷新失败，需完成刷新恢复后再继续写操作。',
        );
      }
      publishFileMenuFeedbackForSession(
        capturedRepoId,
        capturedSessionKey,
        result.feedback,
        capturedSelectionGen ?? null,
      );
      if (result.feedback.needsRefresh) {
        await runVerifiedMenuRefresh({
          capturedRepoId,
          capturedSessionKey,
          capturedSelectionGen,
          baseFeedback: result.feedback,
          asyncToken,
          ownedLockSeq,
        });
      }
    } finally {
      releaseAsyncMenuToken(asyncToken);
      finishMenuOp(opToken);
    }
  }

  async function handleAppendGitignoreMenuAction(
    entry: FileStatusEntry,
    mode: 'ExactPath' | 'Extension' | 'Directory',
  ): Promise<void> {
    const capturedRepoId = repoId;
    const capturedSessionKey = currentMenuSessionKey;
    const capturedSelectionGen = selectionGeneration;
    if (
      !capturedRepoId ||
      hasCurrentSessionMenuOpInFlight ||
      pendingDiscardConfirm !== null ||
      effectiveNeedsRecovery
    ) {
      return;
    }
    const asyncToken = acquireAsyncMenuToken();
    const opToken = beginMenuOp(capturedRepoId, capturedSessionKey, 'ignore');
    try {
      const result = await runAppendGitignoreAction({
        repoId: capturedRepoId,
        entry,
        mode,
        stateVersion,
        indexVersion,
        targetKind: resolveTargetKind?.(entry),
        siblingEntries: files,
        appendExecutor: onAppendGitignore,
      });
      if (
        !isAsyncMenuTokenAlive(asyncToken) ||
        !isSameMenuSession(capturedRepoId, capturedSessionKey)
      ) {
        return;
      }
      if (result.ok) {
        onSnapshotApplied?.(result.response.snapshot);
      }
      let ownedLockSeq: number | undefined = undefined;
      if (result.feedback.needsRecovery) {
        ownedLockSeq = setLocalMenuRecoveryBlock(
          capturedSessionKey,
          '上次追加 .gitignore 后重扫失败，需完成刷新恢复后再继续写操作。',
        );
      }
      publishFileMenuFeedbackForSession(
        capturedRepoId,
        capturedSessionKey,
        result.feedback,
        capturedSelectionGen ?? null,
      );
      if (result.feedback.needsRefresh) {
        await runVerifiedMenuRefresh({
          capturedRepoId,
          capturedSessionKey,
          capturedSelectionGen,
          baseFeedback: result.feedback,
          asyncToken,
          ownedLockSeq,
        });
      }
    } finally {
      releaseAsyncMenuToken(asyncToken);
      finishMenuOp(opToken);
    }
  }

  async function handleCopyPathMenuAction(
    entry: FileStatusEntry,
    kind: 'relative' | 'absolute',
  ): Promise<void> {
    const capturedRepoId = repoId;
    const capturedSessionKey = currentMenuSessionKey;
    const capturedSelectionGen = selectionGeneration ?? null;
    const asyncToken = acquireAsyncMenuToken();
    try {
      const result = await runCopyFilePathAction({
        entry,
        kind,
        worktreePath,
        writeClipboardText,
      });
      // 卸载或切仓后在触碰任何 $derived 之前立即丢弃迟到反馈（R2-P1-02）
      if (!isAsyncMenuTokenAlive(asyncToken)) {
        return;
      }
      publishFileMenuFeedbackForSession(
        capturedRepoId,
        capturedSessionKey,
        result.feedback,
        capturedSelectionGen,
      );
    } finally {
      releaseAsyncMenuToken(asyncToken);
    }
  }

  async function handleOpenEditorMenuAction(
    entry: FileStatusEntry,
  ): Promise<void> {
    const capturedRepoId = repoId;
    const capturedSessionKey = currentMenuSessionKey;
    const capturedSelectionGen = selectionGeneration ?? null;
    // P2-W2B-06：复用与文件行一致的 isEditorOpening / pendingEditorPath 防重入校验
    if (
      !capturedRepoId ||
      hasCurrentSessionMenuOpInFlight ||
      isEditorOpening ||
      pendingDiscardConfirm !== null
    ) {
      return;
    }
    const asyncToken = acquireAsyncMenuToken();
    const opToken = beginMenuOp(
      capturedRepoId,
      capturedSessionKey,
      'editor',
      entry.repoPath,
    );
    try {
      const result = await runOpenFileInEditorAction({
        repoId: capturedRepoId,
        entry,
        onOpenInEditor,
      });
      if (
        !isAsyncMenuTokenAlive(asyncToken) ||
        !isSameMenuSession(capturedRepoId, capturedSessionKey)
      ) {
        return;
      }
      if (result.feedback !== null) {
        publishFileMenuFeedbackForSession(
          capturedRepoId,
          capturedSessionKey,
          result.feedback,
          capturedSelectionGen,
        );
      }
    } finally {
      releaseAsyncMenuToken(asyncToken);
      finishMenuOp(opToken);
    }
  }

  function dispatchFileMenuAction(
    item: FileContextMenuItem,
    invocation?: FileMenuInvocationContext,
  ): void {
    // 严格校验打开当次的不可变菜单令牌、仓库会话、双版本与目标条目指纹，旧监听器回放一律静默拒绝（R3-P1-01）
    if (
      !componentAlive ||
      item.disabled ||
      activeFileMenuToken === null ||
      fileContextMenu === null ||
      pendingDiscardConfirm !== null ||
      invocation === undefined ||
      invocation.menuToken.length === 0 ||
      invocation.menuToken !== activeFileMenuToken ||
      fileContextMenu.menuToken !== invocation.menuToken
    ) {
      return;
    }
    const boundMenu = invocation.contextMenu;
    if (
      boundMenu.repoId !== repoId ||
      boundMenu.sessionKey !== currentMenuSessionKey ||
      boundMenu.stateVersion !== stateVersion ||
      boundMenu.indexVersion !== indexVersion ||
      boundMenu.entry.repoPath !== fileContextMenu.entry.repoPath ||
      (boundMenu.entryFingerprint !== undefined &&
        boundMenu.entryFingerprint !==
          buildFileEntryDiscardFingerprint(fileContextMenu.entry))
    ) {
      return;
    }
    const targetEntry = boundMenu.entry;
    closeFileContextMenu(false, invocation.menuToken);

    switch (item.id) {
      case 'stage':
        void runMenuStageOrUnstage(targetEntry, 'stage');
        break;
      case 'unstage':
        void runMenuStageOrUnstage(targetEntry, 'unstage');
        break;
      case 'discard':
        void handleStartDiscardFile(targetEntry);
        break;
      case 'ignore_exact':
        void handleAppendGitignoreMenuAction(targetEntry, 'ExactPath');
        break;
      case 'ignore_extension':
        void handleAppendGitignoreMenuAction(targetEntry, 'Extension');
        break;
      case 'ignore_directory':
        void handleAppendGitignoreMenuAction(targetEntry, 'Directory');
        break;
      case 'copy_relative_path':
        void handleCopyPathMenuAction(targetEntry, 'relative');
        break;
      case 'copy_absolute_path':
        void handleCopyPathMenuAction(targetEntry, 'absolute');
        break;
      case 'open_in_editor':
        void handleOpenEditorMenuAction(targetEntry);
        break;
    }
  }

  function handleFileContextMenuKeyDown(
    event: KeyboardEvent,
    invocation?: FileMenuInvocationContext,
  ): void {
    if (
      !componentAlive ||
      activeFileMenuToken === null ||
      invocation === undefined ||
      invocation.menuToken !== activeFileMenuToken
    ) {
      return;
    }
    handleFileMenuKeyDown({
      event,
      items: activeFileMenuModel?.items ?? [],
      menuElement: fileMenuElement,
      onClose: (restoreFocus) =>
        closeFileContextMenu(restoreFocus, invocation.menuToken),
      onDispatch: (item) => dispatchFileMenuAction(item, invocation),
    });
  }

  const keyboardDispatcher = createFileListKeyboardDispatcher({
    getFiles: () => files,
    getVisibleRows: () => visibleRows,
    getFocusedRowId: () => focusedRowId,
    getEffectiveSelectedPath: () => effectiveSelectedPath,
    isUncontrolledSelection: () => selectedPath === undefined,
    hasActiveRepo: () => hasActiveRepo,
    getAllowedActions: () => allowedActions,
    isKeyboardBusy: () =>
      effectiveBusy ||
      effectiveNeedsRecovery ||
      pendingDiscardConfirm !== null ||
      focus.isTextInputFocused,
    isPathInFlight,
    hasStageHandler: () => Boolean(onStagePaths),
    hasUnstageHandler: () => Boolean(onUnstagePaths),
    focusRowElement,
    setLocalSelectedPath: (repoPath) => {
      localSelectedPath = repoPath;
    },
    notifySelectFile: (entry) => {
      onSelectFile?.(entry);
    },
    triggerToggleFile,
    triggerToggleDirectory,
    setDirCollapsed,
    toggleDirCollapsed,
  });
</script>

<section
  {@attach (node) => { rootElement = node; return () => { rootElement = null; }; }}
  class="working-copy-file-list"
  data-testid="working-copy-file-list"
  data-focus-scope="file_list"
  data-view-mode={activeViewMode}
  data-file-count={files.length}
  aria-label="变更文件列表"
  inert={pendingDiscardConfirm !== null ? true : undefined}
  aria-hidden={pendingDiscardConfirm !== null ? 'true' : undefined}
  onfocusin={handleListFocusIn}
>
  <FileListToolbar
    fileCount={files.length}
    stagedFileCount={summaryCounts.stagedFileCount}
    partialFileCount={summaryCounts.partialFileCount}
    commitIncludedCount={summaryCounts.commitIncludedCount}
    unstagedFileCount={summaryCounts.unstagedFileCount}
    conflictFileCount={summaryCounts.conflictFileCount}
    {activeViewMode}
    canStageAll={bulkActions.canStageAll}
    canUnstageAll={bulkActions.canUnstageAll}
    stageAllDisabledReason={bulkActions.stageAllDisabledReason}
    unstageAllDisabledReason={bulkActions.unstageAllDisabledReason}
    pendingBulkAction={actionState.pendingBulkAction}
    {effectiveError}
    canRetryError={canRetryEditorError}
    canDismissError={
      actionState.lastActionError !== null || editorState.error !== null
    }
    onSwitchViewMode={handleSwitchViewMode}
    onStageAll={handleStageAllClick}
    onUnstageAll={handleUnstageAllClick}
    onRetryError={handleRetryEditorError}
    onDismissError={handleDismissError}
  />

  {#if fileMenuFeedback !== null}
    <div
      class={[
        'file-menu-feedback',
        fileMenuFeedback.level === 'success' && 'file-menu-feedback-success',
        fileMenuFeedback.level === 'info' && 'file-menu-feedback-info',
        fileMenuFeedback.level === 'warning' && 'file-menu-feedback-warning',
        fileMenuFeedback.level === 'error' && 'file-menu-feedback-error',
      ]}
      role={fileMenuFeedback.level === 'error' ? 'alert' : 'status'}
      aria-live={fileMenuFeedback.level === 'error' ? 'assertive' : 'polite'}
      data-testid="file-menu-feedback"
      data-feedback-level={fileMenuFeedback.level}
      data-error-code={fileMenuFeedback.errorCode ?? undefined}
    >
      <div class="file-menu-feedback-copy">
        <strong class="file-menu-feedback-title">{fileMenuFeedback.title}：</strong>
        <span>{fileMenuFeedback.message}</span>
        {#if fileMenuFeedback.nextStep}
          <span class="file-menu-feedback-next"> {fileMenuFeedback.nextStep}</span>
        {/if}
      </div>
      <button
        type="button"
        class="file-menu-feedback-dismiss"
        data-testid="file-menu-feedback-dismiss"
        aria-label="关闭文件操作提示"
        onclick={() => {
          fileMenuFeedback = null;
        }}
      >
        关闭
      </button>
    </div>
  {/if}

  <div
    {@attach (node) => { listElement = node; return () => { listElement = null; }; }}
    class="file-rows-viewport"
    role="tree"
    tabindex={-1}
    aria-label="Working Copy 文件列表"
    data-testid="file-list-viewport"
    onscroll={handleListScroll}
    onkeydown={keyboardDispatcher.handleListContainerKeyDown}
  >
    {#if renderedRows.length === 0}
      <p class="empty-state" data-testid="file-list-empty">
        当前工作区没有未提交的文件变更。
      </p>
    {:else}
      {#each renderedRows as row (row.id)}
        <FileListRow
          {row}
          {activeViewMode}
          isFocused={effectiveFocusedRowId === row.id}
          showOpenInEditor={Boolean(onOpenInEditor)}
          canOpenInEditor={hasActiveRepo && !effectiveBusy && !isEditorOpening}
          pendingEditorPath={effectivePendingEditorPath}
          onSelectDir={selectDirRow}
          onToggleDirStage={triggerToggleDirectory}
          onSelectFile={selectFileRow}
          onToggleFileStage={(entry) => triggerToggleFile(entry, false)}
          onOpenConflictInEditor={handleOpenConflictInEditor}
          onRowKeyDown={keyboardDispatcher.handleRowKeyDown}
          onRowFocus={(rowId) => {
            focusedRowId = rowId;
          }}
          onFileContextMenu={handleOpenFileContextMenu}
        />
      {/each}
    {/if}
  </div>

  {#if fileContextMenu !== null && activeFileMenuModel !== null}
    {#key fileContextMenu.menuToken ?? fileMenuSessionSeq}
      <FileMenu
        contextMenu={fileContextMenu}
        items={activeFileMenuModel.items}
        trackedIgnoreNotice={
          activeFileMenuModel.ignoreEvaluation.trackedNotice ??
          activeFileMenuModel.ignoreEvaluation.targetKindNotice
        }
        positionStyle={activeFileMenuPositionStyle}
        onAction={dispatchFileMenuAction}
        onKeyDown={handleFileContextMenuKeyDown}
        onMenuElementChange={(element) => {
          fileMenuElement = element;
        }}
      />
    {/key}
  {/if}
</section>

{#if pendingDiscardConfirm !== null}
  {#key pendingDiscardConfirm.confirmToken ?? ''}
    <FileDiscardDialog
      pending={pendingDiscardConfirm}
      submitting={isDiscardConfirmSubmitting}
      onCancel={handleCancelDiscardDialog}
      onConfirm={(confirmToken, boundPending) => {
        void handleConfirmDiscardDialog(confirmToken, boundPending);
      }}
    />
  {/key}
{/if}

<style>
  .working-copy-file-list {
    position: relative;
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: none;
    -webkit-user-select: none;
  }

  .file-menu-feedback {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--wc-toolbar-pad-x);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    flex-shrink: 0;
  }

  .file-menu-feedback-success {
    background: var(--branch-notice-success-bg);
    border-bottom-color: var(--branch-notice-success-border);
    color: var(--branch-notice-success-text);
  }

  .file-menu-feedback-info {
    background: var(--branch-notice-info-bg);
    border-bottom-color: var(--branch-notice-info-border);
    color: var(--branch-notice-info-text);
  }

  .file-menu-feedback-warning {
    background: var(--branch-notice-warning-bg);
    border-bottom-color: var(--branch-notice-warning-border);
    color: var(--branch-notice-warning-text);
  }

  .file-menu-feedback-error {
    background: var(--branch-notice-error-bg);
    border-bottom-color: var(--branch-notice-error-border);
    color: var(--branch-notice-error-text);
  }

  .file-menu-feedback-copy {
    flex: 1;
    min-width: 0;
    word-break: break-word;
  }

  .file-menu-feedback-title {
    font-weight: 600;
  }

  .file-menu-feedback-next {
    color: var(--text-primary);
  }

  .file-menu-feedback-dismiss {
    padding: var(--space-half) var(--space-1-5);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    flex-shrink: 0;
  }

  .file-menu-feedback-dismiss:hover {
    background: var(--bg-surface-hover);
  }

  .file-menu-feedback-dismiss:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .file-rows-viewport {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: var(--space-1);
    outline: none;
  }

  .empty-state {
    margin: 0;
    padding: var(--space-3);
    color: var(--text-muted);
    font-size: var(--font-size-sm);
    text-align: center;
  }
</style>
