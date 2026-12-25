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
  import { normalizeCommandError } from '$lib/ipc';
  import type { AllowedActions, CommandError, FileStatusEntry } from '$lib/ipc';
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

  interface FileListProps {
    /** 当前仓库标识（跨仓切换时自动清理选中、折叠、pending 与错误状态） */
    repoId?: string | null;
    /** 变更文件条目列表（源自 RepoSnapshot.files） */
    files: readonly FileStatusEntry[];
    /** 当前仓库允许动作能力集合（用于门控 Stage All / Unstage All） */
    allowedActions?: AllowedActions;
    /** 仓库是否处于全局忙碌态 */
    isBusy?: boolean;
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
  let editorError = $state<CommandError | null>(null);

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

  const collapsedDirSet = $derived.by<ReadonlySet<string>>(() => {
    const next = new Set<string>(initialCollapsedDirs);
    for (const [dirPath, collapsed] of Object.entries(toggledCollapsedDirs)) {
      if (collapsed) {
        next.add(dirPath);
      } else {
        next.delete(dirPath);
      }
    }
    return next;
  });

  const visibleRows = $derived<FileListVisibleRow[]>(
    flattenVisibleFileItems(files, activeViewMode, collapsedDirSet),
  );

  const pendingPathSet = $derived<ReadonlySet<string>>(
    new Set(actionState.pendingPaths),
  );

  const effectiveSelectedPath = $derived.by<string | null>(() => {
    const candidate =
      selectedPath !== undefined
        ? selectedPath
        : localSelectedPath !== undefined
          ? localSelectedPath
          : defaultSelectedPath;
    if (candidate === null) {
      return null;
    }
    return files.some((file) => file.repoPath === candidate) ? candidate : null;
  });

  const effectiveFocusedRowId = $derived.by<string | null>(() => {
    if (
      focusedRowId !== null &&
      visibleRows.some((row) => row.id === focusedRowId)
    ) {
      return focusedRowId;
    }
    if (effectiveSelectedPath !== null) {
      const selectedRowId = `file:${effectiveSelectedPath}`;
      if (visibleRows.some((row) => row.id === selectedRowId)) {
        return selectedRowId;
      }
    }
    return visibleRows[0]?.id ?? null;
  });

  const stageablePaths = $derived<string[]>(getStageablePaths(files));
  const unstageablePaths = $derived<string[]>(getUnstageablePaths(files));
  const effectiveBusy = $derived<boolean>(isBusy || focus.isBusy);
  const isActionBusy = $derived<boolean>(
    effectiveBusy ||
      actionState.pendingBulkAction !== null ||
      actionState.pendingPaths.length > 0,
  );

  const canStageAll = $derived<boolean>(
    hasActiveRepo &&
      !isActionBusy &&
      stageablePaths.length > 0 &&
      (allowedActions ? allowedActions.canStage : true) &&
      Boolean(onStageAll),
  );

  const canUnstageAll = $derived<boolean>(
    hasActiveRepo &&
      !isActionBusy &&
      unstageablePaths.length > 0 &&
      (allowedActions ? allowedActions.canUnstage : true) &&
      Boolean(onUnstageAll),
  );

  const stageAllDisabledReason = $derived.by<string | null>(() => {
    if (canStageAll) {
      return null;
    }
    if (!hasActiveRepo) {
      return '当前无活动仓库';
    }
    if (isActionBusy) {
      return '当前存在进行中的仓库操作，请稍候';
    }
    if (stageablePaths.length === 0) {
      return '没有可暂存的未暂存变更';
    }
    if (allowedActions && !allowedActions.canStage) {
      return '当前仓库状态不允许暂存操作';
    }
    if (!onStageAll) {
      return '未绑定全部暂存处理器';
    }
    return null;
  });

  const unstageAllDisabledReason = $derived.by<string | null>(() => {
    if (canUnstageAll) {
      return null;
    }
    if (!hasActiveRepo) {
      return '当前无活动仓库';
    }
    if (isActionBusy) {
      return '当前存在进行中的仓库操作，请稍候';
    }
    if (unstageablePaths.length === 0) {
      return '没有可取消暂存的文件';
    }
    if (allowedActions && !allowedActions.canUnstage) {
      return '当前仓库状态不允许取消暂存操作';
    }
    if (!onUnstageAll) {
      return '未绑定全部取消暂存处理器';
    }
    return null;
  });

  const effectiveError = $derived<CommandError | null>(
    actionState.lastActionError ?? editorError ?? lastError,
  );

  const stagedFileCount = $derived<number>(
    files.filter((entry) => computeCheckboxState(entry) === 'checked').length,
  );
  const partialFileCount = $derived<number>(
    files.filter((entry) => computeCheckboxState(entry) === 'indeterminate').length,
  );
  const conflictFileCount = $derived<number>(
    files.filter((entry) => isConflictedEntry(entry)).length,
  );

  type RenderedFileListFileRow = FileListVisibleFileRow & {
    indexBadge: StatusBadgeInfo;
    worktreeBadge: StatusBadgeInfo;
    displayLabel: FileDisplayLabel;
    rowPending: boolean;
    conflicted: boolean;
    isSelected: boolean;
    toggleEligibility: FileStageToggleEligibility;
    checkboxDisabledReason: string | null;
  };

  type RenderedFileListRow = FileListVisibleDirRow | RenderedFileListFileRow;

  function formatToggleDisableReason(
    eligibility: FileStageToggleEligibility,
  ): string | null {
    switch (eligibility.reason) {
      case 'no_repo':
        return '当前无活动仓库';
      case 'busy':
        return '当前正在执行仓库操作，请稍候';
      case 'in_flight':
        return '该文件操作正在进行中';
      case 'no_selection':
        return '请先选中文件后再执行暂存切换';
      case 'cannot_stage':
        return '当前仓库状态不允许暂存操作';
      case 'cannot_unstage':
        return '当前仓库状态不允许取消暂存操作';
      case 'no_handler':
        return eligibility.intent === 'stage'
          ? '未绑定暂存处理器'
          : '未绑定取消暂存处理器';
      case 'empty_path':
        return '无效文件路径';
      case null:
        return null;
    }
  }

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
    visibleRows.map((row) => {
      if (row.kind === 'dir') {
        return row;
      }
      const rowPending = isPathInFlight(row.repoPath);
      const toggleEligibility = getRowToggleEligibility(row.entry, false);
      return {
        ...row,
        indexBadge: getFileChangeStatusBadge(row.entry.indexStatus),
        worktreeBadge: getFileChangeStatusBadge(row.entry.worktreeStatus),
        displayLabel: formatFileDisplayLabel(row.entry),
        rowPending,
        conflicted: isConflictedEntry(row.entry),
        isSelected: effectiveSelectedPath === row.repoPath,
        toggleEligibility,
        checkboxDisabledReason: formatToggleDisableReason(toggleEligibility),
      };
    }),
  );

  let lastProcessedRepoId: string | null | undefined = undefined;
  let lastProcessedFiles: readonly FileStatusEntry[] = [];
  let lastKnownSelectedPath: string | null = null;
  let lastScrollAnchor: ScrollAnchorSnapshot | null = null;
  let editorGeneration = 1;
  let editorRequestToken = 0;

  // 同步当前文件选中路径到三栏焦点 Store
  $effect(() => {
    const nextPaths = effectiveSelectedPath !== null ? [effectiveSelectedPath] : [];
    focus.setSelectedFilePaths(nextPaths);
  });

  // 跨仓切换递增代际并重置异步状态，同仓快照刷新时保持选中路径（或平稳落至相邻项）并恢复滚动锚点
  $effect(() => {
    const currentRepoId = repoId;
    const currentFiles = files;

    if (lastProcessedRepoId === undefined) {
      lastProcessedRepoId = currentRepoId;
      lastProcessedFiles = [...currentFiles];
      lastKnownSelectedPath = untrack(() => effectiveSelectedPath);
      actionCoordinator.setRepoId(currentRepoId);
      return;
    }

    if (currentRepoId !== lastProcessedRepoId) {
      lastProcessedRepoId = currentRepoId;
      lastProcessedFiles = [...currentFiles];
      lastKnownSelectedPath = null;
      lastScrollAnchor = null;
      localSelectedPath = null;
      focusedRowId = null;
      toggledCollapsedDirs = {};
      editorGeneration += 1;
      editorError = null;
      actionCoordinator.setRepoId(currentRepoId);
      const currentList = untrack(() => listElement);
      if (currentList) {
        currentList.scrollTop = 0;
      }
      return;
    }

    const prevFiles = lastProcessedFiles;
    lastProcessedFiles = [...currentFiles];

    const prevSel = lastKnownSelectedPath;
    const nextSel = resolveNextSelectionAfterSnapshot(prevFiles, currentFiles, prevSel);
    lastKnownSelectedPath = nextSel;

    const isUncontrolled = untrack(() => selectedPath === undefined);
    if (isUncontrolled && nextSel !== prevSel) {
      localSelectedPath = nextSel;
    }

    if (nextSel !== prevSel) {
      const nextEntry =
        nextSel !== null
          ? currentFiles.find((file) => file.repoPath === nextSel) ?? null
          : null;
      const selectHandler = untrack(() => onSelectFile);
      selectHandler?.(nextEntry);
    }

    const currentList = untrack(() => listElement);
    const savedAnchor = lastScrollAnchor;
    if (currentList && savedAnchor !== null) {
      const currentRows = untrack(() => visibleRows);
      const rowHeight = untrack(() => estimatedRowHeight);
      const restoredTop = restoreScrollTopAfterSnapshot(
        currentRows,
        savedAnchor,
        rowHeight,
        currentList.clientHeight > 0 ? currentList.clientHeight : undefined,
      );
      currentList.scrollTop = restoredTop;
      lastScrollAnchor = captureScrollAnchor(
        currentRows,
        restoredTop,
        rowHeight,
      );
    }
  });

  // 置于快照刷新 $effect 之后：待快照刷新消费完旧选中路径后，再记录最新有效选中路径
  $effect(() => {
    lastKnownSelectedPath = effectiveSelectedPath;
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

  function getAriaChecked(state: FileCheckboxState): 'true' | 'mixed' | 'false' {
    if (state === 'checked') {
      return 'true';
    }
    if (state === 'indeterminate') {
      return 'mixed';
    }
    return 'false';
  }

  function getCheckboxActionLabel(entry: FileStatusEntry): string {
    const state = computeCheckboxState(entry);
    if (state === 'checked') {
      return `取消暂存 ${entry.displayPath}`;
    }
    if (state === 'indeterminate') {
      return `暂存全部剩余更改 ${entry.displayPath}`;
    }
    return `暂存 ${entry.displayPath}`;
  }

  function focusRowElement(rowId: string): void {
    focusedRowId = rowId;
    if (!listElement) {
      return;
    }
    const escaped = rowId.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
    const candidate = listElement.querySelector(`[data-row-id="${escaped}"]`);
    if (candidate instanceof HTMLElement) {
      candidate.focus();
    }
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
    lastScrollAnchor = captureScrollAnchor(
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

  function handleStageAllClick(): void {
    if (!canStageAll) {
      return;
    }
    ensureCoordinatorRepoSynced();
    void actionCoordinator.runStageAll(files, allowedActions, onStageAll, {
      repoId,
      hasRepo: hasActiveRepo,
      isBusy: effectiveBusy,
    });
  }

  function handleUnstageAllClick(): void {
    if (!canUnstageAll) {
      return;
    }
    ensureCoordinatorRepoSynced();
    void actionCoordinator.runUnstageAll(files, allowedActions, onUnstageAll, {
      repoId,
      hasRepo: hasActiveRepo,
      isBusy: effectiveBusy,
    });
  }

  function handleOpenConflictInEditor(repoPath: string): void {
    const handler = onOpenInEditor;
    if (!hasActiveRepo || effectiveBusy || !handler) {
      return;
    }
    const reqGen = editorGeneration;
    const reqRepoId = repoId;
    const reqToken = ++editorRequestToken;
    editorError = null;
    void Promise.resolve()
      .then(() => handler(repoPath))
      .catch((err: unknown) => {
        if (
          reqGen !== editorGeneration ||
          reqRepoId !== repoId ||
          reqToken !== editorRequestToken
        ) {
          return;
        }
        editorError = normalizeCommandError(err);
      });
  }

  function handleDismissError(): void {
    editorError = null;
    actionCoordinator.clearError();
  }

  function buildKeyActionOptions(): ResolveFileListKeyActionOptions {
    return {
      selectedPath: effectiveSelectedPath,
      hasRepo: hasActiveRepo,
      allowedActions,
      isBusy: effectiveBusy || focus.isTextInputFocused,
      isPending: (targetPath) => isPathInFlight(targetPath),
      hasStageHandler: Boolean(onStagePaths),
      hasUnstageHandler: Boolean(onUnstagePaths),
    };
  }

  function handleRowKeyDown(event: KeyboardEvent, row: FileListVisibleRow): void {
    const action = resolveFileListKeyAction(
      visibleRows,
      row.id,
      event,
      buildKeyActionOptions(),
    );
    if (action.type === 'none') {
      return;
    }

    event.preventDefault();
    event.stopPropagation();

    switch (action.type) {
      case 'select': {
        focusRowElement(action.rowId);
        if (action.repoPath !== null) {
          if (selectedPath === undefined) {
            localSelectedPath = action.repoPath;
          }
          const matched = files.find((file) => file.repoPath === action.repoPath) ?? null;
          onSelectFile?.(matched);
        }
        break;
      }
      case 'toggle_stage': {
        triggerToggleFile(action.entry, true);
        break;
      }
      case 'expand_dir': {
        setDirCollapsed(action.dirPath, false);
        break;
      }
      case 'collapse_dir': {
        setDirCollapsed(action.dirPath, true);
        break;
      }
      case 'toggle_dir': {
        toggleDirCollapsed(action.dirPath);
        break;
      }
    }
  }

  function handleListContainerKeyDown(event: KeyboardEvent): void {
    if (event.target !== event.currentTarget) {
      return;
    }
    const explicitRowId =
      focusedRowId !== null && visibleRows.some((row) => row.id === focusedRowId)
        ? focusedRowId
        : effectiveSelectedPath !== null &&
            visibleRows.some((row) => row.id === `file:${effectiveSelectedPath}`)
          ? `file:${effectiveSelectedPath}`
          : null;
    const action = resolveFileListKeyAction(
      visibleRows,
      explicitRowId,
      event,
      buildKeyActionOptions(),
    );
    if (action.type === 'none') {
      return;
    }
    event.preventDefault();
    if (action.type === 'select') {
      focusRowElement(action.rowId);
      if (action.repoPath !== null) {
        if (selectedPath === undefined) {
          localSelectedPath = action.repoPath;
        }
        const matched = files.find((file) => file.repoPath === action.repoPath) ?? null;
        onSelectFile?.(matched);
      }
    } else if (action.type === 'toggle_stage') {
      triggerToggleFile(action.entry, true);
    } else if (action.type === 'expand_dir') {
      setDirCollapsed(action.dirPath, false);
    } else if (action.type === 'collapse_dir') {
      setDirCollapsed(action.dirPath, true);
    } else if (action.type === 'toggle_dir') {
      toggleDirCollapsed(action.dirPath);
    }
  }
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
  <header class="file-list-toolbar">
    <div class="file-summary" data-testid="file-list-summary">
      <span class="summary-count">{files.length} 个变更文件</span>
      {#if stagedFileCount > 0}
        <span class="summary-pill summary-pill-staged">已暂存 {stagedFileCount}</span>
      {/if}
      {#if partialFileCount > 0}
        <span class="summary-pill summary-pill-partial">部分暂存 {partialFileCount}</span>
      {/if}
      {#if conflictFileCount > 0}
        <span class="summary-pill summary-pill-conflict">冲突 {conflictFileCount}</span>
      {/if}
    </div>

    <div class="toolbar-controls">
      <div class="view-mode-group" role="group" aria-label="文件列表视图切换">
        <button
          type="button"
          class={['tool-btn', activeViewMode === 'tree' && 'tool-btn-active']}
          data-testid="file-list-mode-tree"
          aria-pressed={activeViewMode === 'tree'}
          onclick={() => handleSwitchViewMode('tree')}
        >
          树形
        </button>
        <button
          type="button"
          class={['tool-btn', activeViewMode === 'flat' && 'tool-btn-active']}
          data-testid="file-list-mode-flat"
          aria-pressed={activeViewMode === 'flat'}
          onclick={() => handleSwitchViewMode('flat')}
        >
          扁平
        </button>
      </div>

      <div class="bulk-actions" role="group" aria-label="批量暂存操作">
        <button
          type="button"
          class="tool-btn"
          data-testid="file-list-stage-all"
          disabled={!canStageAll}
          aria-disabled={!canStageAll ? 'true' : undefined}
          title={stageAllDisabledReason ?? '暂存全部未暂存变更'}
          onclick={handleStageAllClick}
        >
          {#if actionState.pendingBulkAction === 'stage_all'}
            暂存中...
          {:else}
            Stage All
          {/if}
        </button>
        <button
          type="button"
          class="tool-btn"
          data-testid="file-list-unstage-all"
          disabled={!canUnstageAll}
          aria-disabled={!canUnstageAll ? 'true' : undefined}
          title={unstageAllDisabledReason ?? '取消暂存全部已暂存文件'}
          onclick={handleUnstageAllClick}
        >
          {#if actionState.pendingBulkAction === 'unstage_all'}
            撤销中...
          {:else}
            Unstage All
          {/if}
        </button>
      </div>
    </div>
  </header>

  {#if effectiveError}
    <div
      class="file-list-error"
      role="alert"
      data-testid="file-list-error"
      data-error-code={effectiveError.code}
    >
      <span class="error-code-badge">{effectiveError.code}</span>
      <span class="error-text">{effectiveError.message}</span>
      {#if actionState.lastActionError !== null || editorError !== null}
        <button
          type="button"
          class="tool-btn"
          data-testid="file-list-error-dismiss"
          onclick={handleDismissError}
        >
          关闭
        </button>
      {/if}
    </div>
  {/if}

  <div class="column-header" aria-hidden="true">
    <span class="col-checkbox">暂存</span>
    <span class="col-status" title="暂存区状态 (Index)">I</span>
    <span class="col-status" title="工作区状态 (Worktree)">W</span>
    <span class="col-path">路径</span>
  </div>

  <div
    {@attach (node) => { listElement = node; return () => { listElement = null; }; }}
    class="file-rows-viewport"
    role="tree"
    tabindex={-1}
    aria-label="Working Copy 文件列表"
    data-testid="file-list-viewport"
    onscroll={handleListScroll}
    onkeydown={handleListContainerKeyDown}
  >
    {#if renderedRows.length === 0}
      <p class="empty-state" data-testid="file-list-empty">
        当前工作区没有未提交的文件变更。
      </p>
    {:else}
      {#each renderedRows as row (row.id)}
        {#if row.kind === 'dir'}
          <div
            class={[
              'file-row',
              'dir-row',
              effectiveFocusedRowId === row.id && 'file-row-focused',
            ]}
            style={`--row-depth: ${row.depth}`}
            role="treeitem"
            aria-level={row.depth + 1}
            aria-expanded={row.expanded}
            aria-selected={false}
            tabindex={effectiveFocusedRowId === row.id ? 0 : -1}
            data-testid="file-list-dir-row"
            data-row-id={row.id}
            data-dir-path={row.dirPath}
            onclick={() => selectDirRow(row)}
            onkeydown={(event) => handleRowKeyDown(event, row)}
            onfocus={() => {
              focusedRowId = row.id;
            }}
          >
            <span class="dir-chevron" aria-hidden="true">
              <svg
                class={['chevron-icon', row.expanded && 'chevron-icon-expanded']}
                width="12"
                height="12"
                viewBox="0 0 16 16"
                fill="none"
                stroke="currentColor"
                stroke-width="1.6"
                stroke-linecap="round"
                stroke-linejoin="round"
              >
                <path d="M6 4l4 4-4 4" />
              </svg>
            </span>
            <span class="dir-icon" aria-hidden="true">
              <svg
                width="13"
                height="13"
                viewBox="0 0 16 16"
                fill="none"
                stroke="currentColor"
                stroke-width="1.4"
                stroke-linecap="round"
                stroke-linejoin="round"
              >
                <path d="M2.5 4.5h4l1.2 1.5h5.8v6.5h-11z" />
              </svg>
            </span>
            <span class="dir-name" title={row.dirPath}>{row.name}</span>
            <span class="dir-meta">{row.fileCount}</span>
            {#if row.conflictCount > 0}
              <span class="conflict-tag">冲突 {row.conflictCount}</span>
            {/if}
          </div>
        {:else}
          <div
            class={[
              'file-row',
              row.isSelected && 'file-row-selected',
              row.conflicted && 'file-row-conflicted',
              row.rowPending && 'file-row-pending',
            ]}
            style={`--row-depth: ${row.depth}`}
            role="treeitem"
            aria-level={row.depth + 1}
            aria-selected={row.isSelected}
            tabindex={effectiveFocusedRowId === row.id ? 0 : -1}
            data-testid="file-list-file-row"
            data-row-id={row.id}
            data-repo-path={row.repoPath}
            data-checkbox-state={row.checkboxState}
            data-index-status={row.entry.indexStatus}
            data-worktree-status={row.entry.worktreeStatus}
            data-conflicted={row.conflicted ? 'true' : 'false'}
            data-pending={row.rowPending ? 'true' : 'false'}
            onclick={() => selectFileRow(row)}
            onkeydown={(event) => handleRowKeyDown(event, row)}
            onfocus={() => {
              focusedRowId = row.id;
            }}
          >
            <button
              type="button"
              class={[
                'tri-checkbox',
                row.checkboxState === 'checked' && 'tri-checkbox-checked',
                row.checkboxState === 'indeterminate' && 'tri-checkbox-indeterminate',
              ]}
              role="checkbox"
              aria-checked={getAriaChecked(row.checkboxState)}
              aria-label={getCheckboxActionLabel(row.entry)}
              tabindex={-1}
              disabled={!row.toggleEligibility.allowed}
              aria-disabled={!row.toggleEligibility.allowed ? 'true' : undefined}
              title={row.checkboxDisabledReason ?? getCheckboxActionLabel(row.entry)}
              data-testid="file-list-checkbox"
              data-checkbox-path={row.repoPath}
              data-checkbox-state={row.checkboxState}
              onclick={(event) => {
                event.stopPropagation();
                triggerToggleFile(row.entry, false);
              }}
              onkeydown={(event) => {
                if (event.key === ' ' || event.code === 'Space') {
                  event.stopPropagation();
                }
              }}
            >
              {#if row.rowPending}
                <span class="checkbox-pending-dot" aria-hidden="true"></span>
              {:else if row.checkboxState === 'checked'}
                <svg
                  width="10"
                  height="10"
                  viewBox="0 0 12 12"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="2"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  aria-hidden="true"
                >
                  <path d="M2.2 6.2l2.5 2.5 5.1-5.4" />
                </svg>
              {:else if row.checkboxState === 'indeterminate'}
                <svg
                  width="10"
                  height="10"
                  viewBox="0 0 12 12"
                  fill="none"
                  stroke="currentColor"
                  stroke-width="2"
                  stroke-linecap="round"
                  stroke-linejoin="round"
                  aria-hidden="true"
                >
                  <path d="M2.5 6h7" />
                </svg>
              {/if}
            </button>

            <span
              class={[
                'status-cell',
                row.indexBadge.tone === 'neutral' && 'status-tone-neutral',
                row.indexBadge.tone === 'added' && 'status-tone-added',
                row.indexBadge.tone === 'modified' && 'status-tone-modified',
                row.indexBadge.tone === 'deleted' && 'status-tone-deleted',
                row.indexBadge.tone === 'renamed' && 'status-tone-renamed',
                row.indexBadge.tone === 'untracked' && 'status-tone-untracked',
                row.indexBadge.tone === 'conflicted' && 'status-tone-conflicted',
              ]}
              data-testid="file-status-index"
              data-status-tone={row.indexBadge.tone}
              title={`暂存区 (Index): ${row.indexBadge.label}`}
            >
              {row.indexBadge.code}
            </span>
            <span
              class={[
                'status-cell',
                row.worktreeBadge.tone === 'neutral' && 'status-tone-neutral',
                row.worktreeBadge.tone === 'added' && 'status-tone-added',
                row.worktreeBadge.tone === 'modified' && 'status-tone-modified',
                row.worktreeBadge.tone === 'deleted' && 'status-tone-deleted',
                row.worktreeBadge.tone === 'renamed' && 'status-tone-renamed',
                row.worktreeBadge.tone === 'untracked' && 'status-tone-untracked',
                row.worktreeBadge.tone === 'conflicted' && 'status-tone-conflicted',
              ]}
              data-testid="file-status-worktree"
              data-status-tone={row.worktreeBadge.tone}
              title={`工作区 (Worktree): ${row.worktreeBadge.label}`}
            >
              {row.worktreeBadge.code}
            </span>

            <span class="path-cell" title={row.displayLabel.fullDisplay}>
              {#if row.displayLabel.renameFrom !== null}
                <span class="rename-from" data-testid="file-rename-from">
                  {row.displayLabel.renameFrom}
                </span>
                <span class="rename-arrow" aria-hidden="true">-&gt;</span>
                <span class="file-name">
                  {activeViewMode === 'flat' ? row.displayPath : row.name}
                </span>
              {:else if activeViewMode === 'flat'}
                {#if row.displayLabel.directory.length > 0}
                  <span class="flat-dir-prefix">{row.displayLabel.directory}/</span>
                {/if}
                <span class="file-name">{row.displayLabel.primary}</span>
              {:else}
                <span class="file-name">{row.name}</span>
              {/if}
            </span>

            {#if row.conflicted}
              <span class="conflict-tag" data-testid="file-conflict-badge">冲突</span>
              {#if onOpenInEditor}
                <button
                  type="button"
                  class="tool-btn row-editor-btn"
                  tabindex={-1}
                  disabled={!hasActiveRepo || effectiveBusy || row.rowPending}
                  aria-disabled={!hasActiveRepo || effectiveBusy || row.rowPending ? 'true' : undefined}
                  data-testid="file-list-open-editor"
                  onclick={(event) => {
                    event.stopPropagation();
                    handleOpenConflictInEditor(row.repoPath);
                  }}
                  onkeydown={(event) => {
                    if (event.key === ' ' || event.code === 'Space' || event.key === 'Enter') {
                      event.stopPropagation();
                    }
                  }}
                >
                  编辑器
                </button>
              {/if}
            {/if}
          </div>
        {/if}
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

  .file-list-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    flex-shrink: 0;
  }

  .file-summary {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .summary-count {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .summary-pill {
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 500;
  }

  .summary-pill-staged {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .summary-pill-partial {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .summary-pill-conflict {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .toolbar-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }

  .view-mode-group,
  .bulk-actions {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
  }

  .tool-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
  }

  .tool-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .tool-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .tool-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .tool-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    color: var(--accent-primary);
    font-weight: 600;
  }

  .file-list-error {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .error-code-badge {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    font-family: var(--font-mono);
    font-weight: 600;
    flex-shrink: 0;
  }

  .error-text {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .column-header {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-3);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
    flex-shrink: 0;
  }

  .col-checkbox {
    width: calc(var(--space-3) + var(--space-2));
    flex-shrink: 0;
  }

  .col-status {
    width: calc(var(--space-3) + var(--space-1));
    text-align: center;
    font-family: var(--font-mono);
    flex-shrink: 0;
  }

  .col-path {
    flex: 1;
    min-width: 0;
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

  .file-row {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    padding-block: var(--space-1);
    padding-inline-start: calc(var(--space-2) + var(--row-depth, 0) * var(--space-3));
    padding-inline-end: var(--space-2);
    border-radius: var(--radius-sm);
    cursor: pointer;
    outline: none;
  }

  .file-row:hover {
    background: var(--bg-surface-hover);
  }

  .file-row:focus-visible,
  .file-row-focused {
    box-shadow: var(--focus-ring);
  }

  .file-row-selected {
    background: var(--bg-selected);
    font-weight: 500;
  }

  .file-row-selected:hover {
    background: var(--bg-selected);
  }

  .file-row-conflicted {
    background: var(--status-error-bg);
  }

  .file-row-pending {
    opacity: 0.7;
  }

  .dir-row {
    color: var(--text-secondary);
  }

  .dir-chevron,
  .dir-icon {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .chevron-icon {
    transition: transform 120ms ease;
  }

  .chevron-icon-expanded {
    transform: rotate(90deg);
  }

  .dir-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 500;
  }

  .dir-meta {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .tri-checkbox {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: calc(var(--space-3) + var(--space-half));
    height: calc(var(--space-3) + var(--space-half));
    padding: 0;
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--accent-contrast);
    cursor: pointer;
    flex-shrink: 0;
  }

  .tri-checkbox:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  .tri-checkbox-checked,
  .tri-checkbox-indeterminate {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
  }

  .checkbox-pending-dot {
    width: var(--space-1);
    height: var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--text-muted);
  }

  .status-cell {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: calc(var(--space-3) + var(--space-1));
    border-radius: var(--radius-sm);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    flex-shrink: 0;
  }

  .status-tone-neutral {
    color: var(--text-muted);
  }

  .status-tone-added {
    background: var(--diff-add-bg);
    color: var(--diff-add-text);
  }

  .status-tone-modified {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .status-tone-deleted {
    background: var(--diff-del-bg);
    color: var(--diff-del-text);
  }

  .status-tone-renamed {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .status-tone-untracked {
    background: var(--bg-surface);
    color: var(--text-secondary);
  }

  .status-tone-conflicted {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .path-cell {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: var(--space-half);
    overflow: hidden;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .flat-dir-prefix,
  .rename-from,
  .rename-arrow {
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .rename-arrow {
    flex-shrink: 0;
  }

  .file-name {
    overflow: hidden;
    text-overflow: ellipsis;
    color: var(--text-primary);
  }

  .conflict-tag {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
    font-weight: 600;
    flex-shrink: 0;
  }

  .row-editor-btn {
    flex-shrink: 0;
  }
</style>
