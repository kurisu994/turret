import './app.css';
import { mount } from 'svelte';
import App from './App.svelte';

const CONTEXT_MENU_ALLOW_SELECTOR =
  'input, textarea, [contenteditable="true"], [data-allow-contextmenu="true"], .diff-content, .commit-details-selectable';

export interface ContextMenuTargetLike {
  closest?: (selector: string) => unknown;
  parentElement?: ContextMenuTargetLike | null;
}

/**
 * 统一桌面右键事件裁决：仅对文本输入控件、严格显式声明区域、Diff 内容与 Commit 详情放行右键菜单。
 */
export function shouldAllowContextMenu(target: unknown): boolean {
  if (target === null || target === undefined || typeof target !== 'object') {
    return false;
  }

  const candidate = target as ContextMenuTargetLike;
  if (typeof candidate.closest === 'function') {
    return candidate.closest(CONTEXT_MENU_ALLOW_SELECTOR) !== null;
  }

  if (candidate.parentElement && typeof candidate.parentElement.closest === 'function') {
    return candidate.parentElement.closest(CONTEXT_MENU_ALLOW_SELECTOR) !== null;
  }

  return false;
}

/**
 * 全局屏蔽浏览器默认右键菜单，非允许区域阻止默认弹窗。
 */
export function handleGlobalContextMenu(event: Pick<MouseEvent, 'target' | 'preventDefault'>): void {
  if (shouldAllowContextMenu(event.target)) {
    return;
  }

  event.preventDefault();
}

if (typeof window !== 'undefined' && typeof document !== 'undefined') {
  window.addEventListener('contextmenu', handleGlobalContextMenu);

  const targetElement = document.getElementById('app');
  if (!targetElement) {
    throw new Error('Missing #app mount container.');
  }

  mount(App, {
    target: targetElement,
  });
}
