// 引用树展示元信息、空态文案、聚焦游标与节点交互动作纯逻辑
import type { RefTreeSnapshot } from '$lib/ipc_m11';
import type {
  RefTreeContextMenuPayload,
  RefTreeMode,
  RefTreeSelectPayload,
  RefTreeVisibleNode,
} from './ref-tree-types';
import { mergeCollapsedToggleMap } from './sidebar-model';

/** 合并初始折叠列表与用户切换记录，得到当前折叠节点集合 */
export function buildRefTreeCollapsedSet(
  initialCollapsedIds: readonly string[],
  toggledCollapseMap: Readonly<Record<string, boolean>>,
): ReadonlySet<string> {
  return mergeCollapsedToggleMap(initialCollapsedIds, toggledCollapseMap);
}

/** 解析引用数据脏状态覆盖值 */
export function resolveRefTreeEffectiveDirty(
  dirty: boolean | undefined,
  snapshot: RefTreeSnapshot | null,
): boolean {
  return dirty !== undefined ? dirty : (snapshot?.dirty ?? false);
}

/** 解析引用树上次 Fetch 毫秒时间戳覆盖值 */
export function resolveRefTreeEffectiveLastFetchMs(
  lastFetchTimestampMs: number | null | undefined,
  snapshot: RefTreeSnapshot | null,
): number | null {
  return lastFetchTimestampMs !== undefined
    ? lastFetchTimestampMs
    : (snapshot?.lastFetchTimestampMs ?? null);
}

/** 判断是否展示顶部状态元信息条 */
export function resolveRefTreeShouldShowMetaBar(params: {
  showMetaBar: boolean | undefined;
  snapshot: RefTreeSnapshot | null;
  dirty: boolean | undefined;
  lastFetchTimestampMs: number | null | undefined;
}): boolean {
  if (params.showMetaBar !== undefined) {
    return params.showMetaBar;
  }
  return (
    params.snapshot !== null ||
    params.dirty !== undefined ||
    params.lastFetchTimestampMs !== undefined
  );
}

/** 解析上次 Fetch 时间的完整悬停 title */
export function resolveRefTreeLastFetchFullTitle(
  effectiveLastFetchMs: number | null,
): string {
  if (
    effectiveLastFetchMs === null ||
    !Number.isFinite(effectiveLastFetchMs) ||
    effectiveLastFetchMs <= 0
  ) {
    return '尚未执行远程 Fetch';
  }
  return `上次 Fetch 时间：${new Date(effectiveLastFetchMs).toISOString()}`;
}

/** 按模式解析引用树空态默认文案，支持外部显式覆盖 */
export function resolveRefTreeEmptyText(
  mode: RefTreeMode,
  emptyText: string | undefined,
): string {
  if (emptyText !== undefined) {
    return emptyText;
  }
  if (mode === 'remote') {
    return 'No remote branches';
  }
  if (mode === 'tags') {
    return 'No tags';
  }
  if (mode === 'all') {
    return 'No refs';
  }
  return 'No local branches';
}

/** 解析引用树当前有效焦点节点 ID（用户游标 > 受控选中 > 首个节点） */
export function resolveEffectiveRefTreeFocusedId(params: {
  userFocusedId: string | null;
  activeSelectedId: string | null;
  visibleNodes: readonly RefTreeVisibleNode[];
}): string | null {
  if (
    params.userFocusedId !== null &&
    params.visibleNodes.some((node) => node.id === params.userFocusedId)
  ) {
    return params.userFocusedId;
  }
  if (
    params.activeSelectedId !== null &&
    params.visibleNodes.some((node) => node.id === params.activeSelectedId)
  ) {
    return params.activeSelectedId;
  }
  return params.visibleNodes[0]?.id ?? null;
}

/** 解析节点单击意图：可展开节点切换折叠，引用叶子节点触发 BrowseHistory */
export function resolveRefTreeNodeClickIntent(
  node: RefTreeVisibleNode,
): 'toggle' | 'browse' | 'none' {
  if (node.expandable) {
    return 'toggle';
  }
  if (node.kind === 'ref' && node.entry) {
    return 'browse';
  }
  return 'none';
}

/** 解析节点双击意图：仅引用叶子节点且未禁用 HEAD Checkout 时触发 Checkout */
export function resolveRefTreeNodeDoubleClickIntent(
  node: RefTreeVisibleNode,
  disableHeadCheckout: boolean,
): 'checkout' | 'none' {
  if (node.kind !== 'ref' || !node.entry) {
    return 'none';
  }
  if (disableHeadCheckout && node.entry.isHead) {
    return 'none';
  }
  return 'checkout';
}

/** 构建引用树 BrowseHistory 选择载荷 */
export function buildRefTreeBrowsePayload(
  node: RefTreeVisibleNode,
  source: 'click' | 'keyboard',
): RefTreeSelectPayload | null {
  if (!node.entry) {
    return null;
  }
  return {
    entry: node.entry,
    node,
    intent: 'BrowseHistory',
    source,
  };
}

/** 构建引用树 Checkout 选择载荷 */
export function buildRefTreeCheckoutPayload(
  node: RefTreeVisibleNode,
): RefTreeSelectPayload | null {
  if (node.kind !== 'ref' || !node.entry) {
    return null;
  }
  return {
    entry: node.entry,
    node,
    intent: 'Checkout',
    source: 'double_click',
  };
}

/** 由右键事件构建引用树上下文菜单载荷 */
export function buildRefTreeContextMenuPayload(
  node: RefTreeVisibleNode,
  event: MouseEvent,
): RefTreeContextMenuPayload | null {
  if (node.kind !== 'ref' || !node.entry) {
    return null;
  }
  return {
    entry: node.entry,
    node,
    clientX:
      typeof event.clientX === 'number' && Number.isFinite(event.clientX)
        ? event.clientX
        : 0,
    clientY:
      typeof event.clientY === 'number' && Number.isFinite(event.clientY)
        ? event.clientY
        : 0,
  };
}
