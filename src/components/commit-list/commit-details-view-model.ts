// 提交详情视图派生计算、SHA 复制反馈、文件按需展开状态机、特殊类型提示与键盘导航纯逻辑
import type { DiffResponse } from '$lib/ipc';
import type { CommitDetailResponse, CommitFileEntry } from '$lib/ipc_m11';
import {
  evaluateLargeDiffSummary,
  isCompoundPureMetadataDiff,
  isPureMetadataDiff,
} from '../diff-viewer/diffViewerModel';
import { normalizeCommitOid } from './commit-list-refs';
import type {
  CommitDetailsState,
  DiffViewMode,
} from './commit-details-types';

/** 提交正文默认触发折叠保护的最小行数阈值 */
export const COMMIT_BODY_COLLAPSE_LINE_THRESHOLD = 6;

/** 提交正文默认触发折叠保护的最小字符数阈值 */
export const COMMIT_BODY_COLLAPSE_CHAR_THRESHOLD = 360;

/** SHA 复制反馈状态枚举 */
export type CommitShaCopyStatus = 'idle' | 'copied' | 'failed';

/** SHA 复制反馈展示快照 */
export interface CommitShaCopyFeedback {
  status: CommitShaCopyStatus;
  sha: string | null;
  message: string;
}

/** 变更文件行特殊类型提示 */
export interface CommitFileKindHint {
  kind: 'binary' | 'image' | 'mode_only' | 'rename_only' | 'type_changed' | 'large';
  label: string;
}

/** 变更文件按需展开/收起列表键盘交互动作 */
export type CommitFileListKeyAction =
  | { type: 'none' }
  | { type: 'select'; file: CommitFileEntry }
  | { type: 'toggle_expand'; file: CommitFileEntry };

/** 变更文件按需展开/收起交互状态机（按选定文件路径与展开标志驱动） */
export interface CommitFileExpandState {
  /** 当前选中的文件路径 */
  selectedFilePath: string | null;
  /** 当前选中文件的 Diff 视图是否处于展开状态 */
  isExpanded: boolean;
}

/** 创建空闲态 SHA 复制反馈 */
export function createIdleShaCopyFeedback(): CommitShaCopyFeedback {
  return {
    status: 'idle',
    sha: null,
    message: '',
  };
}

/** 创建复制成功态 SHA 反馈 */
export function createCopiedShaFeedback(sha: string): CommitShaCopyFeedback {
  const shortSha = sha.trim().slice(0, 7);
  return {
    status: 'copied',
    sha,
    message: shortSha.length > 0 ? `已复制完整提交 SHA（${shortSha}）` : '已复制完整提交 SHA',
  };
}

/** 创建复制失败回退态 SHA 反馈 */
export function createFailedShaCopyFeedback(sha: string): CommitShaCopyFeedback {
  return {
    status: 'failed',
    sha,
    message: '剪贴板不可用，请手动选中完整 SHA 复制',
  };
}

/**
 * 解析当前提交可见的 SHA 复制反馈：
 * 严格绑定当前提交 OID，切换提交时即使定时器尚未触发也绝不残留上一条提交的复制提示。
 */
export function resolveVisibleShaCopyFeedback(
  feedback: CommitShaCopyFeedback,
  currentCommitOid: string | null | undefined,
): CommitShaCopyFeedback {
  if (
    feedback.status === 'idle' ||
    feedback.sha === null ||
    typeof currentCommitOid !== 'string' ||
    currentCommitOid.trim().length === 0
  ) {
    return createIdleShaCopyFeedback();
  }
  if (normalizeCommitOid(feedback.sha) !== normalizeCommitOid(currentCommitOid)) {
    return createIdleShaCopyFeedback();
  }
  return feedback;
}

/** 判断提交正文是否较长需要提供折叠/展开入口以防挤压 Diff 空间 */
export function shouldCollapseCommitBody(body: string | null | undefined): boolean {
  if (typeof body !== 'string' || body.length === 0) {
    return false;
  }
  if (body.length >= COMMIT_BODY_COLLAPSE_CHAR_THRESHOLD) {
    return true;
  }
  const lineCount = body.split(/\r?\n/).length;
  return lineCount > COMMIT_BODY_COLLAPSE_LINE_THRESHOLD;
}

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

/** 判断提交者与作者是否不同（姓名、邮箱、提交时间任一不同即需独立分层展示 Committer） */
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

/**
 * 解析变更文件行的特殊类型提示（不凭扩展名盲猜）：
 * - 优先结合当前已加载且路径匹配的 `activeDiff` 判定图片、仅权限、纯重命名、二进制或分片大差异；
 * - 未加载 Diff 时依据 `CommitFileEntry` 的二进制统计缺失、TypeChanged 或 0 增删重命名给出提示。
 */
export function resolveCommitFileKindHint(
  file: CommitFileEntry,
  activeDiff?: DiffResponse | null,
): CommitFileKindHint | null {
  const matchedDiff =
    activeDiff !== undefined &&
    activeDiff !== null &&
    activeDiff.repoPath === file.repoPath
      ? activeDiff
      : null;

  if (matchedDiff !== null) {
    if (matchedDiff.kind === 'Image') {
      return { kind: 'image', label: '图片' };
    }
    if (isCompoundPureMetadataDiff(matchedDiff)) {
      return { kind: 'mode_only', label: '重命名·权限' };
    }
    if (isPureMetadataDiff(matchedDiff)) {
      return matchedDiff.kind === 'ModeOnly'
        ? { kind: 'mode_only', label: '仅权限' }
        : { kind: 'rename_only', label: '纯重命名' };
    }
    if (matchedDiff.kind === 'Binary') {
      return { kind: 'binary', label: '二进制' };
    }
    if (evaluateLargeDiffSummary(matchedDiff).isLarge) {
      return { kind: 'large', label: '分片大差异' };
    }
  }

  if (file.additions === null && file.deletions === null) {
    return { kind: 'binary', label: '二进制' };
  }
  if (file.status === 'TypeChanged') {
    return { kind: 'type_changed', label: '类型变更' };
  }
  if (
    file.status === 'Renamed' &&
    file.additions === 0 &&
    file.deletions === 0
  ) {
    return { kind: 'rename_only', label: '纯重命名' };
  }
  return null;
}

/**
 * 计算点击文件行后的按需展开/收起下一状态：
 * - 点击另一文件：切换选中并自动展开该文件 Diff；
 * - 再次点击当前已选中的文件：按需切换展开/收起。
 */
export function transitionCommitFileExpandOnClick(
  current: CommitFileExpandState,
  clickedRepoPath: string,
): CommitFileExpandState {
  if (current.selectedFilePath === clickedRepoPath) {
    return {
      selectedFilePath: clickedRepoPath,
      isExpanded: !current.isExpanded,
    };
  }
  return {
    selectedFilePath: clickedRepoPath,
    isExpanded: true,
  };
}

/** 计算通过键盘 Enter / Space 切换展开状态或导航切换文件后的下一状态 */
export function transitionCommitFileExpandOnKeyAction(
  current: CommitFileExpandState,
  action: CommitFileListKeyAction,
): CommitFileExpandState {
  if (action.type === 'none') {
    return current;
  }
  if (action.type === 'select') {
    return {
      selectedFilePath: action.file.repoPath,
      isExpanded: true,
    };
  }
  return transitionCommitFileExpandOnClick(current, action.file.repoPath);
}

/** 解析变更文件列表完整键盘操作（ArrowUp/Down、Home/End 选择文件，Enter/Space 切换展开/收起，忽略修饰键） */
export function resolveCommitFileListKeyAction(
  files: readonly CommitFileEntry[],
  activeSelectedFilePath: string | null,
  event: Pick<
    KeyboardEvent,
    'key' | 'metaKey' | 'ctrlKey' | 'altKey' | 'defaultPrevented'
  >,
): CommitFileListKeyAction {
  if (files.length === 0) {
    return { type: 'none' };
  }
  if (event.metaKey || event.ctrlKey || event.altKey || event.defaultPrevented) {
    return { type: 'none' };
  }

  const currentIndex =
    activeSelectedFilePath !== null
      ? files.findIndex((item) => item.repoPath === activeSelectedFilePath)
      : -1;

  if (event.key === 'Enter' || event.key === ' ' || event.key === 'Spacebar') {
    const target = currentIndex >= 0 ? files[currentIndex] : files[0];
    return target !== undefined
      ? { type: 'toggle_expand', file: target }
      : { type: 'none' };
  }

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

  if (nextIndex >= 0 && files[nextIndex] !== undefined) {
    return { type: 'select', file: files[nextIndex] };
  }
  return { type: 'none' };
}

/** 解析变更文件列表键盘导航目标文件（兼容保留原导出签名，仅返回方向键/Home/End 目标） */
export function resolveCommitFileListKeyboardTarget(
  files: readonly CommitFileEntry[],
  activeSelectedFilePath: string | null,
  event: KeyboardEvent,
): CommitFileEntry | null {
  const action = resolveCommitFileListKeyAction(files, activeSelectedFilePath, event);
  return action.type === 'select' ? action.file : null;
}
