// 提交详情视图派生计算与文件列表键盘导航纯逻辑
import type { CommitDetailResponse, CommitFileEntry } from '$lib/ipc_m11';
import type {
  CommitDetailsState,
  DiffViewMode,
} from './commit-details-types';

/** 解析当前生效的父节点 OID 选中态 */
export function resolveCommitDetailsSelectedParentOid(
  activeDetail: CommitDetailResponse | null,
  controllerState: CommitDetailsState | null,
): string | null {
  if (activeDetail === null) {
    return null;
  }
  if (controllerState !== null) {
    return controllerState.selectedParentOid ?? activeDetail.selectedParentOid ?? null;
  }
  return activeDetail.selectedParentOid ?? null;
}

/** 解析当前生效的变更文件选中路径 */
export function resolveCommitDetailsSelectedFilePath(params: {
  controllerState: CommitDetailsState | null;
  activeDetail: CommitDetailResponse | null;
  localSelectedFilePath: string | null;
}): string | null {
  const { controllerState, activeDetail, localSelectedFilePath } = params;
  if (controllerState !== null) {
    return controllerState.selectedFilePath;
  }
  if (activeDetail === null) {
    return null;
  }
  if (
    localSelectedFilePath !== null &&
    activeDetail.files.some((file) => file.repoPath === localSelectedFilePath)
  ) {
    return localSelectedFilePath;
  }
  return activeDetail.files[0]?.repoPath ?? null;
}

/** 解析当前生效 Diff 视图模式（受控优先，非受控回落本地状态） */
export function resolveCommitDetailsViewMode(params: {
  isControlled: boolean;
  viewMode: DiffViewMode | undefined;
  localViewMode: DiffViewMode;
}): DiffViewMode {
  return params.isControlled
    ? (params.viewMode ?? 'unified')
    : (params.viewMode ?? params.localViewMode);
}

/** 解析当前生效忽略空白开关（受控优先，否则读取控制器或本地状态） */
export function resolveCommitDetailsIgnoreWhitespace(params: {
  isControlled: boolean;
  ignoreWhitespace: boolean | undefined;
  controllerState: CommitDetailsState | null;
  localIgnoreWhitespace: boolean;
}): boolean {
  if (params.isControlled) {
    return params.ignoreWhitespace ?? false;
  }
  return params.controllerState !== null
    ? params.controllerState.ignoreWhitespace
    : params.localIgnoreWhitespace;
}

/** 判断提交者与作者是否不同（决定 Committer 标签展示） */
export function hasDistinctCommitCommitter(
  detail: CommitDetailResponse | null,
): boolean {
  return (
    detail !== null &&
    (detail.committerName !== detail.authorName ||
      detail.committerEmail !== detail.authorEmail ||
      detail.committerTimestampSec !== detail.authorTimestampSec)
  );
}

/** 解析变更文件列表键盘导航目标文件（ArrowUp/Down、Home/End，忽略修饰键） */
export function resolveCommitFileListKeyboardTarget(
  files: readonly CommitFileEntry[],
  activeSelectedFilePath: string | null,
  event: KeyboardEvent,
): CommitFileEntry | null {
  if (files.length === 0) {
    return null;
  }
  if (event.metaKey || event.ctrlKey || event.altKey || event.defaultPrevented) {
    return null;
  }
  const currentIndex =
    activeSelectedFilePath !== null
      ? files.findIndex((item) => item.repoPath === activeSelectedFilePath)
      : -1;

  let nextIndex = -1;
  if (event.key === 'ArrowDown') {
    nextIndex = Math.min(files.length - 1, currentIndex < 0 ? 0 : currentIndex + 1);
  } else if (event.key === 'ArrowUp') {
    nextIndex = currentIndex < 0 ? files.length - 1 : Math.max(0, currentIndex - 1);
  } else if (event.key === 'Home') {
    nextIndex = 0;
  } else if (event.key === 'End') {
    nextIndex = files.length - 1;
  }

  return nextIndex >= 0 ? (files[nextIndex] ?? null) : null;
}
