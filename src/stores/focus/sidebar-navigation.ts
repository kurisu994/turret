// 侧边栏可见节点选中解析、键盘导航与选择项转换

import { detectKeyboardPlatform } from './keyboard';
import type {
  KeyboardEventLike,
  KeyboardPlatform,
  SidebarKeyActionResult,
  SidebarSelectionItem,
  SidebarVisibleNode,
} from './types';

export function resolveEffectiveSelectedId(params: {
  controlledSelectedId: string | null | undefined;
  uncontrolledSelectedId: string | null;
  visibleNodes: readonly SidebarVisibleNode[];
}): string | null {
  const candidate =
    params.controlledSelectedId !== undefined
      ? params.controlledSelectedId
      : params.uncontrolledSelectedId;

  if (candidate === null) {
    return null;
  }

  const matched = params.visibleNodes.find((node) => node.id === candidate);
  if (!matched || matched.disabled || !matched.selectable) {
    return null;
  }
  return matched.id;
}

/** 计算侧边栏可见节点列表中的下一个可聚焦节点 ID（自动跳过 disabled 占位项） */
export function getNextFocusableNodeId(
  nodes: readonly SidebarVisibleNode[],
  currentId: string | null,
  direction: 'next' | 'prev' | 'first' | 'last',
): string | null {
  const focusable = nodes.filter((node) => !node.disabled);
  if (focusable.length === 0) {
    return null;
  }

  if (direction === 'first') {
    return focusable[0].id;
  }
  if (direction === 'last') {
    return focusable[focusable.length - 1].id;
  }

  const currentIndex =
    currentId === null ? -1 : focusable.findIndex((node) => node.id === currentId);

  if (currentIndex === -1) {
    return direction === 'next' ? focusable[0].id : focusable[focusable.length - 1].id;
  }

  if (direction === 'next') {
    return focusable[Math.min(focusable.length - 1, currentIndex + 1)].id;
  }

  return focusable[Math.max(0, currentIndex - 1)].id;
}

/** 将可见侧边栏节点转换为标准选中项结构 */
export function toSidebarSelectionItem(node: SidebarVisibleNode): SidebarSelectionItem {
  return {
    id: node.id,
    section: node.section,
    kind: node.kind,
    label: node.label,
    fullName: node.fullName,
    copyText: node.copyText,
  };
}

/**
 * 裁决侧边栏树内的键盘操作（方向键移动/展开收起、Enter / Space 确认选中或折叠）。
 * 严禁在侧边栏拦截 Cmd/Ctrl+C（遵守 edit.copy 冻结作用域）或允许选中未交付的禁用项。
 */
export function resolveSidebarKeyAction(
  nodes: readonly SidebarVisibleNode[],
  currentId: string | null,
  event: KeyboardEventLike,
  _platform: KeyboardPlatform = detectKeyboardPlatform(),
): SidebarKeyActionResult {
  if (nodes.length === 0 || event.defaultPrevented === true) {
    return { type: 'none' };
  }

  // 带修饰键的组合快捷键（含 Cmd/Ctrl+C 等）绝不在侧边栏越界拦截
  if (event.metaKey || event.ctrlKey || event.altKey) {
    return { type: 'none' };
  }

  const focusable = nodes.filter((node) => !node.disabled);
  if (focusable.length === 0) {
    return { type: 'none' };
  }

  const currentNode =
    (currentId !== null ? nodes.find((node) => node.id === currentId) : undefined) ??
    focusable[0];

  switch (event.key) {
    case 'ArrowDown': {
      const nextId = getNextFocusableNodeId(nodes, currentNode.id, 'next');
      return nextId ? { type: 'focus', nodeId: nextId } : { type: 'none' };
    }
    case 'ArrowUp': {
      const prevId = getNextFocusableNodeId(nodes, currentNode.id, 'prev');
      return prevId ? { type: 'focus', nodeId: prevId } : { type: 'none' };
    }
    case 'Home': {
      const firstId = getNextFocusableNodeId(nodes, currentNode.id, 'first');
      return firstId ? { type: 'focus', nodeId: firstId } : { type: 'none' };
    }
    case 'End': {
      const lastId = getNextFocusableNodeId(nodes, currentNode.id, 'last');
      return lastId ? { type: 'focus', nodeId: lastId } : { type: 'none' };
    }
    case 'ArrowRight': {
      if (currentNode.disabled) {
        return { type: 'none' };
      }
      if (currentNode.expandable && !currentNode.expanded) {
        return { type: 'expand', nodeId: currentNode.id };
      }
      if (currentNode.expandable && currentNode.expanded) {
        const firstChild = nodes.find(
          (node) => node.parentId === currentNode.id && !node.disabled,
        );
        return firstChild ? { type: 'focus', nodeId: firstChild.id } : { type: 'none' };
      }
      return { type: 'none' };
    }
    case 'ArrowLeft': {
      if (!currentNode.disabled && currentNode.expandable && currentNode.expanded) {
        return { type: 'collapse', nodeId: currentNode.id };
      }
      if (currentNode.parentId !== null) {
        const parentNode = nodes.find(
          (node) => node.id === currentNode.parentId && !node.disabled,
        );
        return parentNode ? { type: 'focus', nodeId: parentNode.id } : { type: 'none' };
      }
      return { type: 'none' };
    }
    case 'Enter':
    case ' ':
    case 'Spacebar': {
      if (currentNode.disabled) {
        return { type: 'none' };
      }
      if (currentNode.kind === 'section' || currentNode.kind === 'branch_folder') {
        return { type: 'toggle', nodeId: currentNode.id };
      }
      if (currentNode.selectable) {
        return { type: 'select', node: currentNode };
      }
      return { type: 'none' };
    }
    default: {
      if (event.code === 'Space') {
        if (currentNode.disabled) {
          return { type: 'none' };
        }
        if (currentNode.kind === 'section' || currentNode.kind === 'branch_folder') {
          return { type: 'toggle', nodeId: currentNode.id };
        }
        if (currentNode.selectable) {
          return { type: 'select', node: currentNode };
        }
      }
      return { type: 'none' };
    }
  }
}
