// 提交历史 @tanstack/svelte-virtual 挂载与增量配置适配（纯 TS，不依赖组件）
import {
  createVirtualizer,
  type SvelteVirtualizer,
  type VirtualItem,
} from '@tanstack/svelte-virtual';

/** 虚拟化器快照回调载荷 */
export interface CommitListVirtualizerSnapshot {
  virtualizer: SvelteVirtualizer<HTMLDivElement, HTMLDivElement> | null;
  ready: boolean;
  items: readonly VirtualItem[] | null;
  totalSize: number | null;
}

/** 挂载提交历史虚拟化器；宿主缺失 ResizeObserver 等能力时优雅降级并返回清理函数 */
export function attachCommitListVirtualizer(params: {
  hostEl: HTMLDivElement;
  count: number;
  rowHeight: number;
  overscan: number;
  viewportHeight: number;
  initialOffset: number;
  onSnapshot: (snapshot: CommitListVirtualizerSnapshot) => void;
}): () => void {
  try {
    const virtualizerStore = createVirtualizer<HTMLDivElement, HTMLDivElement>({
      count: params.count,
      getScrollElement: () => params.hostEl,
      estimateSize: () => params.rowHeight,
      overscan: params.overscan,
      initialRect: { width: 600, height: params.viewportHeight },
      initialOffset: params.initialOffset,
    });

    const unsubscribe = virtualizerStore.subscribe(
      (instance: SvelteVirtualizer<HTMLDivElement, HTMLDivElement>) => {
        params.onSnapshot({
          virtualizer: instance,
          ready: true,
          items: instance.getVirtualItems(),
          totalSize: instance.getTotalSize(),
        });
      },
    );

    return () => {
      unsubscribe();
      params.onSnapshot({
        virtualizer: null,
        ready: false,
        items: null,
        totalSize: null,
      });
    };
  } catch {
    // jsdom 或受限宿主缺失 ResizeObserver 时优雅降级为内置等高窗口切片
    params.onSnapshot({
      virtualizer: null,
      ready: false,
      items: null,
      totalSize: null,
    });
    return () => {};
  }
}

/** 增量更新虚拟化器参数，不重建滚动容器实例 */
export function updateCommitListVirtualizerOptions(
  virtualizer: SvelteVirtualizer<HTMLDivElement, HTMLDivElement> | null,
  params: {
    count: number;
    rowHeight: number;
    overscan: number;
    viewportHeight: number;
  },
): void {
  try {
    virtualizer?.setOptions({
      count: params.count,
      estimateSize: () => params.rowHeight,
      overscan: params.overscan,
      initialRect: { width: 600, height: params.viewportHeight },
    });
  } catch {
    // 忽略受限环境增量更新异常
  }
}
