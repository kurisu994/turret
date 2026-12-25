// Working Copy 文件列表目录级三态勾选聚合、路径解析与能力判定纯逻辑
import type { AllowedActions, FileStatusEntry } from '$lib/ipc';
import {
  computeCheckboxState,
  isConflictedEntry,
  isStagedStatus,
  isUnstagedStatus,
  resolveUnstagePathsForEntry,
  type FileCheckboxState,
  type FileStageToggleDisableReason,
  type FileStageToggleEligibility,
  type FileToggleIntent,
} from './fileListModel';

/** 目录节点的暂存汇总与三态勾选摘要 */
export interface DirectoryStageSummary {
  /** 目录聚合三态（checked=全部已全量暂存 / indeterminate=部分已暂存 / unchecked=全部未暂存） */
  checkboxState: FileCheckboxState;
  /** 本次将纳入提交的文件数（全暂存 + 部分暂存的非冲突文件） */
  stagedCount: number;
  /** 仍含工作区未暂存改动的文件数（含未跟踪及部分暂存文件的工作区改动，冲突文件单独计数） */
  unstagedCount: number;
  /** 目录下点击目录复选框执行暂存时的精确目标路径集合（按去重顺序） */
  stageablePaths: readonly string[];
  /** 目录下点击目录复选框执行取消暂存时的精确目标路径集合（保留 Renamed 的 [oldPath, repoPath] 语义） */
  unstageablePaths: readonly string[];
}

/** 目录级三态切换资格判定输入 */
export interface DirectoryStageToggleEligibilityInput {
  dirPath: string;
  checkboxState: FileCheckboxState;
  stageablePaths: readonly string[];
  unstageablePaths: readonly string[];
  hasRepo: boolean;
  allowedActions?: AllowedActions;
  isBusy?: boolean;
  isPending?: boolean;
  hasStageHandler?: boolean;
  hasUnstageHandler?: boolean;
}

/** 计算目录下所有文件的聚合三态（全选 / 半选 / 未选），严格反映真实 staged / unstaged 状态 */
export function computeDirectoryCheckboxState(
  entries: readonly FileStatusEntry[],
): FileCheckboxState {
  const validEntries = entries.filter((entry) => entry.repoPath.length > 0);
  if (validEntries.length === 0) {
    return 'unchecked';
  }

  let checkedCount = 0;
  let hasAnyStagedOrPartial = false;

  for (const entry of validEntries) {
    const state = computeCheckboxState(entry);
    if (state === 'checked') {
      checkedCount += 1;
      hasAnyStagedOrPartial = true;
    } else if (state === 'indeterminate') {
      hasAnyStagedOrPartial = true;
    }
  }

  if (checkedCount === validEntries.length) {
    return 'checked';
  }
  if (hasAnyStagedOrPartial) {
    return 'indeterminate';
  }
  return 'unchecked';
}

/** 汇总目录下全部叶子文件的暂存计数、可暂存/可取消暂存路径及聚合三态 */
export function summarizeDirectoryEntries(
  entries: readonly FileStatusEntry[],
): DirectoryStageSummary {
  const validEntries = entries.filter((entry) => entry.repoPath.length > 0);
  const checkboxState = computeDirectoryCheckboxState(validEntries);

  let stagedCount = 0;
  let unstagedCount = 0;
  const stageablePaths: string[] = [];
  const stageableSeen = new Set<string>();
  const unstageablePaths: string[] = [];
  const unstageableSeen = new Set<string>();

  for (const entry of validEntries) {
    const conflicted = isConflictedEntry(entry);
    if (!conflicted && isStagedStatus(entry.indexStatus)) {
      stagedCount += 1;
      for (const targetPath of resolveUnstagePathsForEntry(entry)) {
        if (!unstageableSeen.has(targetPath)) {
          unstageableSeen.add(targetPath);
          unstageablePaths.push(targetPath);
        }
      }
    }
    if (!conflicted && isUnstagedStatus(entry.worktreeStatus)) {
      unstagedCount += 1;
    }
    if (computeCheckboxState(entry) !== 'checked' && !stageableSeen.has(entry.repoPath)) {
      stageableSeen.add(entry.repoPath);
      stageablePaths.push(entry.repoPath);
    }
  }

  return {
    checkboxState,
    stagedCount,
    unstagedCount,
    stageablePaths,
    unstageablePaths,
  };
}

/** 裁决点击目录三态复选框的目标写意图：全选 -> 取消暂存该目录，半选/未选 -> 暂存该目录剩余可暂存文件 */
export function resolveDirectoryToggleIntent(
  checkboxState: FileCheckboxState,
): FileToggleIntent {
  return checkboxState === 'checked' ? 'unstage' : 'stage';
}

/** 解析点击目录复选框时应传递的精确路径列表 */
export function resolveDirectoryToggleTargetPaths(
  checkboxState: FileCheckboxState,
  stageablePaths: readonly string[],
  unstageablePaths: readonly string[],
): string[] {
  const intent = resolveDirectoryToggleIntent(checkboxState);
  return intent === 'unstage' ? [...unstageablePaths] : [...stageablePaths];
}

/** 统一校验目录级三态勾选/取消勾选的能力、在途态与处理器可用性 */
export function evaluateDirectoryStageToggleEligibility(
  input: DirectoryStageToggleEligibilityInput,
): FileStageToggleEligibility {
  const intent = resolveDirectoryToggleIntent(input.checkboxState);
  const targetPaths = resolveDirectoryToggleTargetPaths(
    input.checkboxState,
    input.stageablePaths,
    input.unstageablePaths,
  );

  if (input.dirPath.length === 0 || targetPaths.length === 0) {
    const reason: FileStageToggleDisableReason =
      input.dirPath.length === 0
        ? 'empty_path'
        : intent === 'stage'
          ? 'cannot_stage'
          : 'cannot_unstage';
    return { allowed: false, intent, reason };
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
  if (input.allowedActions !== undefined) {
    if (intent === 'stage' && !input.allowedActions.canStage) {
      return { allowed: false, intent, reason: 'cannot_stage' };
    }
    if (intent === 'unstage' && !input.allowedActions.canUnstage) {
      return { allowed: false, intent, reason: 'cannot_unstage' };
    }
  }
  const hasHandler =
    intent === 'stage' ? input.hasStageHandler : input.hasUnstageHandler;
  if (hasHandler === false) {
    return { allowed: false, intent, reason: 'no_handler' };
  }
  return { allowed: true, intent, reason: null };
}

/** 生成目录三态复选框的无障碍动作标签（含冲突文件且执行暂存时显式提醒冲突解决语义） */
export function getDirectoryCheckboxActionLabel(
  dirPath: string,
  checkboxState: FileCheckboxState,
  targetCount: number,
  conflictCount = 0,
): string {
  if (checkboxState === 'checked') {
    return `取消暂存目录 ${dirPath} 下的全部 ${targetCount} 个文件`;
  }
  const conflictSuffix =
    conflictCount > 0
      ? `（含 ${conflictCount} 个冲突文件，暂存将标记冲突已解决）`
      : '';
  if (checkboxState === 'indeterminate') {
    return `暂存目录 ${dirPath} 下剩余 ${targetCount} 个未暂存文件${conflictSuffix}`;
  }
  return `暂存目录 ${dirPath} 下的全部 ${targetCount} 个文件${conflictSuffix}`;
}
