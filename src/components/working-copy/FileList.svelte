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
  import type { AllowedActions, CommandError, FileStatusEntry } from '$lib/ipc';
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
  import { untrack } from 'svelte';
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

  interface FileListProps {
    /** 当前仓库标识（跨仓切换时自动清理选中、折叠、pending 与错误状态） */
    repoId?: string | null;
    /** 变更文件条目列表（源自 RepoSnapshot.files） */
    files: readonly FileStatusEntry[];
    /** 当前仓库允许动作能力集合（用于门控 Stage All / Unstage All） */
    allowedActions?: AllowedActions;
    /** 仓库是否处于全局忙碌态 */
    isBusy?: boolean;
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
    /** 在外部编辑器打开冲突文件回调 */
    onOpenInEditor?: (repoPath: string) => void | Promise<void>;
  }

  let {
    repoId = null,
    files,
    allowedActions = undefined,
    isBusy = false,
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
  }: FileListProps = $props();

  let localViewMode = $state<FileListViewMode | undefined>(undefined);
  let localSelectedPath = $state<string | null | undefined>(undefined);
  let focusedRowId = $state<string | null>(null);
  let toggledCollapsedDirs = $state<Record<string, boolean>>({});
  let listElement = $state<HTMLDivElement | null>(null);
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

  const stageablePaths = $derived<string[]>(getStageablePaths(files));
  const unstageablePaths = $derived<string[]>(getUnstageablePaths(files));
  const effectiveBusy = $derived<boolean>(isBusy || focus.isBusy);
  const isActionBusy = $derived<boolean>(
    effectiveBusy ||
      actionState.pendingBulkAction !== null ||
      actionState.pendingPaths.length > 0,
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

  const effectivePendingEditorPath = $derived<string | null>(
    pendingEditorPath ?? editorState.pendingPath,
  );
  const isEditorOpening = $derived<boolean>(effectivePendingEditorPath !== null);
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
      editorLauncher.reset();
      actionCoordinator.setRepoId(currentRepoId);
      return;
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

  // 置于快照刷新 $effect 之后：待快照刷新消费完旧选中路径后，再记录最新有效选中路径
  $effect(() => {
    snapshotTracker.syncKnownSelectedPath(effectiveSelectedPath);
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

  function triggerToggleFile(
    entry: FileStatusEntry,
    requireSelected = false,
  ): void {
    const eligibility = getRowToggleEligibility(entry, requireSelected);
    if (!eligibility.allowed) {
      return;
    }
    // 发起暂存/取消暂存前清理旧外部编辑器错误，防止异源错误残留或遮蔽最新结果
    editorLauncher.clearError();
    ensureCoordinatorRepoSynced();
    void actionCoordinator.runStageToggle(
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
    );
  }

  function triggerToggleDirectory(row: FileListVisibleDirRow): void {
    // 发起目录暂存/取消暂存前清理旧外部编辑器错误，确保最新操作结果可见
    editorLauncher.clearError();
    ensureCoordinatorRepoSynced();
    void actionCoordinator.runDirectoryStageToggle(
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
    );
  }

  function handleStageAllClick(): void {
    if (!bulkActions.canStageAll) {
      return;
    }
    editorLauncher.clearError();
    ensureCoordinatorRepoSynced();
    void actionCoordinator.runStageAll(files, allowedActions, onStageAll, {
      repoId,
      hasRepo: hasActiveRepo,
      isBusy: effectiveBusy,
    });
  }

  function handleUnstageAllClick(): void {
    if (!bulkActions.canUnstageAll) {
      return;
    }
    editorLauncher.clearError();
    ensureCoordinatorRepoSynced();
    void actionCoordinator.runUnstageAll(files, allowedActions, onUnstageAll, {
      repoId,
      hasRepo: hasActiveRepo,
      isBusy: effectiveBusy,
    });
  }

  function handleOpenConflictInEditor(repoPath: string): void {
    if (!hasActiveRepo || effectiveBusy || isEditorOpening || !onOpenInEditor) {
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
  }

  const keyboardDispatcher = createFileListKeyboardDispatcher({
    getFiles: () => files,
    getVisibleRows: () => visibleRows,
    getFocusedRowId: () => focusedRowId,
    getEffectiveSelectedPath: () => effectiveSelectedPath,
    isUncontrolledSelection: () => selectedPath === undefined,
    hasActiveRepo: () => hasActiveRepo,
    getAllowedActions: () => allowedActions,
    isKeyboardBusy: () => effectiveBusy || focus.isTextInputFocused,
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
  class="working-copy-file-list"
  data-testid="working-copy-file-list"
  data-focus-scope="file_list"
  data-view-mode={activeViewMode}
  data-file-count={files.length}
  aria-label="变更文件列表"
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
        />
      {/each}
    {/if}
  </div>
</section>

<style>
  .working-copy-file-list {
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
