import type { FileStatusEntry } from '$lib/ipc';
import type { KeyboardEventLike } from '$stores/focus.svelte';
import {
  isStagedStatus,
  isConflictedEntry,
  computeCheckboxState,
  resolveSpaceToggleAction,
  resolveUnstagePathsForEntry,
  evaluateFileStageToggleEligibility,
  normalizeDisplaySegments,
  formatFileDisplayLabel,
} from './fileListModel';
import {
  evaluateDirectoryStageToggleEligibility,
  resolveDirectoryToggleTargetPaths,
  summarizeDirectoryEntries,
} from './fileListDirModel';
import type {
  FileListViewMode,
  FileTreeDirNode,
  FileTreeFileNode,
  FileTreeNode,
  FileListVisibleRow,
  ScrollAnchorSnapshot,
  FileListKeyAction,
  ResolveFileListKeyActionOptions,
} from './fileListModel';

export function compareLexicographically(a: string, b: string): number {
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

export interface InternalDirBuilder {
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
  ): {
    nodes: FileTreeNode[];
    fileCount: number;
    conflictCount: number;
    leafEntries: FileStatusEntry[];
  } {
    const sortedDirs = [...node.dirs.values()].sort((left, right) =>
      compareLexicographically(left.name, right.name),
    );
    const dirNodes: FileTreeDirNode[] = [];
    const collectedLeafEntries: FileStatusEntry[] = [];
    let totalFiles = 0;
    let totalConflicts = 0;

    for (const dir of sortedDirs) {
      const sub = finalize(dir, depth + 1);
      const summary = summarizeDirectoryEntries(sub.leafEntries);
      totalFiles += sub.fileCount;
      totalConflicts += sub.conflictCount;
      collectedLeafEntries.push(...sub.leafEntries);
      dirNodes.push({
        kind: 'dir',
        id: `dir:${dir.dirPath}`,
        name: dir.name,
        dirPath: dir.dirPath,
        depth,
        children: sub.nodes,
        fileCount: sub.fileCount,
        conflictCount: sub.conflictCount,
        checkboxState: summary.checkboxState,
        stagedCount: summary.stagedCount,
        unstagedCount: summary.unstagedCount,
        stageablePaths: summary.stageablePaths,
        unstageablePaths: summary.unstageablePaths,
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
        collectedLeafEntries.push(entry);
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
      leafEntries: collectedLeafEntries,
    };
  }

  return finalize(root, 0).nodes;
}

export function isDirCollapsed(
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
          checkboxState: node.checkboxState,
          stagedCount: node.stagedCount,
          unstagedCount: node.unstagedCount,
          stageablePaths: node.stageablePaths,
          unstageablePaths: node.unstageablePaths,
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

    // 树形视图目录行 Space：经目录三态资格门控后触发目录级暂存/取消暂存，与 ArrowLeft/ArrowRight/Enter 折叠展开互不冲突
    const targetPaths = resolveDirectoryToggleTargetPaths(
      currentRow.checkboxState,
      currentRow.stageablePaths,
      currentRow.unstageablePaths,
    );
    const isPendingOption = options?.isPending;
    const dirPending =
      typeof isPendingOption === 'function'
        ? targetPaths.some((targetPath) => isPendingOption(targetPath))
        : (isPendingOption ?? false);
    const dirEligibility = evaluateDirectoryStageToggleEligibility({
      dirPath: currentRow.dirPath,
      checkboxState: currentRow.checkboxState,
      stageablePaths: currentRow.stageablePaths,
      unstageablePaths: currentRow.unstageablePaths,
      hasRepo: options?.hasRepo ?? true,
      allowedActions: options?.allowedActions,
      isBusy: options?.isBusy ?? false,
      isPending: dirPending,
      hasStageHandler: options?.hasStageHandler,
      hasUnstageHandler: options?.hasUnstageHandler,
    });
    if (!dirEligibility.allowed) {
      return { type: 'none' };
    }
    return {
      type: 'toggle_dir_stage',
      row: currentRow,
      intent: dirEligibility.intent,
    };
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
