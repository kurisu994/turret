// 提交历史列表键盘、滚动、定位与 ref 切换交互纯函数（不依赖组件，保留原有焦点/滚动语义）
import type { SvelteVirtualizer } from '@tanstack/svelte-virtual';
import type { CommitSummaryEntry } from '$lib/ipc_m11';
import {
  computeScrollTopToRevealIndex,
  resolveCommitListKeyAction,
  shouldTriggerLoadMoreOnScroll,
} from './commit-list-virtual';
import type { CommitListController } from './commit-list-types';

/** 将 DOM 焦点统一保持在 listbox 容器上，虚拟行滚出卸载时绝不丢失焦点（R1-P2-04） */
export function focusCommitListboxContainer(el: HTMLDivElement | null): void {
  if (el === null || typeof el.focus !== 'function') {
    return;
  }
  const activeEl = typeof document !== 'undefined' ? document.activeElement : null;
  if (activeEl !== el) {
    try {
      el.focus({ preventScroll: true });
    } catch {
      el.focus();
    }
  }
}

/** 将指定索引提交滚动到可见视口（同步容器 scrollTop 与虚拟化器定位） */
export function scrollCommitIndexIntoView(params: {
  index: number;
  container: HTMLDivElement | null;
  effectiveScrollTop: number;
  rowHeight: number;
  viewportHeight: number;
  totalCount: number;
  virtualizer: SvelteVirtualizer<HTMLDivElement, HTMLDivElement> | null;
  onSetUserScrollTop: (value: number) => void;
}): void {
  const measuredViewport =
    params.container !== null && params.container.clientHeight > 0
      ? params.container.clientHeight
      : params.viewportHeight;
  const currentTop =
    params.container !== null ? params.container.scrollTop : params.effectiveScrollTop;
  const nextTop = computeScrollTopToRevealIndex({
    index: params.index,
    rowHeight: params.rowHeight,
    viewportHeight: measuredViewport,
    currentScrollTop: currentTop,
    totalCount: params.totalCount,
  });

  params.onSetUserScrollTop(nextTop);
  if (params.container !== null) {
    params.container.scrollTop = nextTop;
  }
  if (params.virtualizer !== null) {
    try {
      params.virtualizer.scrollToIndex(params.index, { align: 'auto' });
    } catch {
      // jsdom 未实现 scrollTo 时保留 scrollTop 定位兜底
    }
  }
}

/** 处理 ref 筛选下拉变更：重置滚动位置并同步受控回调/本地控制器 */
export function applyCommitListRefSelectChange(params: {
  event: Event & { currentTarget: HTMLSelectElement };
  scrollContainerEl: HTMLDivElement | null;
  isRefControlled: boolean;
  activeController: CommitListController | null;
  autoLoad: boolean;
  onRefChange?: (refName: string | null) => void;
  onSetUserScrollTop: (value: number | null) => void;
  onSetLocalRefName: (value: string | null) => void;
}): void {
  const rawValue = params.event.currentTarget.value;
  const nextRef = rawValue.length > 0 ? rawValue : null;
  params.onSetUserScrollTop(null);
  if (params.scrollContainerEl !== null) {
    params.scrollContainerEl.scrollTop = 0;
  }
  params.onRefChange?.(nextRef);
  if (params.isRefControlled) {
    return;
  }
  params.onSetLocalRefName(nextRef);
  if (params.activeController !== null) {
    void params.activeController.setRefName(nextRef, { autoLoad: params.autoLoad });
  }
}

/** 处理虚拟列表滚动：更新记录偏移并接近底部时触发自动续页 */
export function applyCommitListViewportScroll(params: {
  el: HTMLDivElement;
  safeViewportHeight: number;
  totalHeight: number;
  loadMoreThresholdPx: number;
  hasMore: boolean;
  loadingInitial: boolean;
  loadingMore: boolean;
  activeController: CommitListController | null;
  onSetUserScrollTop: (value: number) => void;
}): void {
  const el = params.el;
  params.onSetUserScrollTop(el.scrollTop);
  if (
    params.activeController !== null &&
    shouldTriggerLoadMoreOnScroll({
      scrollTop: el.scrollTop,
      clientHeight: el.clientHeight > 0 ? el.clientHeight : params.safeViewportHeight,
      scrollHeight: el.scrollHeight > 0 ? el.scrollHeight : params.totalHeight,
      thresholdPx: params.loadMoreThresholdPx,
      hasMore: params.hasMore,
      loadingInitial: params.loadingInitial,
      loadingMore: params.loadingMore,
    })
  ) {
    void params.activeController.loadMore();
  }
}

/** 处理提交列表键盘导航：选中条目并在接近尾部时自动预加载下一页 */
export function applyCommitListKeyDown(params: {
  event: KeyboardEvent;
  entries: readonly CommitSummaryEntry[];
  activeSelectedOid: string | null;
  activeController: CommitListController | null;
  hasMore: boolean;
  loadingInitial: boolean;
  loadingMore: boolean;
  pageStep?: number;
  onSelectEntry: (
    entry: CommitSummaryEntry,
    index: number,
    reveal: boolean,
    ensureFocus?: boolean,
  ) => void;
}): void {
  const action = resolveCommitListKeyAction(
    params.entries,
    params.activeSelectedOid,
    params.event,
    params.pageStep !== undefined ? { pageStep: params.pageStep } : undefined,
  );
  if (action.type !== 'select') {
    return;
  }
  params.event.preventDefault();
  params.event.stopPropagation();
  params.onSelectEntry(action.entry, action.index, true);

  // 键盘连续向下翻选接近尾部时自动预加载下一页历史
  if (
    params.activeController !== null &&
    params.hasMore &&
    !params.loadingInitial &&
    !params.loadingMore &&
    action.index >= Math.max(0, params.entries.length - 3)
  ) {
    void params.activeController.loadMore();
  }
}
