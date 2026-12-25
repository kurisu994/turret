import type { AllowedActions, CommandError, FileChangeStatus, FileStatusEntry } from '$lib/ipc';

export type FileListViewMode = 'tree' | 'flat';

/** 复选框三态语义（全选 / 半选 / 未选） */
export type FileCheckboxState = 'checked' | 'indeterminate' | 'unchecked';

/** 单文件 Space / 复选框触发的目标写动作意图 */
export type FileToggleIntent = 'stage' | 'unstage';

/** 单列状态徽标展示元数据 */
export interface StatusBadgeInfo {
  status: FileChangeStatus;
  code: string;
  label: string;
  tone:
    | 'neutral'
    | 'added'
    | 'modified'
    | 'deleted'
    | 'renamed'
    | 'untracked'
    | 'conflicted';
}

/** 文件显示名拆分结构（支持重命名 oldPath -> displayPath） */
export interface FileDisplayLabel {
  primary: string;
  directory: string;
  renameFrom: string | null;
  fullDisplay: string;
}

/** 树形视图中的目录节点 */
export interface FileTreeDirNode {
  kind: 'dir';
  id: string;
  name: string;
  dirPath: string;
  depth: number;
  children: FileTreeNode[];
  fileCount: number;
  conflictCount: number;
  /** 目录聚合三态复选框状态（全选 / 半选 / 未选） */
  checkboxState: FileCheckboxState;
  /** 本次将提交的已暂存文件计数（全暂存 + 部分暂存非冲突文件） */
  stagedCount: number;
  /** 仍含工作区未暂存改动的文件计数 */
  unstagedCount: number;
  /** 点击目录复选框暂存时的目标路径列表 */
  stageablePaths: readonly string[];
  /** 点击目录复选框取消暂存时的目标路径列表 */
  unstageablePaths: readonly string[];
}

/** 树形视图中的文件叶子节点 */
export interface FileTreeFileNode {
  kind: 'file';
  id: string;
  name: string;
  dirPath: string;
  depth: number;
  entry: FileStatusEntry;
}

/** 文件树节点联合类型 */
export type FileTreeNode = FileTreeDirNode | FileTreeFileNode;

/** 展平后的可见目录行 */
export interface FileListVisibleDirRow {
  kind: 'dir';
  id: string;
  dirPath: string;
  name: string;
  depth: number;
  parentId: string | null;
  expanded: boolean;
  fileCount: number;
  conflictCount: number;
  /** 目录聚合三态复选框状态（全选 / 半选 / 未选） */
  checkboxState: FileCheckboxState;
  /** 本次将提交的已暂存文件计数（全暂存 + 部分暂存非冲突文件） */
  stagedCount: number;
  /** 仍含工作区未暂存改动的文件计数 */
  unstagedCount: number;
  /** 点击目录复选框暂存时的目标路径列表 */
  stageablePaths: readonly string[];
  /** 点击目录复选框取消暂存时的目标路径列表 */
  unstageablePaths: readonly string[];
}

/** 展平后的可见文件行 */
export interface FileListVisibleFileRow {
  kind: 'file';
  id: string;
  repoPath: string;
  displayPath: string;
  name: string;
  dirPath: string;
  depth: number;
  parentId: string | null;
  entry: FileStatusEntry;
  checkboxState: FileCheckboxState;
}

/** 展平后的可见列表行联合类型 */
export type FileListVisibleRow = FileListVisibleDirRow | FileListVisibleFileRow;

/** 滚动锚点快照（用于快照刷新后稳定恢复滚动位置，防止跳回顶部） */
export interface ScrollAnchorSnapshot {
  anchorRowId: string | null;
  offsetWithinRow: number;
  scrollTop: number;
  anchorIndex: number;
}

/** 文件列表键盘导航与动作裁决结果 */
export type FileListKeyAction =
  | { type: 'select'; rowId: string; repoPath: string | null }
  | { type: 'toggle_stage'; entry: FileStatusEntry; intent: FileToggleIntent }
  | { type: 'toggle_dir_stage'; row: FileListVisibleDirRow; intent: FileToggleIntent }
  | { type: 'expand_dir'; dirPath: string }
  | { type: 'collapse_dir'; dirPath: string }
  | { type: 'toggle_dir'; dirPath: string }
  | { type: 'none' };

/** 批量操作种类 */
export type FileListBulkActionKind = 'stage_all' | 'unstage_all';

/** 异步暂存/撤暂存协调器状态（仅维护 pending 与错误态，绝不伪造勾选成功） */
export interface FileListActionState {
  generation: number;
  repoId: string | null;
  pendingPaths: readonly string[];
  pendingBulkAction: FileListBulkActionKind | null;
  lastActionError: CommandError | null;
  /** 恒为 false：复选框状态严格以真实 RepoSnapshot 为唯一真值，绝不乐观显示假勾选 */
  optimisticCheckboxMutated: false;
}

/** 异步暂存/撤暂存动作执行结果 */
export interface FileListActionResult {
  ok: boolean;
  skipped: boolean;
  stale: boolean;
  intent: FileToggleIntent | FileListBulkActionKind;
  paths: string[];
  error: CommandError | null;
}

/** 单文件写动作前置能力与门控上下文（Space 与复选框共用） */
export interface FileStageToggleEligibilityInput {
  entry: FileStatusEntry;
  hasRepo: boolean;
  allowedActions?: AllowedActions;
  isBusy?: boolean;
  isPending?: boolean;
  hasHandler?: boolean;
  /** Space 快捷键路径启用：要求存在真实选中且目标条目处于当前选中状态 */
  requireSelected?: boolean;
  selectedPath?: string | null;
}

/** 单文件写动作禁用原因 */
export type FileStageToggleDisableReason =
  | 'no_repo'
  | 'busy'
  | 'in_flight'
  | 'no_selection'
  | 'cannot_stage'
  | 'cannot_unstage'
  | 'no_handler'
  | 'empty_path';

/** 单文件写动作能力判定结果 */
export interface FileStageToggleEligibility {
  allowed: boolean;
  intent: FileToggleIntent;
  reason: FileStageToggleDisableReason | null;
}

/** 键盘动作裁决附加门控上下文 */
export interface ResolveFileListKeyActionOptions {
  /** 真实选中的文件路径（null 表示仅聚焦未选中；未传入时仅在 currentRowId 命中真实文件行时视同已选中） */
  selectedPath?: string | null;
  /** 当前是否存在活动仓库（默认 true） */
  hasRepo?: boolean;
  /** 后端允许动作能力集合（用于校验 canStage / canUnstage） */
  allowedActions?: AllowedActions;
  /** 是否处于全局忙碌态或文本输入态 */
  isBusy?: boolean;
  /** 当前目标路径是否在途 */
  isPending?: boolean | ((repoPath: string) => boolean);
  /** 是否已绑定暂存处理器 */
  hasStageHandler?: boolean;
  /** 是否已绑定取消暂存处理器 */
  hasUnstageHandler?: boolean;
}

/** 单文件异步切换附加参数 */
export interface FileListToggleActionOptions {
  repoId?: string | null;
  hasRepo?: boolean;
  allowedActions?: AllowedActions;
  isBusy?: boolean;
  requireSelected?: boolean;
  selectedPath?: string | null;
}

/** 批量异步暂存/撤销附加参数 */
export interface FileListBulkActionOptions {
  repoId?: string | null;
  hasRepo?: boolean;
  isBusy?: boolean;
}

/** 文件列表写操作回调集合 */
export interface FileListActionHandlers {
  onStagePaths?: (paths: string[]) => void | Promise<void>;
  onUnstagePaths?: (paths: string[]) => void | Promise<void>;
  onStageAll?: (paths: string[]) => void | Promise<void>;
  onUnstageAll?: (paths: string[]) => void | Promise<void>;
}

/** 文件列表异步动作协调器接口 */
export interface FileListActionCoordinator {
  getState(): FileListActionState;
  getGeneration(): number;
  getRepoId(): string | null;
  setRepoId(repoId: string | null): number;
  isPathPending(repoPath: string): boolean;
  runStageToggle(
    entry: FileStatusEntry,
    handlers: Pick<FileListActionHandlers, 'onStagePaths' | 'onUnstagePaths'>,
    options?: FileListToggleActionOptions,
  ): Promise<FileListActionResult>;
  runDirectoryStageToggle(
    dirRow: Pick<
      FileListVisibleDirRow,
      'dirPath' | 'checkboxState' | 'stageablePaths' | 'unstageablePaths'
    >,
    handlers: Pick<FileListActionHandlers, 'onStagePaths' | 'onUnstagePaths'>,
    options?: Omit<FileListToggleActionOptions, 'requireSelected' | 'selectedPath'>,
  ): Promise<FileListActionResult>;
  runStageAll(
    files: readonly FileStatusEntry[],
    allowedActions: AllowedActions | undefined,
    onStageAll: FileListActionHandlers['onStageAll'],
    options?: FileListBulkActionOptions,
  ): Promise<FileListActionResult>;
  runUnstageAll(
    files: readonly FileStatusEntry[],
    allowedActions: AllowedActions | undefined,
    onUnstageAll: FileListActionHandlers['onUnstageAll'],
    options?: FileListBulkActionOptions,
  ): Promise<FileListActionResult>;
  clearError(): void;
  reset(nextRepoId?: string | null): void;
}

/** 判断 indexStatus 是否代表非冲突的有效已暂存变更（与后端 reader.rs 口径 100% 一致） */
export function isStagedStatus(status: FileChangeStatus): boolean {
  return status !== 'Unmodified' && status !== 'Untracked' && status !== 'Conflicted';
}

/** 判断 worktreeStatus 是否代表非冲突的有效未暂存工作区变更（与后端 reader.rs 口径 100% 一致） */
export function isUnstagedStatus(status: FileChangeStatus): boolean {
  return status !== 'Unmodified' && status !== 'Conflicted';
}

/** 判断文件条目是否处于冲突状态 */
export function isConflictedEntry(entry: FileStatusEntry): boolean {
  return (
    entry.isConflicted ||
    entry.indexStatus === 'Conflicted' ||
    entry.worktreeStatus === 'Conflicted'
  );
}

/** 计算单个文件的复选框三态：全选 / 半选 / 未选 */
export function computeCheckboxState(entry: FileStatusEntry): FileCheckboxState {
  if (isConflictedEntry(entry)) {
    return 'unchecked';
  }

  const hasStaged = isStagedStatus(entry.indexStatus);
  const hasUnstaged = isUnstagedStatus(entry.worktreeStatus);

  if (hasStaged && hasUnstaged) {
    return 'indeterminate';
  }
  if (hasStaged) {
    return 'checked';
  }
  return 'unchecked';
}

/** 裁决 Space 键或复选框点击的目标写动作：半选 -> 暂存全量，全选 -> 取消暂存，未选/未跟踪/冲突 -> 暂存 */
export function resolveSpaceToggleAction(entry: FileStatusEntry): FileToggleIntent {
  return computeCheckboxState(entry) === 'checked' ? 'unstage' : 'stage';
}

/** 计算单文件取消暂存路径：indexStatus === 'Renamed' 且存在非空 oldPath 时返回去重后的 [oldPath, repoPath]，Copied 保持单目标语义 */
export function resolveUnstagePathsForEntry(entry: FileStatusEntry): string[] {
  if (entry.repoPath.length === 0) {
    return [];
  }
  if (
    entry.indexStatus === 'Renamed' &&
    entry.oldPath !== null &&
    entry.oldPath.trim().length > 0
  ) {
    if (entry.oldPath === entry.repoPath) {
      return [entry.repoPath];
    }
    return [entry.oldPath, entry.repoPath];
  }
  return [entry.repoPath];
}

/** 计算单文件 Space 或复选框触发写动作的目标路径列表 */
export function resolveToggleTargetPaths(
  entry: FileStatusEntry,
  intent: FileToggleIntent = resolveSpaceToggleAction(entry),
): string[] {
  if (entry.repoPath.length === 0) {
    return [];
  }
  if (intent === 'unstage') {
    return resolveUnstagePathsForEntry(entry);
  }
  return [entry.repoPath];
}

/** 统一校验单文件暂存/取消暂存动作的活动仓库、真实选择、能力（canStage / canUnstage）、忙碌/在途态与处理器可用性 */
export function evaluateFileStageToggleEligibility(
  input: FileStageToggleEligibilityInput,
): FileStageToggleEligibility {
  const intent = resolveSpaceToggleAction(input.entry);
  if (input.entry.repoPath.length === 0) {
    return { allowed: false, intent, reason: 'empty_path' };
  }
  if (!input.hasRepo) {
    return { allowed: false, intent, reason: 'no_repo' };
  }
  if (input.isBusy === true) {
    return { allowed: false, intent, reason: 'busy' };
  }
  if (input.isPending === true) {
    return { allowed: false, intent, reason: 'in_flight' };
  }
  if (input.requireSelected === true) {
    if (
      input.selectedPath === null ||
      input.selectedPath === undefined ||
      input.selectedPath !== input.entry.repoPath
    ) {
      return { allowed: false, intent, reason: 'no_selection' };
    }
  }
  if (input.allowedActions !== undefined) {
    if (intent === 'stage' && !input.allowedActions.canStage) {
      return { allowed: false, intent, reason: 'cannot_stage' };
    }
    if (intent === 'unstage' && !input.allowedActions.canUnstage) {
      return { allowed: false, intent, reason: 'cannot_unstage' };
    }
  }
  if (input.hasHandler === false) {
    return { allowed: false, intent, reason: 'no_handler' };
  }
  return { allowed: true, intent, reason: null };
}

/** 将 FileChangeStatus 映射为单字母徽标与中文可读标签 */
export function getFileChangeStatusBadge(status: FileChangeStatus): StatusBadgeInfo {
  switch (status) {
    case 'Unmodified':
      return { status, code: '·', label: '未变更', tone: 'neutral' };
    case 'Untracked':
      return { status, code: '?', label: '未跟踪', tone: 'untracked' };
    case 'Added':
      return { status, code: 'A', label: '新增', tone: 'added' };
    case 'Modified':
      return { status, code: 'M', label: '修改', tone: 'modified' };
    case 'Deleted':
      return { status, code: 'D', label: '删除', tone: 'deleted' };
    case 'Renamed':
      return { status, code: 'R', label: '重命名', tone: 'renamed' };
    case 'Copied':
      return { status, code: 'C', label: '复制', tone: 'added' };
    case 'TypeChanged':
      return { status, code: 'T', label: '类型变更', tone: 'modified' };
    case 'Conflicted':
      return { status, code: '!', label: '冲突', tone: 'conflicted' };
  }
}

export function normalizeDisplaySegments(displayPath: string): string[] {
  const unified = displayPath.replace(/\\/g, '/');
  return unified.split('/').filter((segment) => segment.length > 0);
}

/** 拆分文件展示路径、目录路径与重命名来源（oldPath -> displayPath） */
export function formatFileDisplayLabel(entry: FileStatusEntry): FileDisplayLabel {
  const segments = normalizeDisplaySegments(entry.displayPath);
  const primary = segments.at(-1) ?? entry.displayPath;
  const directory = segments.length > 1 ? segments.slice(0, -1).join('/') : '';
  const renameFrom =
    entry.oldPath !== null && entry.oldPath.trim().length > 0
      ? entry.oldPath
      : null;
  const fullDisplay =
    renameFrom !== null
      ? `${renameFrom} -> ${entry.displayPath}`
      : entry.displayPath;

  return {
    primary,
    directory,
    renameFrom,
    fullDisplay,
  };
}
