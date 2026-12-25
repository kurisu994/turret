// 侧边栏分支右键菜单交互工具：多实例互斥、定位、外部点击判定、键盘导航与事件载荷构建
import type { RefEntry, RefSelectionIntent } from '$lib/ipc_m11';
import type {
  BranchContextActionEvent,
  BranchContextMenuItem,
  BranchContextMenuState,
  BranchSelectionEvent,
} from './branches-types';
import type { RefTreeSelectPayload } from './ref-tree-types';

/** 同一时刻跨实例互斥的分支菜单句柄 */
interface ActiveBranchContextMenuHandle {
  instanceId: symbol;
  close: () => void;
}

let activeBranchContextMenuHandle: ActiveBranchContextMenuHandle | null = null;

/** 认领当前活跃分支上下文菜单，打开新菜单前先关闭其他实例菜单 */
export function claimActiveBranchContextMenu(
  instanceId: symbol,
  close: () => void,
): void {
  if (
    activeBranchContextMenuHandle !== null &&
    activeBranchContextMenuHandle.instanceId !== instanceId
  ) {
    const previousClose = activeBranchContextMenuHandle.close;
    activeBranchContextMenuHandle = null;
    previousClose();
  }
  activeBranchContextMenuHandle = { instanceId, close };
}

/** 释放当前实例持有的分支上下文菜单互斥占位 */
export function releaseActiveBranchContextMenu(instanceId: symbol): void {
  if (activeBranchContextMenuHandle?.instanceId === instanceId) {
    activeBranchContextMenuHandle = null;
  }
}

/** 计算分支上下文菜单的固定定位样式，窗口边缘自动钳位 */
export function computeBranchContextMenuPositionStyle(
  contextMenu: BranchContextMenuState | null,
): string | undefined {
  if (contextMenu === null) {
    return undefined;
  }
  if (contextMenu.clientX <= 0 && contextMenu.clientY <= 0) {
    return undefined;
  }
  const maxX =
    typeof window !== 'undefined' && Number.isFinite(window.innerWidth)
      ? Math.max(8, window.innerWidth - 220)
      : contextMenu.clientX;
  const maxY =
    typeof window !== 'undefined' && Number.isFinite(window.innerHeight)
      ? Math.max(8, window.innerHeight - 260)
      : contextMenu.clientY;
  const x = Math.max(8, Math.min(contextMenu.clientX, maxX));
  const y = Math.max(8, Math.min(contextMenu.clientY, maxY));
  return `left: ${x}px; top: ${y}px;`;
}

/** 判断窗口事件的目标是否位于当前分支上下文菜单内部（兼容真实 DOM 与无头测试渲染器） */
export function isEventInsideMenu(
  event: unknown,
  currentMenuEl: HTMLElement | null,
): boolean {
  if (!currentMenuEl || event === null || typeof event !== 'object') {
    return false;
  }
  const target: unknown = Reflect.get(event, 'target');
  if (target === null || target === undefined || typeof target !== 'object') {
    return false;
  }
  if (target === currentMenuEl) {
    return true;
  }
  if (
    typeof Node !== 'undefined' &&
    target instanceof Node &&
    typeof currentMenuEl.contains === 'function'
  ) {
    return currentMenuEl.contains(target);
  }
  const maybeClosest: unknown = Reflect.get(target, 'closest');
  if (typeof maybeClosest === 'function') {
    const matched = (maybeClosest as (selector: string) => unknown).call(
      target,
      '[data-branch-context-menu="true"]',
    );
    if (matched === currentMenuEl) {
      return true;
    }
  }
  let cursor: unknown =
    Reflect.get(target, 'parent') ?? Reflect.get(target, 'parentNode');
  while (cursor !== null && cursor !== undefined && typeof cursor === 'object') {
    if (cursor === currentMenuEl) {
      return true;
    }
    cursor = Reflect.get(cursor, 'parent') ?? Reflect.get(cursor, 'parentNode');
  }
  return false;
}

/** 将焦点归还到触发上下文菜单的原分支节点 */
export function restoreFocusToTriggerNode(
  root: HTMLElement | null,
  triggerNodeId: string,
): void {
  if (!root || triggerNodeId.length === 0) {
    return;
  }
  const escaped = triggerNodeId.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  const target: unknown = root.querySelector(`[data-node-id="${escaped}"]`);
  if (
    target !== null &&
    typeof target === 'object' &&
    typeof Reflect.get(target, 'focus') === 'function'
  ) {
    (Reflect.get(target, 'focus') as () => void).call(target);
  }
}

/** 读取元素上的 data-action 属性（兼容真实 DOM 与无头测试渲染器） */
export function readActionAttribute(element: unknown): string | null {
  if (
    element !== null &&
    element !== undefined &&
    typeof element === 'object' &&
    typeof Reflect.get(element, 'getAttribute') === 'function'
  ) {
    return (
      Reflect.get(element, 'getAttribute') as (name: string) => string | null
    ).call(element, 'data-action');
  }
  return null;
}

/** 处理分支上下文菜单键盘事件：Escape 关闭、Enter/Space 触发、方向键循环聚焦可用项 */
export function handleBranchMenuKeyDown(params: {
  event: KeyboardEvent;
  items: readonly BranchContextMenuItem[];
  menuElement: HTMLDivElement | null;
  onClose: (restoreFocus: boolean) => void;
  onDispatch: (item: BranchContextMenuItem) => void;
}): void {
  const { event, items, menuElement, onClose, onDispatch } = params;
  if (event.defaultPrevented === true) {
    return;
  }
  if (event.key === 'Escape') {
    event.preventDefault?.();
    event.stopPropagation?.();
    onClose(true);
    return;
  }
  if (event.key === 'Enter' || event.key === ' ') {
    const activeEl =
      typeof document !== 'undefined' ? document.activeElement : null;
    const actionId =
      readActionAttribute(event.target) ?? readActionAttribute(activeEl);
    if (actionId !== null) {
      const matched = items.find((item) => item.id === actionId && !item.disabled);
      if (matched) {
        event.preventDefault?.();
        event.stopPropagation?.();
        onDispatch(matched);
      }
    }
    return;
  }
  if (
    !menuElement ||
    (event.key !== 'ArrowDown' &&
      event.key !== 'ArrowUp' &&
      event.key !== 'Home' &&
      event.key !== 'End')
  ) {
    return;
  }
  const enabledItems = items.filter((item) => !item.disabled);
  if (enabledItems.length === 0) {
    return;
  }
  event.preventDefault?.();
  event.stopPropagation?.();
  const activeEl =
    typeof document !== 'undefined' ? document.activeElement : null;
  const activeAction =
    readActionAttribute(activeEl) ?? readActionAttribute(event.target);

  const currentIdx =
    activeAction !== null
      ? enabledItems.findIndex((item) => item.id === activeAction)
      : -1;
  let nextIdx = 0;
  if (event.key === 'Home') {
    nextIdx = 0;
  } else if (event.key === 'End') {
    nextIdx = enabledItems.length - 1;
  } else if (event.key === 'ArrowDown') {
    nextIdx = currentIdx < 0 ? 0 : (currentIdx + 1) % enabledItems.length;
  } else {
    nextIdx =
      currentIdx < 0
        ? enabledItems.length - 1
        : (currentIdx - 1 + enabledItems.length) % enabledItems.length;
  }

  const nextItem = enabledItems[nextIdx];
  const targetBtn: unknown = menuElement.querySelector(
    `[data-action="${nextItem.id}"]`,
  );
  if (
    targetBtn !== null &&
    typeof targetBtn === 'object' &&
    typeof Reflect.get(targetBtn, 'focus') === 'function'
  ) {
    (Reflect.get(targetBtn, 'focus') as () => void).call(targetBtn);
  }
}

/** 由 RefTree 选择载荷构建 BrowseHistory 分支事件 */
export function buildBranchBrowseEvent(
  payload: RefTreeSelectPayload,
): BranchSelectionEvent {
  return {
    entry: payload.entry,
    refName: payload.entry.fullName,
    shortName: payload.entry.shortName,
    intent: 'BrowseHistory',
    source: payload.source === 'keyboard' ? 'keyboard' : 'click',
  };
}

/** 由 RefTree 双击载荷构建 Checkout 分支事件 */
export function buildBranchCheckoutEvent(
  payload: RefTreeSelectPayload,
): BranchSelectionEvent {
  return {
    entry: payload.entry,
    refName: payload.entry.fullName,
    shortName: payload.entry.shortName,
    intent: 'Checkout',
    source: 'double_click',
  };
}

/** 由右键菜单 Checkout 动作构建分支事件 */
export function buildBranchContextCheckoutEvent(
  entry: RefEntry,
  intent: RefSelectionIntent = 'Checkout',
): BranchSelectionEvent {
  return {
    entry,
    refName: entry.fullName,
    shortName: entry.shortName,
    intent,
    source: 'context_menu',
  };
}

/** 构建分支右键菜单动作回调载荷 */
export function buildBranchContextActionEvent(
  action: BranchContextMenuItem['id'],
  entry: RefEntry,
): BranchContextActionEvent {
  const event: BranchContextActionEvent = {
    action,
    entry,
    refName: entry.fullName,
    shortName: entry.shortName,
  };
  if (action === 'checkout') {
    event.intent = 'Checkout';
  }
  return event;
}
