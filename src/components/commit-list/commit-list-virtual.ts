
// 提交历史等高虚拟窗口、滚动定位、自动续页与键盘导航纯逻辑
import {
  repoListHistory,
  type CommitHistoryPage,
  type CommitHistoryRequest,
  type CommitSummaryEntry,
} from '$lib/ipc_m11';
import type { KeyboardEventLike } from '$stores/focus.svelte';
import {
  DEFAULT_COMMIT_OVERSCAN,
  DEFAULT_COMMIT_ROW_HEIGHT,
  DEFAULT_COMMIT_VIEWPORT_HEIGHT,
  DEFAULT_LOAD_MORE_THRESHOLD_PX,
  type CommitListKeyAction,
  type CommitListValidationResult,
  type CommitVirtualWindowItem,
  type CommitVirtualWindowOptions,
  type CommitVirtualWindowSlice,
  type ExpectedCommitHistoryContext,
} from './commit-list-types';
import { normalizeCommitOid, normalizeRefName } from './commit-list-refs';

export function computeCommitVirtualWindow<T>(
  items: readonly T[],
  options: CommitVirtualWindowOptions = {},
): CommitVirtualWindowSlice<T> {
  const totalCount = items.length;
  const rowHeight = Math.max(
    1,
    typeof options.rowHeight === 'number' && Number.isFinite(options.rowHeight)
      ? options.rowHeight
      : DEFAULT_COMMIT_ROW_HEIGHT,
  );
  const viewportHeight = Math.max(
    rowHeight,
    typeof options.viewportHeight === 'number' && Number.isFinite(options.viewportHeight)
      ? options.viewportHeight
      : DEFAULT_COMMIT_VIEWPORT_HEIGHT,
  );
  const overscan = Math.max(
    0,
    Math.floor(
      typeof options.overscan === 'number' && Number.isFinite(options.overscan)
        ? options.overscan
        : DEFAULT_COMMIT_OVERSCAN,
    ),
  );

  if (totalCount === 0) {
    return {
      startIndex: 0,
      endIndex: -1,
      totalCount: 0,
      totalHeight: 0,
      offsetTop: 0,
      items: [],
    };
  }

  const totalHeight = totalCount * rowHeight;
  const maxScrollTop = Math.max(0, totalHeight - viewportHeight);
  const rawScrollTop =
    typeof options.scrollTop === 'number' && Number.isFinite(options.scrollTop)
      ? options.scrollTop
      : 0;
  const scrollTop = Math.min(Math.max(0, rawScrollTop), maxScrollTop);

  const visibleStart = Math.floor(scrollTop / rowHeight);
  const visibleEnd = Math.ceil((scrollTop + viewportHeight) / rowHeight) - 1;
  const startIndex = Math.max(0, visibleStart - overscan);
  const endIndex = Math.min(totalCount - 1, Math.max(visibleStart, visibleEnd) + overscan);

  const sliceItems: CommitVirtualWindowItem<T>[] = [];
  for (let idx = startIndex; idx <= endIndex; idx += 1) {
    sliceItems.push({
      index: idx,
      top: idx * rowHeight,
      size: rowHeight,
      item: items[idx],
    });
  }

  return {
    startIndex,
    endIndex,
    totalCount,
    totalHeight,
    offsetTop: startIndex * rowHeight,
    items: sliceItems,
  };
}

/** 计算使指定索引行完整进入可见视口所需的最小 scrollTop 偏移 */
export function computeScrollTopToRevealIndex(params: {
  index: number;
  rowHeight: number;
  viewportHeight: number;
  currentScrollTop: number;
  totalCount: number;
}): number {
  const safeRowHeight = Math.max(
    1,
    Number.isFinite(params.rowHeight) ? params.rowHeight : DEFAULT_COMMIT_ROW_HEIGHT,
  );
  const safeViewportHeight = Math.max(
    safeRowHeight,
    Number.isFinite(params.viewportHeight)
      ? params.viewportHeight
      : DEFAULT_COMMIT_VIEWPORT_HEIGHT,
  );
  const safeTotal = Math.max(0, Math.floor(params.totalCount));
  if (safeTotal === 0) {
    return 0;
  }

  const clampedIndex = Math.min(Math.max(0, Math.floor(params.index)), safeTotal - 1);
  const maxScrollTop = Math.max(0, safeTotal * safeRowHeight - safeViewportHeight);
  const current = Math.min(
    Math.max(0, Number.isFinite(params.currentScrollTop) ? params.currentScrollTop : 0),
    maxScrollTop,
  );

  const itemTop = clampedIndex * safeRowHeight;
  const itemBottom = itemTop + safeRowHeight;

  if (itemTop < current) {
    return itemTop;
  }
  if (itemBottom > current + safeViewportHeight) {
    return Math.min(maxScrollTop, Math.max(0, itemBottom - safeViewportHeight));
  }
  return current;
}

/** 判断滚动容器是否接近底部并应自动触发下一页游标分页加载 */
export function shouldTriggerLoadMoreOnScroll(params: {
  scrollTop: number;
  clientHeight: number;
  scrollHeight: number;
  thresholdPx?: number;
  hasMore: boolean;
  loadingInitial: boolean;
  loadingMore: boolean;
}): boolean {
  if (!params.hasMore || params.loadingInitial || params.loadingMore) {
    return false;
  }
  if (
    !Number.isFinite(params.scrollTop) ||
    !Number.isFinite(params.clientHeight) ||
    !Number.isFinite(params.scrollHeight)
  ) {
    return false;
  }
  if (params.scrollHeight <= 0 || params.clientHeight <= 0) {
    return false;
  }
  const threshold = Math.max(
    0,
    typeof params.thresholdPx === 'number' && Number.isFinite(params.thresholdPx)
      ? params.thresholdPx
      : DEFAULT_LOAD_MORE_THRESHOLD_PX,
  );
  return params.scrollTop + params.clientHeight >= params.scrollHeight - threshold;
}

/** 提交历史键盘导航可选配置 */
export interface CommitListKeyActionOptions {
  /** PageUp / PageDown 单次翻页步长（默认 10 条） */
  pageStep?: number;
}

const DEFAULT_KEYBOARD_PAGE_STEP = 10;

/**
 * 裁决提交历史列表键盘导航（支持 ArrowUp / ArrowDown / PageUp / PageDown / Home / End 连续按键翻选），
 * 严禁劫持带 Cmd/Ctrl/Alt 修饰键的全局快捷组合。
 */
export function resolveCommitListKeyAction(
  entries: readonly CommitSummaryEntry[],
  currentSelectedOid: string | null,
  event: KeyboardEventLike,
  options?: CommitListKeyActionOptions,
): CommitListKeyAction {
  if (entries.length === 0 || event.defaultPrevented === true) {
    return { type: 'none' };
  }
  if (event.metaKey || event.ctrlKey || event.altKey) {
    return { type: 'none' };
  }

  const normalizedSelected =
    currentSelectedOid !== null ? normalizeCommitOid(currentSelectedOid) : null;
  const currentIndex =
    normalizedSelected !== null
      ? entries.findIndex((entry) => normalizeCommitOid(entry.oid) === normalizedSelected)
      : -1;
  const pageStep =
    typeof options?.pageStep === 'number' && Number.isFinite(options.pageStep)
      ? Math.max(1, Math.floor(options.pageStep))
      : DEFAULT_KEYBOARD_PAGE_STEP;

  switch (event.key) {
    case 'ArrowDown': {
      const nextIndex = Math.min(entries.length - 1, currentIndex < 0 ? 0 : currentIndex + 1);
      return { type: 'select', index: nextIndex, entry: entries[nextIndex] };
    }
    case 'ArrowUp': {
      const prevIndex = currentIndex < 0 ? entries.length - 1 : Math.max(0, currentIndex - 1);
      return { type: 'select', index: prevIndex, entry: entries[prevIndex] };
    }
    case 'PageDown': {
      const baseIndex = currentIndex < 0 ? 0 : currentIndex;
      const nextIndex = Math.min(entries.length - 1, baseIndex + pageStep);
      return { type: 'select', index: nextIndex, entry: entries[nextIndex] };
    }
    case 'PageUp': {
      const baseIndex = currentIndex < 0 ? 0 : currentIndex;
      const prevIndex = Math.max(0, baseIndex - pageStep);
      return { type: 'select', index: prevIndex, entry: entries[prevIndex] };
    }
    case 'Home': {
      return { type: 'select', index: 0, entry: entries[0] };
    }
    case 'End': {
      const lastIndex = entries.length - 1;
      return { type: 'select', index: lastIndex, entry: entries[lastIndex] };
    }
    default:
      return { type: 'none' };
  }
}

/** 严格校验分页响应与在途上下文（repoId / refName / requestId）是否完全一致 */
export function validateCommitHistoryPageResponse(
  response: CommitHistoryPage,
  expected: ExpectedCommitHistoryContext | null,
): CommitListValidationResult {
  if (expected === null) {
    return { valid: false, reason: 'missing_context' };
  }
  if (response.repoId !== expected.repoId) {
    return { valid: false, reason: 'repo_mismatch' };
  }
  if (normalizeRefName(response.refName) !== normalizeRefName(expected.refName)) {
    return { valid: false, reason: 'ref_mismatch' };
  }
  if (
    typeof response.requestId !== 'string' ||
    response.requestId.length === 0 ||
    response.requestId !== expected.requestId
  ) {
    return { valid: false, reason: 'request_id_mismatch' };
  }
  return { valid: true, reason: null };
}

/** 默认历史分页拉取器：统一经由 $lib/ipc_m11 调用 repoListHistory */
export function defaultCommitHistoryFetcher(
  request: CommitHistoryRequest,
): Promise<CommitHistoryPage> {
  return repoListHistory(request);
}

/** 将 @tanstack/svelte-virtual 虚拟项映射为提交行窗口项（越界索引安全跳过） */
export function mapVirtualItemsToCommitRows(
  entries: readonly CommitSummaryEntry[],
  virtualItems: readonly { index: number; start: number; size: number }[],
): CommitVirtualWindowItem<CommitSummaryEntry>[] {
  const mapped: CommitVirtualWindowItem<CommitSummaryEntry>[] = [];
  for (const vItem of virtualItems) {
    const entry = entries[vItem.index];
    if (entry !== undefined) {
      mapped.push({
        index: vItem.index,
        top: vItem.start,
        size: vItem.size,
        item: entry,
      });
    }
  }
  return mapped;
}

/** 解析当前选中提交对应的 aria-activedescendant 行 ID */
export function resolveActiveCommitDescendantId(
  entries: readonly CommitSummaryEntry[],
  activeSelectedOid: string | null,
): string | undefined {
  if (activeSelectedOid === null) {
    return undefined;
  }
  const matched = entries.find(
    (item) => normalizeCommitOid(item.oid) === activeSelectedOid,
  );
  return matched ? `commit-row-${matched.oid}` : undefined;
}
