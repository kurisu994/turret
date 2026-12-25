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

/** 分支上下文菜单视口钳位配置 */
export interface BranchContextMenuPositionOptions {
  /** 菜单当前条目列表（在 DOM 实测前用于更准确估算多行菜单高度） */
  items?: readonly BranchContextMenuItem[];
  /** 实测菜单宽度（来自 getBoundingClientRect().width） */
  measuredWidth?: number | null;
  /** 实测菜单高度（来自 getBoundingClientRect().height） */
  measuredHeight?: number | null;
  /** 视口宽度覆盖（省略时读取 window.innerWidth） */
  viewportWidth?: number;
  /** 视口高度覆盖（省略时读取 window.innerHeight） */
  viewportHeight?: number;
  /** 距视口四边的最小安全边距（默认 8px） */
  margin?: number;
}

/** 分支上下文菜单计算后的视口定位坐标与尺寸 */
export interface BranchContextMenuPosition {
  left: number;
  top: number;
  width: number;
  height: number;
  flippedX: boolean;
  flippedY: boolean;
}

/** 与 src/app.css 对齐的窄窗阈值及默认菜单最大宽度、保守高度估算 */
const NARROW_VIEWPORT_BREAKPOINT = 960;
const DEFAULT_MENU_WIDTH_REGULAR = 280;
const DEFAULT_MENU_WIDTH_NARROW = 244;
const DEFAULT_MENU_HEIGHT_FALLBACK = 380;
const DEFAULT_VIEWPORT_MARGIN = 8;

/** 估算分支上下文菜单的渲染宽高（优先采用实测宽高，否则按视口自适应宽度与菜单项多行说明保守估算） */
export function estimateBranchContextMenuSize(
  options: BranchContextMenuPositionOptions = {},
  viewportWidth?: number,
): { width: number; height: number } {
  const isNarrow =
    typeof viewportWidth === 'number' &&
    Number.isFinite(viewportWidth) &&
    viewportWidth <= NARROW_VIEWPORT_BREAKPOINT;

  const fallbackWidth = isNarrow
    ? DEFAULT_MENU_WIDTH_NARROW
    : DEFAULT_MENU_WIDTH_REGULAR;

  const width =
    typeof options.measuredWidth === 'number' &&
    Number.isFinite(options.measuredWidth) &&
    options.measuredWidth > 0
      ? Math.ceil(options.measuredWidth)
      : fallbackWidth;

  if (
    typeof options.measuredHeight === 'number' &&
    Number.isFinite(options.measuredHeight) &&
    options.measuredHeight > 0
  ) {
    return {
      width,
      height: Math.ceil(options.measuredHeight),
    };
  }

  const items = options.items;
  if (!items || items.length === 0) {
    return {
      width,
      height: DEFAULT_MENU_HEIGHT_FALLBACK,
    };
  }

  // 外层 padding/border(10) + 菜单头部(28) + 可选分隔线(6)
  let estimatedHeight = 38;
  const charsPerLine = width <= DEFAULT_MENU_WIDTH_NARROW ? 14 : 18;
  for (const item of items) {
    if (item.id === 'merge_into_current') {
      estimatedHeight += 6;
    }
    // 单项基础高度（label + padding + gap）
    estimatedHeight += 28;
    const subText =
      item.disabled && item.disabledReason
        ? item.disabledReason
        : !item.disabled && item.description
          ? item.description
          : null;
    if (subText && subText.trim().length > 0) {
      const lines = Math.max(1, Math.ceil(subText.trim().length / charsPerLine));
      estimatedHeight += lines * 16 + 2;
    }
  }

  return {
    width,
    height: estimatedHeight,
  };
}

/**
 * 计算分支上下文菜单的视口定位结果：
 * - 右侧/下方空间不足时优先向左/向上翻转，若翻转后越界则钳位至安全边距内；
 * - 严格保障 left >= margin、top >= margin，且当视口可容纳时满足 left + width <= vw - margin、top + height <= vh - margin。
 */
export function computeBranchContextMenuPosition(
  contextMenu: BranchContextMenuState | null,
  options: BranchContextMenuPositionOptions = {},
): BranchContextMenuPosition | null {
  if (contextMenu === null) {
    return null;
  }
  if (contextMenu.clientX <= 0 && contextMenu.clientY <= 0) {
    return null;
  }

  const margin =
    typeof options.margin === 'number' &&
    Number.isFinite(options.margin) &&
    options.margin >= 0
      ? Math.round(options.margin)
      : DEFAULT_VIEWPORT_MARGIN;

  const viewportWidth =
    typeof options.viewportWidth === 'number' &&
    Number.isFinite(options.viewportWidth) &&
    options.viewportWidth > 0
      ? options.viewportWidth
      : typeof window !== 'undefined' &&
          Number.isFinite(window.innerWidth) &&
          window.innerWidth > 0
        ? window.innerWidth
        : null;

  const viewportHeight =
    typeof options.viewportHeight === 'number' &&
    Number.isFinite(options.viewportHeight) &&
    options.viewportHeight > 0
      ? options.viewportHeight
      : typeof window !== 'undefined' &&
          Number.isFinite(window.innerHeight) &&
          window.innerHeight > 0
        ? window.innerHeight
        : null;

  const estimated = estimateBranchContextMenuSize(
    options,
    viewportWidth ?? undefined,
  );

  const effectiveWidth =
    viewportWidth !== null
      ? Math.min(estimated.width, Math.max(0, viewportWidth - margin * 2))
      : estimated.width;
  const effectiveHeight =
    viewportHeight !== null
      ? Math.min(estimated.height, Math.max(0, viewportHeight - margin * 2))
      : estimated.height;

  let left = contextMenu.clientX;
  let flippedX = false;
  if (viewportWidth !== null) {
    const maxLeft = Math.max(margin, viewportWidth - margin - effectiveWidth);
    if (contextMenu.clientX + effectiveWidth > viewportWidth - margin) {
      flippedX = true;
      const flippedLeft = contextMenu.clientX - effectiveWidth;
      left =
        flippedLeft >= margin
          ? Math.min(flippedLeft, maxLeft)
          : maxLeft;
    }
    left = Math.max(margin, Math.min(left, maxLeft));
  } else {
    left = Math.max(margin, left);
  }

  let top = contextMenu.clientY;
  let flippedY = false;
  if (viewportHeight !== null) {
    const maxTop = Math.max(margin, viewportHeight - margin - effectiveHeight);
    if (contextMenu.clientY + effectiveHeight > viewportHeight - margin) {
      flippedY = true;
      const flippedTop = contextMenu.clientY - effectiveHeight;
      top =
        flippedTop >= margin
          ? Math.min(flippedTop, maxTop)
          : maxTop;
    }
    top = Math.max(margin, Math.min(top, maxTop));
  } else {
    top = Math.max(margin, top);
  }

  return {
    left: Math.round(left),
    top: Math.round(top),
    width: Math.round(effectiveWidth),
    height: Math.round(effectiveHeight),
    flippedX,
    flippedY,
  };
}

/** 计算分支上下文菜单的固定定位样式，窗口边缘自动翻转并钳位 */
export function computeBranchContextMenuPositionStyle(
  contextMenu: BranchContextMenuState | null,
  options: BranchContextMenuPositionOptions = {},
): string | undefined {
  const pos = computeBranchContextMenuPosition(contextMenu, options);
  if (pos === null) {
    return undefined;
  }
  return `left: ${pos.left}px; top: ${pos.top}px;`;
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
