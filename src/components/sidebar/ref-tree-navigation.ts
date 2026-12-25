
// 引用树键盘导航裁决、上下文菜单锚点与 DOM 焦点工具纯逻辑
import type { KeyboardEventLike, SidebarTreeDomRoot } from '$stores/focus.svelte';
import type {
  RefTreeContextMenuPayload,
  RefTreeKeyAction,
  RefTreeVisibleNode,
} from './ref-tree-types';

/** 裁决引用树完整键盘导航动作（ArrowUp/Down/Left/Right、Home/End、Enter 与上下文菜单键，严禁劫持 Cmd/Ctrl 组合键） */
export function resolveRefTreeKeyAction(
  nodes: readonly RefTreeVisibleNode[],
  focusedId: string | null,
  event: KeyboardEventLike,
): RefTreeKeyAction {
  if (event.defaultPrevented === true || nodes.length === 0) {
    return { type: 'none' };
  }

  // 绝不拦截 Cmd / Ctrl / Alt 快捷键（例如 Cmd/Ctrl+C）
  if (event.metaKey || event.ctrlKey || event.altKey) {
    return { type: 'none' };
  }

  const currentIndex =
    focusedId === null ? -1 : nodes.findIndex((node) => node.id === focusedId);
  const currentNode = currentIndex >= 0 ? nodes[currentIndex] : null;

  if (event.key === 'ArrowDown') {
    const nextIndex =
      currentIndex < 0 ? 0 : Math.min(nodes.length - 1, currentIndex + 1);
    return { type: 'focus', nodeId: nodes[nextIndex].id };
  }

  if (event.key === 'ArrowUp') {
    const prevIndex =
      currentIndex < 0
        ? nodes.length - 1
        : Math.max(0, currentIndex - 1);
    return { type: 'focus', nodeId: nodes[prevIndex].id };
  }

  if (event.key === 'Home') {
    return { type: 'focus', nodeId: nodes[0].id };
  }

  if (event.key === 'End') {
    return { type: 'focus', nodeId: nodes[nodes.length - 1].id };
  }

  if (currentNode === null) {
    return { type: 'none' };
  }

  if (event.key === 'ArrowRight') {
    if (currentNode.expandable && !currentNode.expanded) {
      return { type: 'expand', nodeId: currentNode.id };
    }
    if (currentNode.expandable && currentNode.expanded) {
      const firstChild = nodes[currentIndex + 1];
      if (firstChild && firstChild.parentId === currentNode.id) {
        return { type: 'focus', nodeId: firstChild.id };
      }
    }
    return { type: 'none' };
  }

  if (event.key === 'ArrowLeft') {
    if (currentNode.expandable && currentNode.expanded) {
      return { type: 'collapse', nodeId: currentNode.id };
    }
    if (currentNode.parentId !== null) {
      const parentNode = nodes.find((node) => node.id === currentNode.parentId);
      if (parentNode) {
        return { type: 'focus', nodeId: parentNode.id };
      }
    }
    return { type: 'none' };
  }

  if (event.key === 'Enter' || event.key === ' ' || event.code === 'Space') {
    if (currentNode.kind === 'ref' && currentNode.entry) {
      return {
        type: 'select',
        node: currentNode,
        entry: currentNode.entry,
        intent: 'BrowseHistory',
      };
    }
    if (currentNode.expandable) {
      return { type: 'toggle', nodeId: currentNode.id };
    }
    return { type: 'none' };
  }

  if (
    (event.key === 'ContextMenu' ||
      ((event.key === 'F10' || event.code === 'F10') && event.shiftKey === true)) &&
    currentNode.kind === 'ref' &&
    currentNode.entry
  ) {
    return {
      type: 'context_menu',
      node: currentNode,
      entry: currentNode.entry,
    };
  }

  return { type: 'none' };
}
/** 解析引用树内指定节点的上下文菜单锚点坐标（优先使用 DOM getBoundingClientRect() 节点附近位置，不可用时兜底 0, 0） */
export function resolveRefTreeNodeContextMenuAnchor(
  root: SidebarTreeDomRoot | null,
  nodeId: string | null,
  fallbackTarget?: unknown,
): { clientX: number; clientY: number } {
  let target: unknown = null;
  if (root && nodeId !== null && nodeId.length > 0) {
    const escaped = nodeId.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
    target = root.querySelector(`[data-node-id="${escaped}"]`);
  }
  if (
    (target === null || target === undefined || typeof target !== 'object') &&
    fallbackTarget !== null &&
    fallbackTarget !== undefined &&
    typeof fallbackTarget === 'object'
  ) {
    target = fallbackTarget;
  }
  if (target === null || target === undefined || typeof target !== 'object') {
    return { clientX: 0, clientY: 0 };
  }
  const getRect: unknown = Reflect.get(target, 'getBoundingClientRect');
  if (typeof getRect !== 'function') {
    return { clientX: 0, clientY: 0 };
  }
  try {
    const rect: unknown = (getRect as () => unknown).call(target);
    if (rect === null || rect === undefined || typeof rect !== 'object') {
      return { clientX: 0, clientY: 0 };
    }
    const left: unknown = Reflect.get(rect, 'left');
    const top: unknown = Reflect.get(rect, 'top');
    const right: unknown = Reflect.get(rect, 'right');
    const bottom: unknown = Reflect.get(rect, 'bottom');
    const width: unknown = Reflect.get(rect, 'width');
    const height: unknown = Reflect.get(rect, 'height');
    if (
      typeof left !== 'number' ||
      typeof top !== 'number' ||
      !Number.isFinite(left) ||
      !Number.isFinite(top)
    ) {
      return { clientX: 0, clientY: 0 };
    }
    const resolvedWidth =
      typeof width === 'number' && Number.isFinite(width) && width >= 0
        ? width
        : typeof right === 'number' && Number.isFinite(right)
          ? Math.max(0, right - left)
          : 0;
    const resolvedHeight =
      typeof height === 'number' && Number.isFinite(height) && height >= 0
        ? height
        : typeof bottom === 'number' && Number.isFinite(bottom)
          ? Math.max(0, bottom - top)
          : 0;
    // 未完成几何布局（原点且宽高为 0）时安全兜底 (0, 0)
    if (left === 0 && top === 0 && resolvedWidth === 0 && resolvedHeight === 0) {
      return { clientX: 0, clientY: 0 };
    }
    const rawX =
      resolvedWidth > 0 ? left + Math.min(resolvedWidth * 0.5, 48) : left;
    const rawY =
      resolvedHeight > 0
        ? typeof bottom === 'number' && Number.isFinite(bottom)
          ? bottom
          : top + resolvedHeight
        : top;
    return {
      clientX: Math.max(0, Math.round(rawX)),
      clientY: Math.max(0, Math.round(rawY)),
    };
  } catch {
    return { clientX: 0, clientY: 0 };
  }
}
/** 将真实 DOM 焦点移动到引用树内指定 data-node-id 节点 */
export function focusRefTreeNode(
  root: SidebarTreeDomRoot | null,
  nodeId: string | null,
): boolean {
  if (!root || nodeId === null || nodeId.length === 0) {
    return false;
  }
  const escaped = nodeId.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  const target = root.querySelector(`[data-node-id="${escaped}"]`);
  if (
    target !== null &&
    typeof target === 'object' &&
    typeof Reflect.get(target, 'focus') === 'function'
  ) {
    (Reflect.get(target, 'focus') as () => void).call(target);
    return true;
  }
  return false;
}

/** 解析引用树键盘事件并将裁决动作交由组件回调执行（保持焦点与折叠 Runes 状态同步） */
export function handleRefTreeKeyEvent(params: {
  nodes: readonly RefTreeVisibleNode[];
  focusedNodeId: string | null;
  event: KeyboardEvent;
  treeElement: HTMLDivElement | null;
  fallbackTarget?: unknown;
  onFocusNode: (nodeId: string) => void;
  onSetFocusedNode: (nodeId: string) => void;
  onSetCollapsed: (nodeId: string, collapsed: boolean) => void;
  onToggleCollapse: (nodeId: string) => void;
  onBrowseSelection: (
    node: RefTreeVisibleNode,
    source: 'click' | 'keyboard',
  ) => void;
  onContextMenu?: (payload: RefTreeContextMenuPayload) => void;
}): void {
  const { event } = params;
  const action = resolveRefTreeKeyAction(
    params.nodes,
    params.focusedNodeId,
    event,
  );
  switch (action.type) {
    case 'focus':
      event.preventDefault?.();
      event.stopPropagation?.();
      params.onFocusNode(action.nodeId);
      break;
    case 'expand':
      event.preventDefault?.();
      event.stopPropagation?.();
      params.onSetFocusedNode(action.nodeId);
      params.onSetCollapsed(action.nodeId, false);
      break;
    case 'collapse':
      event.preventDefault?.();
      event.stopPropagation?.();
      params.onSetFocusedNode(action.nodeId);
      params.onSetCollapsed(action.nodeId, true);
      break;
    case 'toggle':
      event.preventDefault?.();
      event.stopPropagation?.();
      params.onSetFocusedNode(action.nodeId);
      params.onToggleCollapse(action.nodeId);
      break;
    case 'select':
      event.preventDefault?.();
      event.stopPropagation?.();
      params.onBrowseSelection(action.node, 'keyboard');
      break;
    case 'context_menu':
      if (params.onContextMenu) {
        event.preventDefault?.();
        event.stopPropagation?.();
        params.onSetFocusedNode(action.node.id);
        const anchor = resolveRefTreeNodeContextMenuAnchor(
          params.treeElement,
          action.node.id,
          params.fallbackTarget,
        );
        params.onContextMenu({
          entry: action.entry,
          node: action.node,
          clientX: anchor.clientX,
          clientY: anchor.clientY,
        });
      }
      break;
    case 'none':
      break;
  }
}
