// Working Copy 文件列表纯展示派生逻辑：摘要计数、三态复选框文案、禁用原因与可见行视图模型构建
import type { AllowedActions, FileStatusEntry } from '$lib/ipc';
import {
  computeCheckboxState,
  evaluateFileStageToggleEligibility,
  formatFileDisplayLabel,
  getFileChangeStatusBadge,
  isConflictedEntry,
  isStagedStatus,
  isUnstagedStatus,
  resolveSpaceToggleAction,
  type FileCheckboxState,
  type FileDisplayLabel,
  type FileListBulkActionKind,
  type FileListVisibleDirRow,
  type FileListVisibleFileRow,
  type FileListVisibleRow,
  type FileStageToggleEligibility,
  type StatusBadgeInfo,
} from './fileListModel';
import {
  evaluateDirectoryStageToggleEligibility,
  getDirectoryCheckboxActionLabel,
  resolveDirectoryToggleTargetPaths,
} from './fileListDirModel';

/** 目录行渲染期派生模型（含三态复选框资格、禁用原因与在途状态） */
export type RenderedFileListDirRow = FileListVisibleDirRow & {
  rowPending: boolean;
  toggleEligibility: FileStageToggleEligibility;
  checkboxDisabledReason: string | null;
  checkboxActionLabel: string;
};

/** 文件行渲染期派生模型（替代模板内局部变量，保持 Svelte 5 Runes 纯派生） */
export type RenderedFileListFileRow = FileListVisibleFileRow & {
  indexBadge: StatusBadgeInfo;
  worktreeBadge: StatusBadgeInfo;
  displayLabel: FileDisplayLabel;
  rowPending: boolean;
  conflicted: boolean;
  isSelected: boolean;
  toggleEligibility: FileStageToggleEligibility;
  checkboxDisabledReason: string | null;
};

/** 列表可见行渲染模型联合类型 */
export type RenderedFileListRow = RenderedFileListDirRow | RenderedFileListFileRow;

/** 文件列表顶部摘要统计数量 */
export interface FileListSummaryCounts {
  /** 已全量暂存文件数 */
  stagedFileCount: number;
  /** 部分暂存（半选）文件数 */
  partialFileCount: number;
  /** 本次将提交的已暂存文件总数（全暂存 + 部分暂存非冲突文件） */
  commitIncludedCount: number;
  /** 存在工作区未暂存变更的文件数（含纯未暂存、未跟踪及部分暂存的工作区改动） */
  unstagedFileCount: number;
  /** 仅在工作区未暂存的非冲突文件数 */
  pureUnstagedFileCount: number;
  /** 冲突文件数 */
  conflictFileCount: number;
}

/** 批量暂存/取消暂存按钮禁用原因判定输入 */
export interface BulkActionDisabledReasonInput {
  allowed: boolean;
  hasActiveRepo: boolean;
  isActionBusy: boolean;
  targetPathCount: number;
  allowedActions: AllowedActions | undefined;
  hasHandler: boolean;
}

/** 构建文件行渲染列表所需输入上下文 */
export interface BuildRenderedFileListRowsInput {
  visibleRows: readonly FileListVisibleRow[];
  hasActiveRepo: boolean;
  allowedActions: AllowedActions | undefined;
  isBusy: boolean;
  effectiveSelectedPath: string | null;
  hasStageHandler: boolean;
  hasUnstageHandler: boolean;
  isPathInFlight: (repoPath: string) => boolean;
}

/** 汇总文件列表中将提交已暂存、全暂存、部分暂存、未暂存与冲突文件数量 */
export function computeFileListSummaryCounts(
  files: readonly FileStatusEntry[],
): FileListSummaryCounts {
  let stagedFileCount = 0;
  let partialFileCount = 0;
  let commitIncludedCount = 0;
  let unstagedFileCount = 0;
  let pureUnstagedFileCount = 0;
  let conflictFileCount = 0;

  for (const entry of files) {
    const conflicted = isConflictedEntry(entry);
    const checkboxState = computeCheckboxState(entry);
    if (checkboxState === 'checked') {
      stagedFileCount += 1;
    } else if (checkboxState === 'indeterminate') {
      partialFileCount += 1;
    }
    if (conflicted) {
      conflictFileCount += 1;
      continue;
    }
    const hasStaged = isStagedStatus(entry.indexStatus);
    const hasUnstaged = isUnstagedStatus(entry.worktreeStatus);
    if (hasStaged) {
      commitIncludedCount += 1;
    }
    if (hasUnstaged) {
      unstagedFileCount += 1;
      if (!hasStaged) {
        pureUnstagedFileCount += 1;
      }
    }
  }

  return {
    stagedFileCount,
    partialFileCount,
    commitIncludedCount,
    unstagedFileCount,
    pureUnstagedFileCount,
    conflictFileCount,
  };
}

/** 将单文件暂存/取消暂存禁用码格式化为面向用户的中文提示文案 */
export function formatToggleDisableReason(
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

/** 计算 Stage All / Unstage All 批量按钮禁用提示文案 */
export function resolveBulkActionDisabledReason(
  kind: FileListBulkActionKind,
  input: BulkActionDisabledReasonInput,
): string | null {
  if (input.allowed) {
    return null;
  }
  if (!input.hasActiveRepo) {
    return '当前无活动仓库';
  }
  if (input.isActionBusy) {
    return '当前存在进行中的仓库操作，请稍候';
  }
  if (kind === 'stage_all') {
    if (input.targetPathCount === 0) {
      return '没有可暂存的未暂存变更';
    }
    if (input.allowedActions && !input.allowedActions.canStage) {
      return '当前仓库状态不允许暂存操作';
    }
    if (!input.hasHandler) {
      return '未绑定全部暂存处理器';
    }
    return null;
  }

  if (input.targetPathCount === 0) {
    return '没有可取消暂存的文件';
  }
  if (input.allowedActions && !input.allowedActions.canUnstage) {
    return '当前仓库状态不允许取消暂存操作';
  }
  if (!input.hasHandler) {
    return '未绑定全部取消暂存处理器';
  }
  return null;
}

/** 将三态复选框状态映射为 ARIA aria-checked 字符串值 */
export function getCheckboxAriaChecked(
  state: FileCheckboxState,
): 'true' | 'mixed' | 'false' {
  if (state === 'checked') {
    return 'true';
  }
  if (state === 'indeterminate') {
    return 'mixed';
  }
  return 'false';
}

/** 生成单文件复选框的无障碍可访问动作标签 */
export function getCheckboxActionLabel(entry: FileStatusEntry): string {
  const state = computeCheckboxState(entry);
  if (state === 'checked') {
    return `取消暂存 ${entry.displayPath}`;
  }
  if (state === 'indeterminate') {
    return `暂存全部剩余更改 ${entry.displayPath}`;
  }
  return `暂存 ${entry.displayPath}`;
}

/** 批量操作按钮可用性与提示视图模型 */
export interface FileListBulkActionsViewModel {
  canStageAll: boolean;
  canUnstageAll: boolean;
  stageAllDisabledReason: string | null;
  unstageAllDisabledReason: string | null;
}

/** 批量操作视图模型计算输入 */
export interface EvaluateBulkActionsViewModelInput {
  hasActiveRepo: boolean;
  isActionBusy: boolean;
  stageableCount: number;
  unstageableCount: number;
  allowedActions: AllowedActions | undefined;
  hasStageAllHandler: boolean;
  hasUnstageAllHandler: boolean;
}

/** 合并初始折叠目录与用户交互折叠覆写状态，生成当前有效折叠集合 */
export function buildCollapsedDirSet(
  initialCollapsedDirs: readonly string[],
  toggledCollapsedDirs: Readonly<Record<string, boolean>>,
): ReadonlySet<string> {
  const next = new Set<string>(initialCollapsedDirs);
  for (const [dirPath, collapsed] of Object.entries(toggledCollapsedDirs)) {
    if (collapsed) {
      next.add(dirPath);
    } else {
      next.delete(dirPath);
    }
  }
  return next;
}

/** 解析当前有效选中文件路径（受控值优先，其次本地状态与默认值，仅在当前文件列表存在时生效） */
export function resolveEffectiveSelectedPath(
  files: readonly FileStatusEntry[],
  selectedPath: string | null | undefined,
  localSelectedPath: string | null | undefined,
  defaultSelectedPath: string | null,
): string | null {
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
}

/** 解析列表当前 roving tabindex 聚焦行 ID（已聚焦行优先，其次选中文件行，最后首行） */
export function resolveEffectiveFocusedRowId(
  visibleRows: readonly FileListVisibleRow[],
  focusedRowId: string | null,
  effectiveSelectedPath: string | null,
): string | null {
  if (focusedRowId !== null && visibleRows.some((row) => row.id === focusedRowId)) {
    return focusedRowId;
  }
  if (effectiveSelectedPath !== null) {
    const selectedRowId = `file:${effectiveSelectedPath}`;
    if (visibleRows.some((row) => row.id === selectedRowId)) {
      return selectedRowId;
    }
  }
  return visibleRows[0]?.id ?? null;
}

/** 统一计算 Stage All / Unstage All 的可执行状态与禁用原因 */
export function evaluateBulkActionsViewModel(
  input: EvaluateBulkActionsViewModelInput,
): FileListBulkActionsViewModel {
  const canStageAll =
    input.hasActiveRepo &&
    !input.isActionBusy &&
    input.stageableCount > 0 &&
    (input.allowedActions ? input.allowedActions.canStage : true) &&
    input.hasStageAllHandler;

  const canUnstageAll =
    input.hasActiveRepo &&
    !input.isActionBusy &&
    input.unstageableCount > 0 &&
    (input.allowedActions ? input.allowedActions.canUnstage : true) &&
    input.hasUnstageAllHandler;

  return {
    canStageAll,
    canUnstageAll,
    stageAllDisabledReason: resolveBulkActionDisabledReason('stage_all', {
      allowed: canStageAll,
      hasActiveRepo: input.hasActiveRepo,
      isActionBusy: input.isActionBusy,
      targetPathCount: input.stageableCount,
      allowedActions: input.allowedActions,
      hasHandler: input.hasStageAllHandler,
    }),
    unstageAllDisabledReason: resolveBulkActionDisabledReason('unstage_all', {
      allowed: canUnstageAll,
      hasActiveRepo: input.hasActiveRepo,
      isActionBusy: input.isActionBusy,
      targetPathCount: input.unstageableCount,
      allowedActions: input.allowedActions,
      hasHandler: input.hasUnstageAllHandler,
    }),
  };
}

/** 将可见列表行映射为包含目录三态、徽标、展示名、在途态与能力门控的完整渲染行模型 */
export function buildRenderedFileListRows(
  input: BuildRenderedFileListRowsInput,
): RenderedFileListRow[] {
  return input.visibleRows.map((row) => {
    if (row.kind === 'dir') {
      const targetPaths = resolveDirectoryToggleTargetPaths(
        row.checkboxState,
        row.stageablePaths,
        row.unstageablePaths,
      );
      const rowPending = targetPaths.some((targetPath) =>
        input.isPathInFlight(targetPath),
      );
      const toggleEligibility = evaluateDirectoryStageToggleEligibility({
        dirPath: row.dirPath,
        checkboxState: row.checkboxState,
        stageablePaths: row.stageablePaths,
        unstageablePaths: row.unstageablePaths,
        hasRepo: input.hasActiveRepo,
        allowedActions: input.allowedActions,
        isBusy: input.isBusy,
        isPending: rowPending,
        hasStageHandler: input.hasStageHandler,
        hasUnstageHandler: input.hasUnstageHandler,
      });
      return {
        ...row,
        rowPending,
        toggleEligibility,
        checkboxDisabledReason: formatToggleDisableReason(toggleEligibility),
        checkboxActionLabel: getDirectoryCheckboxActionLabel(
          row.dirPath,
          row.checkboxState,
          targetPaths.length,
          row.conflictCount,
        ),
      };
    }

    const rowPending = input.isPathInFlight(row.repoPath);
    const intent = resolveSpaceToggleAction(row.entry);
    const hasHandler =
      intent === 'stage' ? input.hasStageHandler : input.hasUnstageHandler;
    const toggleEligibility = evaluateFileStageToggleEligibility({
      entry: row.entry,
      hasRepo: input.hasActiveRepo,
      allowedActions: input.allowedActions,
      isBusy: input.isBusy,
      isPending: rowPending,
      hasHandler,
      requireSelected: false,
      selectedPath: input.effectiveSelectedPath,
    });

    return {
      ...row,
      indexBadge: getFileChangeStatusBadge(row.entry.indexStatus),
      worktreeBadge: getFileChangeStatusBadge(row.entry.worktreeStatus),
      displayLabel: formatFileDisplayLabel(row.entry),
      rowPending,
      conflicted: isConflictedEntry(row.entry),
      isSelected: input.effectiveSelectedPath === row.repoPath,
      toggleEligibility,
      checkboxDisabledReason: formatToggleDisableReason(toggleEligibility),
    };
  });
}
