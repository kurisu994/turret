import type { DiffBasis, FileChangeStatus, FileStatusEntry } from '$lib/ipc';

// 选中文件切换目标路径与快照刷新后的 Diff 基准同步纯函数。
// 以下三项判定与 FileList.svelte 的公开纯逻辑保持同一口径（TS 模块无法直接命名导入 .svelte 导出）。

/** 判断 indexStatus 是否代表非冲突的有效已暂存变更 */
function isStagedStatus(status: FileChangeStatus): boolean {
  return status !== 'Unmodified' && status !== 'Untracked' && status !== 'Conflicted';
}

/** 判断 worktreeStatus 是否代表非冲突的有效未暂存工作区变更 */
function isUnstagedStatus(status: FileChangeStatus): boolean {
  return status !== 'Unmodified' && status !== 'Conflicted';
}

/** 判断文件条目是否处于冲突状态 */
function isConflictedEntry(entry: FileStatusEntry): boolean {
  return (
    entry.isConflicted ||
    entry.indexStatus === 'Conflicted' ||
    entry.worktreeStatus === 'Conflicted'
  );
}

/** 裁决 Space/复选框点击的目标写动作：半选 -> 暂存全量，全选 -> 取消暂存，未选/未跟踪/冲突 -> 暂存 */
function resolveSpaceToggleAction(entry: FileStatusEntry): 'stage' | 'unstage' {
  const hasStaged = isStagedStatus(entry.indexStatus);
  const hasUnstaged = isUnstagedStatus(entry.worktreeStatus);
  const checkboxState = isConflictedEntry(entry)
    ? 'unchecked'
    : hasStaged && hasUnstaged
      ? 'indeterminate'
      : hasStaged
        ? 'checked'
        : 'unchecked';
  return checkboxState === 'checked' ? 'unstage' : 'stage';
}

/** 计算单文件 Space 或复选框触发写动作的目标路径列表 */
function resolveToggleTargetPaths(
  entry: FileStatusEntry,
  intent: 'stage' | 'unstage' = resolveSpaceToggleAction(entry),
): string[] {
  if (entry.repoPath.length === 0) {
    return [];
  }
  if (intent === 'unstage') {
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
  }
  return [entry.repoPath];
}

  /**
   * 解析选中文件执行 Stage / Unstage 切换时的意图与目标路径列表（10F P0-N01 / 10I P0-12）：
   * - 严格复用 FileList.svelte 的 resolveSpaceToggleAction / resolveToggleTargetPaths 语义；
   * - 执行 Stage（含已暂存重命名且新路径有工作区未暂存改动的半选状态）时仅传 [entry.repoPath]，绝不传 [oldPath, newPath]；
   * - 仅在执行 Unstage 且条目为已暂存重命名（indexStatus === 'Renamed' 且存在非空且不同的 oldPath）时才传 [oldPath, entry.repoPath]。
   */
  export function resolveSelectedFileTogglePaths(
    entry: FileStatusEntry,
  ): { intent: 'stage' | 'unstage'; paths: string[] } {
    const intent = resolveSpaceToggleAction(entry);
    const paths = resolveToggleTargetPaths(entry, intent);
    return { intent, paths };
  }

  /**
   * 每次应用仓库快照后同步选中文件与 Diff 对比基准（P1-04）：
   * - 若选中文件仅在 Staged 侧存在改动，自动切换至 Staged；
   * - 若仅在 Unstaged 侧存在改动，自动切换至 Unstaged；
   * - 若双侧同时存在改动（半选），保留用户当前基准选择。
   */
  export function resolveFileAndDiffBasisAfterSnapshot(params: {
    files: readonly FileStatusEntry[];
    currentSelectedPath: string | null;
    currentBasis: DiffBasis;
    switchedRepo: boolean;
  }): { selectedPath: string | null; diffBasis: DiffBasis } {
    const { files, currentSelectedPath, currentBasis, switchedRepo } = params;

    let selectedPath: string | null;
    if (switchedRepo) {
      selectedPath = files[0]?.repoPath ?? null;
    } else if (
      currentSelectedPath !== null &&
      files.some((entry) => entry.repoPath === currentSelectedPath)
    ) {
      selectedPath = currentSelectedPath;
    } else {
      selectedPath = files[0]?.repoPath ?? null;
    }

    if (selectedPath === null) {
      return { selectedPath: null, diffBasis: currentBasis };
    }

    const entry = files.find((item) => item.repoPath === selectedPath) ?? null;
    if (entry === null) {
      return { selectedPath, diffBasis: currentBasis };
    }

    const hasStaged = isStagedStatus(entry.indexStatus);
    const hasUnstaged = isUnstagedStatus(entry.worktreeStatus);

    if (hasStaged && !hasUnstaged) {
      return { selectedPath, diffBasis: 'Staged' };
    }
    if (hasUnstaged && !hasStaged) {
      return { selectedPath, diffBasis: 'Unstaged' };
    }
    return { selectedPath, diffBasis: currentBasis };
  }
