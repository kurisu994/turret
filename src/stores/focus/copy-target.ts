// 复制范围判定与侧边栏引用名规范化辅助

import { EXPLICIT_COPYABLE_SIDEBAR_REF_KINDS } from './constants';
import type {
  CopyTarget,
  CopyTargetStateInput,
  SidebarSelectionItem,
} from './types';

/**
 * 严格遵循冻结契约 src/lib/actions.ts 中 edit.copy 的作用域定义（text_input / diff_viewer / commit_list）判定复制目标。
 * 侧边栏（sidebar）与文件列表（file_list / working_copy）绝不越界劫持 edit.copy。
 */
export function resolveCopyTargetFromState(state: CopyTargetStateInput): CopyTarget {
  if (state.isTextInputFocused || state.activeScope === 'text_input') {
    return {
      kind: 'text_selection',
      value: state.selectedText,
      nativeFirst: true,
    };
  }

  if (state.activeScope === 'diff_viewer') {
    if (state.selectedDiffLines.length === 0) {
      return { kind: 'none', value: '', nativeFirst: false };
    }
    const items = [...state.selectedDiffLines];
    return {
      kind: 'diff_lines',
      value: items.join('\n'),
      items,
      nativeFirst: false,
    };
  }

  if (state.activeScope === 'commit_list') {
    if (state.selectedCommitDetailsText.length === 0) {
      return { kind: 'none', value: '', nativeFirst: false };
    }
    return {
      kind: 'commit_details',
      value: state.selectedCommitDetailsText,
      nativeFirst: false,
    };
  }

  return { kind: 'none', value: '', nativeFirst: false };
}

/** 独立的文件路径复制辅助函数（用于右键菜单“复制路径”等明确动作，不劫持 edit.copy 也不变更选中态） */
export function resolveExplicitFilePathsCopy(paths: readonly string[]): string | null {
  const normalized = paths.map((p) => p.trim()).filter((p) => p.length > 0);
  return normalized.length > 0 ? normalized.join('\n') : null;
}

/** 独立的侧边栏 Git 引用名复制辅助函数（仅接受真实引用项，拒绝 Working Copy / 分区 / 文件夹 / 占位项，不变更选中态） */
export function resolveExplicitSidebarRefCopy(
  item: SidebarSelectionItem | null,
): string | null {
  if (item === null || !EXPLICIT_COPYABLE_SIDEBAR_REF_KINDS.has(item.kind)) {
    return null;
  }
  const value = item.copyText.trim();
  return value.length > 0 ? value : null;
}

/** 规范化远端分支引用名称，统一去除重复的 `refs/remotes/<remote>/` 或 `<remote>/` 前缀以消除重复键冲突 */
export function normalizeRemoteBranchRef(
  remoteName: string,
  rawBranch: string,
): { displayLabel: string; fullRef: string } | null {
  const trimmedRemote = remoteName.trim();
  const trimmedBranch = rawBranch.trim();
  if (trimmedRemote.length === 0 || trimmedBranch.length === 0) {
    return null;
  }

  const fullRefsPrefix = `refs/remotes/${trimmedRemote}/`;
  const shortRemotePrefix = `${trimmedRemote}/`;

  let relativeBranch = trimmedBranch;
  if (relativeBranch.startsWith(fullRefsPrefix)) {
    relativeBranch = relativeBranch.slice(fullRefsPrefix.length);
  } else if (relativeBranch.startsWith(shortRemotePrefix)) {
    relativeBranch = relativeBranch.slice(shortRemotePrefix.length);
  }

  const normalizedSegments = relativeBranch
    .split('/')
    .map((seg) => seg.trim())
    .filter((seg) => seg.length > 0);
  if (normalizedSegments.length === 0) {
    return null;
  }

  const displayLabel = normalizedSegments.join('/');
  return {
    displayLabel,
    fullRef: `${trimmedRemote}/${displayLabel}`,
  };
}
