<script module lang="ts">
  // Working Copy 变更文件列表纯逻辑：三态复选框、两列状态、树形/扁平视图、键盘裁决、选中/滚动锚点稳定与防假成功动作协调器
  import {
    normalizeCommandError,
    type AllowedActions,
    type CommandError,
    type FileChangeStatus,
    type FileStatusEntry,
  } from '$lib/ipc';
  import type { KeyboardEventLike } from '$stores/focus.svelte';

  /** 文件列表展示视图模式 */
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

  function normalizeDisplaySegments(displayPath: string): string[] {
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

  function compareLexicographically(a: string, b: string): number {
    const lowerA = a.toLowerCase();
    const lowerB = b.toLowerCase();
    if (lowerA < lowerB) {
      return -1;
    }
    if (lowerA > lowerB) {
      return 1;
    }
    if (a < b) {
      return -1;
    }
    if (a > b) {
      return 1;
    }
    return 0;
  }

  interface InternalDirBuilder {
    name: string;
    dirPath: string;
    dirs: Map<string, InternalDirBuilder>;
    files: Map<string, FileStatusEntry>;
  }

  /** 将变更文件列表按路径层级聚合成确定性目录树（目录在前、文件在后，同组按名称稳定排序） */
  export function buildFileTree(files: readonly FileStatusEntry[]): FileTreeNode[] {
    const root: InternalDirBuilder = {
      name: '',
      dirPath: '',
      dirs: new Map(),
      files: new Map(),
    };

    for (const entry of files) {
      if (entry.repoPath.length === 0) {
        continue;
      }

      const segments = normalizeDisplaySegments(entry.displayPath);
      const effectiveSegments = segments.length > 0 ? segments : [entry.displayPath];
      let current = root;

      for (let i = 0; i < effectiveSegments.length - 1; i += 1) {
        const segment = effectiveSegments[i];
        const nextDirPath =
          current.dirPath.length > 0 ? `${current.dirPath}/${segment}` : segment;
        let childDir = current.dirs.get(segment);
        if (!childDir) {
          childDir = {
            name: segment,
            dirPath: nextDirPath,
            dirs: new Map(),
            files: new Map(),
          };
          current.dirs.set(segment, childDir);
        }
        current = childDir;
      }

      if (!current.files.has(entry.repoPath)) {
        current.files.set(entry.repoPath, entry);
      }
    }

    function finalize(
      node: InternalDirBuilder,
      depth: number,
    ): { nodes: FileTreeNode[]; fileCount: number; conflictCount: number } {
      const sortedDirs = [...node.dirs.values()].sort((left, right) =>
        compareLexicographically(left.name, right.name),
      );
      const dirNodes: FileTreeDirNode[] = [];
      let totalFiles = 0;
      let totalConflicts = 0;

      for (const dir of sortedDirs) {
        const sub = finalize(dir, depth + 1);
        totalFiles += sub.fileCount;
        totalConflicts += sub.conflictCount;
        dirNodes.push({
          kind: 'dir',
          id: `dir:${dir.dirPath}`,
          name: dir.name,
          dirPath: dir.dirPath,
          depth,
          children: sub.nodes,
          fileCount: sub.fileCount,
          conflictCount: sub.conflictCount,
        });
      }

      const fileNodes: FileTreeFileNode[] = [...node.files.values()]
        .sort((left, right) => {
          const leftLabel = formatFileDisplayLabel(left);
          const rightLabel = formatFileDisplayLabel(right);
          const byName = compareLexicographically(leftLabel.primary, rightLabel.primary);
          return byName !== 0
            ? byName
            : compareLexicographically(left.repoPath, right.repoPath);
        })
        .map((entry) => {
          const label = formatFileDisplayLabel(entry);
          totalFiles += 1;
          if (isConflictedEntry(entry)) {
            totalConflicts += 1;
          }
          return {
            kind: 'file',
            id: `file:${entry.repoPath}`,
            name: label.primary,
            dirPath: node.dirPath,
            depth,
            entry,
          };
        });

      return {
        nodes: [...dirNodes, ...fileNodes],
        fileCount: totalFiles,
        conflictCount: totalConflicts,
      };
    }

    return finalize(root, 0).nodes;
  }

  function isDirCollapsed(
    collapsedSet: ReadonlySet<string>,
    dirPath: string,
    dirId: string,
  ): boolean {
    return collapsedSet.has(dirPath) || collapsedSet.has(dirId);
  }

  /** 根据视图模式（tree / flat）与目录折叠状态展平全部可见列表行 */
  export function flattenVisibleFileItems(
    files: readonly FileStatusEntry[],
    viewMode: FileListViewMode,
    collapsedDirs: ReadonlySet<string> | readonly string[] = [],
  ): FileListVisibleRow[] {
    if (viewMode === 'flat') {
      const deduped = new Map<string, FileStatusEntry>();
      for (const entry of files) {
        if (entry.repoPath.length > 0 && !deduped.has(entry.repoPath)) {
          deduped.set(entry.repoPath, entry);
        }
      }

      const sorted = [...deduped.values()].sort((left, right) => {
        const byDisplay = compareLexicographically(left.displayPath, right.displayPath);
        return byDisplay !== 0
          ? byDisplay
          : compareLexicographically(left.repoPath, right.repoPath);
      });

      return sorted.map((entry) => {
        const label = formatFileDisplayLabel(entry);
        return {
          kind: 'file',
          id: `file:${entry.repoPath}`,
          repoPath: entry.repoPath,
          displayPath: entry.displayPath,
          name: label.primary,
          dirPath: label.directory,
          depth: 0,
          parentId: null,
          entry,
          checkboxState: computeCheckboxState(entry),
        };
      });
    }

    const collapsedSet = new Set<string>(collapsedDirs);
    const tree = buildFileTree(files);
    const rows: FileListVisibleRow[] = [];

    const visit = (nodes: readonly FileTreeNode[], parentId: string | null): void => {
      for (const node of nodes) {
        if (node.kind === 'dir') {
          const expanded = !isDirCollapsed(collapsedSet, node.dirPath, node.id);
          rows.push({
            kind: 'dir',
            id: node.id,
            dirPath: node.dirPath,
            name: node.name,
            depth: node.depth,
            parentId,
            expanded,
            fileCount: node.fileCount,
            conflictCount: node.conflictCount,
          });
          if (expanded) {
            visit(node.children, node.id);
          }
        } else {
          rows.push({
            kind: 'file',
            id: node.id,
            repoPath: node.entry.repoPath,
            displayPath: node.entry.displayPath,
            name: node.name,
            dirPath: node.dirPath,
            depth: node.depth,
            parentId,
            entry: node.entry,
            checkboxState: computeCheckboxState(node.entry),
          });
        }
      }
    };

    visit(tree, null);
    return rows;
  }

  /**
   * 快照刷新后的稳定选中解析：
   * - 原选中路径在新快照中仍存在时，精确保持该路径；
   * - 原选中路径消失时，优先平滑落到原位置的相邻下一有效项，其次落到相邻上一有效项，最后按原索引钳位。
   */
  export function resolveNextSelectionAfterSnapshot(
    prevFiles: readonly FileStatusEntry[],
    nextFiles: readonly FileStatusEntry[],
    prevSelectedPath: string | null,
  ): string | null {
    if (nextFiles.length === 0) {
      return null;
    }
    if (prevSelectedPath === null) {
      return null;
    }

    const nextPathSet = new Set(nextFiles.map((file) => file.repoPath));
    if (nextPathSet.has(prevSelectedPath)) {
      return prevSelectedPath;
    }

    const prevIndex = prevFiles.findIndex((file) => file.repoPath === prevSelectedPath);
    if (prevIndex >= 0) {
      for (let i = prevIndex + 1; i < prevFiles.length; i += 1) {
        if (nextPathSet.has(prevFiles[i].repoPath)) {
          return prevFiles[i].repoPath;
        }
      }
      for (let i = prevIndex - 1; i >= 0; i -= 1) {
        if (nextPathSet.has(prevFiles[i].repoPath)) {
          return prevFiles[i].repoPath;
        }
      }
      const clampedIndex = Math.min(prevIndex, nextFiles.length - 1);
      return nextFiles[clampedIndex].repoPath;
    }

    return nextFiles[0].repoPath;
  }

  /** 捕获当前滚动视口顶部可见行的锚点信息 */
  export function captureScrollAnchor(
    rows: readonly FileListVisibleRow[],
    scrollTop: number,
    rowHeight: number,
  ): ScrollAnchorSnapshot {
    const safeScrollTop = Math.max(0, Number.isFinite(scrollTop) ? scrollTop : 0);
    const safeRowHeight = Math.max(1, Number.isFinite(rowHeight) ? rowHeight : 28);

    if (rows.length === 0) {
      return {
        anchorRowId: null,
        offsetWithinRow: 0,
        scrollTop: safeScrollTop,
        anchorIndex: 0,
      };
    }

    const rawIndex = Math.floor(safeScrollTop / safeRowHeight);
    const anchorIndex = Math.min(Math.max(0, rawIndex), rows.length - 1);
    const offsetWithinRow = Math.max(0, safeScrollTop - anchorIndex * safeRowHeight);

    return {
      anchorRowId: rows[anchorIndex].id,
      offsetWithinRow,
      scrollTop: safeScrollTop,
      anchorIndex,
    };
  }

  /** 快照刷新后依据锚点恢复滚动位置：保持原可见行稳定，锚点行消失时平滑保位且绝不跳回顶部 */
  export function restoreScrollTopAfterSnapshot(
    nextRows: readonly FileListVisibleRow[],
    anchor: ScrollAnchorSnapshot,
    rowHeight: number,
    viewportHeight?: number,
  ): number {
    if (nextRows.length === 0) {
      return 0;
    }

    const safeRowHeight = Math.max(1, Number.isFinite(rowHeight) ? rowHeight : 28);
    let targetScrollTop = anchor.scrollTop;

    if (anchor.anchorRowId !== null) {
      const nextIndex = nextRows.findIndex((row) => row.id === anchor.anchorRowId);
      if (nextIndex >= 0) {
        targetScrollTop = nextIndex * safeRowHeight + anchor.offsetWithinRow;
      } else {
        const clampedIndex = Math.min(
          Math.max(0, anchor.anchorIndex),
          nextRows.length - 1,
        );
        targetScrollTop = clampedIndex * safeRowHeight + anchor.offsetWithinRow;
      }
    }

    targetScrollTop = Math.max(0, targetScrollTop);

    if (
      viewportHeight !== undefined &&
      Number.isFinite(viewportHeight) &&
      viewportHeight > 0
    ) {
      const maxScrollTop = Math.max(0, nextRows.length * safeRowHeight - viewportHeight);
      targetScrollTop = Math.min(targetScrollTop, maxScrollTop);
    }

    return targetScrollTop;
  }

  /** 裁决文件列表键盘操作（ArrowUp/Down/Home/End 导航、Space 严格遵守真实选择与能力门控、目录折叠展开，绝不劫持带修饰键组合） */
  export function resolveFileListKeyAction(
    rows: readonly FileListVisibleRow[],
    currentRowId: string | null,
    event: KeyboardEventLike,
    options?: ResolveFileListKeyActionOptions,
  ): FileListKeyAction {
    if (rows.length === 0 || event.defaultPrevented === true) {
      return { type: 'none' };
    }

    // 带修饰键的快捷键交由全局动作/焦点系统裁决，绝不在文件列表越界劫持 Cmd/Ctrl+C 或 Cmd/Ctrl+Z
    if (event.metaKey || event.ctrlKey || event.altKey) {
      return { type: 'none' };
    }

    const currentIndex =
      currentRowId !== null ? rows.findIndex((row) => row.id === currentRowId) : -1;
    const currentRow = currentIndex >= 0 ? rows[currentIndex] : null;

    const isSpace = event.key === ' ' || event.code === 'Space';
    if (isSpace) {
      // 严禁响应长按连发，且无有效行/无真实选中时绝不默认选中第一行触发写动作
      if (event.repeat === true || currentRow === null) {
        return { type: 'none' };
      }
      if (currentRow.kind === 'file') {
        const hasExplicitSelectedPath =
          options !== undefined && 'selectedPath' in options;
        const effectiveSelected = hasExplicitSelectedPath
          ? (options.selectedPath ?? null)
          : currentRow.repoPath;
        const intent = resolveSpaceToggleAction(currentRow.entry);
        const pendingValue =
          typeof options?.isPending === 'function'
            ? options.isPending(currentRow.repoPath)
            : (options?.isPending ?? false);
        const hasHandler =
          intent === 'stage'
            ? options?.hasStageHandler
            : options?.hasUnstageHandler;

        const eligibility = evaluateFileStageToggleEligibility({
          entry: currentRow.entry,
          hasRepo: options?.hasRepo ?? true,
          allowedActions: options?.allowedActions,
          isBusy: options?.isBusy ?? false,
          isPending: pendingValue,
          hasHandler,
          requireSelected: true,
          selectedPath: effectiveSelected,
        });

        if (!eligibility.allowed) {
          return { type: 'none' };
        }
        return {
          type: 'toggle_stage',
          entry: currentRow.entry,
          intent: eligibility.intent,
        };
      }
      return { type: 'toggle_dir', dirPath: currentRow.dirPath };
    }

    switch (event.key) {
      case 'ArrowDown': {
        const nextRow =
          rows[Math.min(rows.length - 1, currentIndex < 0 ? 0 : currentIndex + 1)];
        return {
          type: 'select',
          rowId: nextRow.id,
          repoPath: nextRow.kind === 'file' ? nextRow.repoPath : null,
        };
      }
      case 'ArrowUp': {
        const prevIndex =
          currentIndex < 0 ? rows.length - 1 : Math.max(0, currentIndex - 1);
        const prevRow = rows[prevIndex];
        return {
          type: 'select',
          rowId: prevRow.id,
          repoPath: prevRow.kind === 'file' ? prevRow.repoPath : null,
        };
      }
      case 'Home': {
        const firstRow = rows[0];
        return {
          type: 'select',
          rowId: firstRow.id,
          repoPath: firstRow.kind === 'file' ? firstRow.repoPath : null,
        };
      }
      case 'End': {
        const lastRow = rows[rows.length - 1];
        return {
          type: 'select',
          rowId: lastRow.id,
          repoPath: lastRow.kind === 'file' ? lastRow.repoPath : null,
        };
      }
      case 'ArrowRight': {
        if (currentRow !== null && currentRow.kind === 'dir') {
          if (!currentRow.expanded) {
            return { type: 'expand_dir', dirPath: currentRow.dirPath };
          }
          const firstChild = rows.find((row) => row.parentId === currentRow.id);
          if (firstChild) {
            return {
              type: 'select',
              rowId: firstChild.id,
              repoPath: firstChild.kind === 'file' ? firstChild.repoPath : null,
            };
          }
        }
        return { type: 'none' };
      }
      case 'ArrowLeft': {
        if (currentRow === null) {
          return { type: 'none' };
        }
        if (currentRow.kind === 'dir' && currentRow.expanded) {
          return { type: 'collapse_dir', dirPath: currentRow.dirPath };
        }
        if (currentRow.parentId !== null) {
          const parentRow = rows.find((row) => row.id === currentRow.parentId);
          if (parentRow) {
            return {
              type: 'select',
              rowId: parentRow.id,
              repoPath: parentRow.kind === 'file' ? parentRow.repoPath : null,
            };
          }
        }
        return { type: 'none' };
      }
      case 'Enter': {
        if (currentRow !== null && currentRow.kind === 'dir') {
          return { type: 'toggle_dir', dirPath: currentRow.dirPath };
        }
        return { type: 'none' };
      }
      default:
        return { type: 'none' };
    }
  }

  /** 计算可执行 Stage All 的文件路径集合（未选、半选、未跟踪与冲突待暂存路径） */
  export function getStageablePaths(files: readonly FileStatusEntry[]): string[] {
    const paths: string[] = [];
    const seen = new Set<string>();
    for (const entry of files) {
      if (entry.repoPath.length === 0 || seen.has(entry.repoPath)) {
        continue;
      }
      if (computeCheckboxState(entry) !== 'checked') {
        seen.add(entry.repoPath);
        paths.push(entry.repoPath);
      }
    }
    return paths;
  }

  /** 计算可执行 Unstage All 的文件路径集合（全选或半选的非冲突已暂存路径；Renamed 含非空 oldPath 时同时包含旧新路径并去重） */
  export function getUnstageablePaths(files: readonly FileStatusEntry[]): string[] {
    const paths: string[] = [];
    const seen = new Set<string>();
    for (const entry of files) {
      if (entry.repoPath.length === 0) {
        continue;
      }
      if (!isConflictedEntry(entry) && isStagedStatus(entry.indexStatus)) {
        for (const targetPath of resolveUnstagePathsForEntry(entry)) {
          if (!seen.has(targetPath)) {
            seen.add(targetPath);
            paths.push(targetPath);
          }
        }
      }
    }
    return paths;
  }

  /** 创建文件列表异步动作协调器：基于仓库代际与请求令牌隔离跨仓异步回调、按令牌精细管理 pending 并绝不显示假勾选 */
  export function createFileListActionCoordinator(
    onStateChange?: (state: FileListActionState) => void,
  ): FileListActionCoordinator {
    let generation = 1;
    let activeRepoId: string | null = null;
    let repoBound = false;
    let nextTokenSeq = 0;
    const pendingByToken = new Map<number, readonly string[]>();
    let pendingBulkToken: number | null = null;
    let pendingBulkAction: FileListBulkActionKind | null = null;
    let lastActionError: CommandError | null = null;

    const collectPendingPaths = (): string[] => {
      const seen = new Set<string>();
      const collected: string[] = [];
      for (const tokenPaths of pendingByToken.values()) {
        for (const p of tokenPaths) {
          if (!seen.has(p)) {
            seen.add(p);
            collected.push(p);
          }
        }
      }
      return collected;
    };

    const hasPendingPath = (repoPath: string): boolean => {
      if (pendingBulkAction !== null) {
        return true;
      }
      for (const tokenPaths of pendingByToken.values()) {
        if (tokenPaths.includes(repoPath)) {
          return true;
        }
      }
      return false;
    };

    const hasAnyPendingPath = (paths: readonly string[]): boolean => {
      if (pendingBulkAction !== null) {
        return true;
      }
      for (const p of paths) {
        if (hasPendingPath(p)) {
          return true;
        }
      }
      return false;
    };

    const snapshotState = (): FileListActionState => ({
      generation,
      repoId: activeRepoId,
      pendingPaths: collectPendingPaths(),
      pendingBulkAction,
      lastActionError,
      optimisticCheckboxMutated: false,
    });

    const emit = (): void => {
      onStateChange?.(snapshotState());
    };

    const resetInternal = (nextRepoId?: string | null, bindRepo = false): number => {
      generation += 1;
      if (nextRepoId !== undefined) {
        activeRepoId = nextRepoId;
        if (bindRepo) {
          repoBound = true;
        }
      }
      pendingByToken.clear();
      pendingBulkToken = null;
      pendingBulkAction = null;
      lastActionError = null;
      emit();
      return generation;
    };

    const resolveRequestRepo = (
      explicitRepoId: string | null | undefined,
    ): { valid: boolean; repoId: string | null } => {
      if (explicitRepoId === undefined) {
        return { valid: true, repoId: activeRepoId };
      }
      if (repoBound && explicitRepoId !== activeRepoId) {
        return { valid: false, repoId: explicitRepoId };
      }
      if (!repoBound && explicitRepoId !== activeRepoId) {
        if (pendingByToken.size > 0 || pendingBulkToken !== null) {
          return { valid: false, repoId: explicitRepoId };
        }
        activeRepoId = explicitRepoId;
      }
      return { valid: true, repoId: explicitRepoId };
    };

    const resolveHasRepo = (
      explicitHasRepo: boolean | undefined,
      explicitRepoId: string | null | undefined,
    ): boolean => {
      if (explicitHasRepo !== undefined) {
        return explicitHasRepo;
      }
      if (explicitRepoId !== undefined) {
        return explicitRepoId !== null && explicitRepoId.trim().length > 0;
      }
      if (repoBound) {
        return activeRepoId !== null && activeRepoId.trim().length > 0;
      }
      return true;
    };

    return {
      getState: snapshotState,

      getGeneration(): number {
        return generation;
      },

      getRepoId(): string | null {
        return activeRepoId;
      },

      setRepoId(repoId: string | null): number {
        const wasBound = repoBound;
        repoBound = true;
        if (!wasBound && repoId === activeRepoId) {
          return generation;
        }
        if (repoId !== activeRepoId) {
          return resetInternal(repoId, true);
        }
        return generation;
      },

      isPathPending(repoPath: string): boolean {
        return hasPendingPath(repoPath);
      },

      async runStageToggle(
        entry: FileStatusEntry,
        handlers: Pick<FileListActionHandlers, 'onStagePaths' | 'onUnstagePaths'>,
        options?: FileListToggleActionOptions,
      ): Promise<FileListActionResult> {
        const intent = resolveSpaceToggleAction(entry);
        const targetPaths = resolveToggleTargetPaths(entry, intent);

        const repoCheck = resolveRequestRepo(options?.repoId);
        if (!repoCheck.valid) {
          return {
            ok: false,
            skipped: true,
            stale: true,
            intent,
            paths: targetPaths,
            error: null,
          };
        }

        const runner =
          intent === 'stage' ? handlers.onStagePaths : handlers.onUnstagePaths;
        const eligibility = evaluateFileStageToggleEligibility({
          entry,
          hasRepo: resolveHasRepo(options?.hasRepo, options?.repoId),
          allowedActions: options?.allowedActions,
          isBusy: options?.isBusy ?? false,
          isPending: pendingBulkToken !== null || hasAnyPendingPath(targetPaths),
          hasHandler: Boolean(runner),
          requireSelected: options?.requireSelected ?? false,
          selectedPath: options?.selectedPath,
        });

        if (!eligibility.allowed || !runner || targetPaths.length === 0) {
          return {
            ok: false,
            skipped: true,
            stale: false,
            intent,
            paths: targetPaths,
            error: null,
          };
        }

        const requestGeneration = generation;
        const requestRepoId = repoCheck.repoId;
        const token = ++nextTokenSeq;
        pendingByToken.set(token, targetPaths);
        lastActionError = null;
        emit();

        try {
          await runner([...targetPaths]);
          if (
            requestGeneration !== generation ||
            activeRepoId !== requestRepoId ||
            !pendingByToken.has(token)
          ) {
            return {
              ok: false,
              skipped: false,
              stale: true,
              intent,
              paths: targetPaths,
              error: null,
            };
          }
          pendingByToken.delete(token);
          lastActionError = null;
          emit();
          return {
            ok: true,
            skipped: false,
            stale: false,
            intent,
            paths: targetPaths,
            error: null,
          };
        } catch (err) {
          const normalized = normalizeCommandError(err);
          if (
            requestGeneration !== generation ||
            activeRepoId !== requestRepoId ||
            !pendingByToken.has(token)
          ) {
            return {
              ok: false,
              skipped: false,
              stale: true,
              intent,
              paths: targetPaths,
              error: normalized,
            };
          }
          pendingByToken.delete(token);
          lastActionError = normalized;
          emit();
          return {
            ok: false,
            skipped: false,
            stale: false,
            intent,
            paths: targetPaths,
            error: normalized,
          };
        }
      },

      async runStageAll(
        files: readonly FileStatusEntry[],
        allowedActions: AllowedActions | undefined,
        onStageAll: FileListActionHandlers['onStageAll'],
        options?: FileListBulkActionOptions,
      ): Promise<FileListActionResult> {
        const targetPaths = getStageablePaths(files);
        const repoCheck = resolveRequestRepo(options?.repoId);
        if (!repoCheck.valid) {
          return {
            ok: false,
            skipped: true,
            stale: true,
            intent: 'stage_all',
            paths: targetPaths,
            error: null,
          };
        }

        const hasRepo = resolveHasRepo(options?.hasRepo, options?.repoId);
        const allowed = allowedActions ? allowedActions.canStage : targetPaths.length > 0;

        if (
          !hasRepo ||
          options?.isBusy === true ||
          !allowed ||
          targetPaths.length === 0 ||
          pendingBulkToken !== null ||
          pendingByToken.size > 0 ||
          !onStageAll
        ) {
          return {
            ok: false,
            skipped: true,
            stale: false,
            intent: 'stage_all',
            paths: targetPaths,
            error: null,
          };
        }

        const requestGeneration = generation;
        const requestRepoId = repoCheck.repoId;
        const token = ++nextTokenSeq;
        pendingBulkToken = token;
        pendingBulkAction = 'stage_all';
        pendingByToken.set(token, targetPaths);
        lastActionError = null;
        emit();

        try {
          await onStageAll([...targetPaths]);
          if (
            requestGeneration !== generation ||
            activeRepoId !== requestRepoId ||
            pendingBulkToken !== token ||
            !pendingByToken.has(token)
          ) {
            return {
              ok: false,
              skipped: false,
              stale: true,
              intent: 'stage_all',
              paths: targetPaths,
              error: null,
            };
          }
          pendingByToken.delete(token);
          pendingBulkToken = null;
          pendingBulkAction = null;
          lastActionError = null;
          emit();
          return {
            ok: true,
            skipped: false,
            stale: false,
            intent: 'stage_all',
            paths: targetPaths,
            error: null,
          };
        } catch (err) {
          const normalized = normalizeCommandError(err);
          if (
            requestGeneration !== generation ||
            activeRepoId !== requestRepoId ||
            pendingBulkToken !== token ||
            !pendingByToken.has(token)
          ) {
            return {
              ok: false,
              skipped: false,
              stale: true,
              intent: 'stage_all',
              paths: targetPaths,
              error: normalized,
            };
          }
          pendingByToken.delete(token);
          pendingBulkToken = null;
          pendingBulkAction = null;
          lastActionError = normalized;
          emit();
          return {
            ok: false,
            skipped: false,
            stale: false,
            intent: 'stage_all',
            paths: targetPaths,
            error: normalized,
          };
        }
      },

      async runUnstageAll(
        files: readonly FileStatusEntry[],
        allowedActions: AllowedActions | undefined,
        onUnstageAll: FileListActionHandlers['onUnstageAll'],
        options?: FileListBulkActionOptions,
      ): Promise<FileListActionResult> {
        const targetPaths = getUnstageablePaths(files);
        const repoCheck = resolveRequestRepo(options?.repoId);
        if (!repoCheck.valid) {
          return {
            ok: false,
            skipped: true,
            stale: true,
            intent: 'unstage_all',
            paths: targetPaths,
            error: null,
          };
        }

        const hasRepo = resolveHasRepo(options?.hasRepo, options?.repoId);
        const allowed = allowedActions
          ? allowedActions.canUnstage
          : targetPaths.length > 0;

        if (
          !hasRepo ||
          options?.isBusy === true ||
          !allowed ||
          targetPaths.length === 0 ||
          pendingBulkToken !== null ||
          pendingByToken.size > 0 ||
          !onUnstageAll
        ) {
          return {
            ok: false,
            skipped: true,
            stale: false,
            intent: 'unstage_all',
            paths: targetPaths,
            error: null,
          };
        }

        const requestGeneration = generation;
        const requestRepoId = repoCheck.repoId;
        const token = ++nextTokenSeq;
        pendingBulkToken = token;
        pendingBulkAction = 'unstage_all';
        pendingByToken.set(token, targetPaths);
        lastActionError = null;
        emit();

        try {
          await onUnstageAll([...targetPaths]);
          if (
            requestGeneration !== generation ||
            activeRepoId !== requestRepoId ||
            pendingBulkToken !== token ||
            !pendingByToken.has(token)
          ) {
            return {
              ok: false,
              skipped: false,
              stale: true,
              intent: 'unstage_all',
              paths: targetPaths,
              error: null,
            };
          }
          pendingByToken.delete(token);
          pendingBulkToken = null;
          pendingBulkAction = null;
          lastActionError = null;
          emit();
          return {
            ok: true,
            skipped: false,
            stale: false,
            intent: 'unstage_all',
            paths: targetPaths,
            error: null,
          };
        } catch (err) {
          const normalized = normalizeCommandError(err);
          if (
            requestGeneration !== generation ||
            activeRepoId !== requestRepoId ||
            pendingBulkToken !== token ||
            !pendingByToken.has(token)
          ) {
            return {
              ok: false,
              skipped: false,
              stale: true,
              intent: 'unstage_all',
              paths: targetPaths,
              error: normalized,
            };
          }
          pendingByToken.delete(token);
          pendingBulkToken = null;
          pendingBulkAction = null;
          lastActionError = normalized;
          emit();
          return {
            ok: false,
            skipped: false,
            stale: false,
            intent: 'unstage_all',
            paths: targetPaths,
            error: normalized,
          };
        }
      },

      clearError(): void {
        lastActionError = null;
        emit();
      },

      reset(nextRepoId?: string | null): void {
        resetInternal(nextRepoId, nextRepoId !== undefined);
      },
    };
  }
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
