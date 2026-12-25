// 提交历史视图派生状态纯函数：repo/ref/选中解析与虚拟窗口总量计算
import type { CommitSummaryEntry } from '$lib/ipc_m11';
import { normalizeCommitOid } from './commit-list-refs';
import type { CommitListState } from './commit-list-types';

/** 解析当前生效仓库 ID（受控 prop 优先，否则读取控制器快照） */
export function resolveCommitListEffectiveRepoId(
  repoId: string | null | undefined,
  controllerState: CommitListState | null,
): string | null {
  if (repoId !== undefined) {
    return typeof repoId === 'string' && repoId.trim().length > 0
      ? repoId.trim()
      : null;
  }
  return controllerState?.repoId ?? null;
}

/** 解析当前生效提交条目列表（受控 entries 优先） */
export function resolveCommitListActiveEntries(
  entries: readonly CommitSummaryEntry[] | undefined,
  controllerState: CommitListState | null,
): readonly CommitSummaryEntry[] {
  return entries !== undefined ? entries : (controllerState?.entries ?? []);
}

/** 解析当前生效 ref 筛选名（受控 refName 优先于控制器/本地状态） */
export function resolveCommitListActiveRefName(params: {
  isRefControlled: boolean;
  refName: string | null | undefined;
  controllerState: CommitListState | null;
  localRefName: string | null;
}): string | null {
  if (params.isRefControlled) {
    return params.refName ?? null;
  }
  return params.controllerState !== null
    ? params.controllerState.refName
    : params.localRefName;
}

/** 解析当前生效选中提交 OID（受控 selectedOid 优先并规范化） */
export function resolveCommitListActiveSelectedOid(params: {
  isSelectionControlled: boolean;
  selectedOid: string | null | undefined;
  controllerState: CommitListState | null;
  localSelectedOid: string | null;
}): string | null {
  if (params.isSelectionControlled) {
    return params.selectedOid !== null && params.selectedOid !== undefined
      ? normalizeCommitOid(params.selectedOid)
      : null;
  }
  if (params.controllerState !== null) {
    return params.controllerState.selectedOid;
  }
  return params.localSelectedOid !== null
    ? normalizeCommitOid(params.localSelectedOid)
    : null;
}

/** 解析当前生效滚动偏移 */
export function resolveCommitListEffectiveScrollTop(
  userScrollTop: number | null,
  initialScrollTop: number,
): number {
  return userScrollTop ?? initialScrollTop;
}

/** 解析虚拟画布总高度（优先使用 tanstack 虚拟化器测量值） */
export function resolveCommitListTotalHeight(params: {
  tanstackTotalSize: number | null;
  tanstackItemCount: number;
  fallbackTotalHeight: number;
}): number {
  return params.tanstackTotalSize !== null && params.tanstackItemCount > 0
    ? params.tanstackTotalSize
    : params.fallbackTotalHeight;
}

/** 计算渲染窗口首尾索引（空列表安全返回 0 / -1） */
export function resolveCommitListRenderedRange(
  items: readonly { index: number }[],
): { startIndex: number; endIndex: number } {
  if (items.length === 0) {
    return { startIndex: 0, endIndex: -1 };
  }
  return {
    startIndex: items[0].index,
    endIndex: items[items.length - 1].index,
  };
}
