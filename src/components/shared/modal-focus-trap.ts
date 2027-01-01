// 通用模态对话框无障碍焦点工具：支持打开前焦点捕获、关闭焦点恢复与 Tab / Shift+Tab 模态内循环。

/** 可安全恢复的焦点句柄 */
export interface ModalCapturedFocus {
  readonly element: HTMLElement;
  restore(): void;
}

const FOCUSABLE_SELECTOR = 'button,a,input,select,textarea,[tabindex]';

/** 捕获打开模态框前当前活跃焦点元素（兼容测试内存渲染环境） */
export function captureModalPreviousFocus(): ModalCapturedFocus | null {
  if (typeof document === 'undefined') {
    return null;
  }
  const active = document.activeElement;
  if (
    active === null ||
    typeof active !== 'object' ||
    typeof Reflect.get(active, 'focus') !== 'function'
  ) {
    return null;
  }
  const element = active as HTMLElement;
  return {
    element,
    restore(): void {
      if (
        typeof Reflect.get(element, 'isConnected') === 'boolean' &&
        !element.isConnected
      ) {
        return;
      }
      if (Reflect.get(element, 'disabled') === true) {
        return;
      }
      element.focus?.();
    },
  };
}

/** 收集容器内全部当前可聚焦且未禁用的元素（支持浏览器 DOM 与测试节点树） */
export function collectModalFocusableElements(
  container: HTMLElement | null,
): HTMLElement[] {
  if (container === null) {
    return [];
  }
  if (typeof container.querySelectorAll === 'function') {
    const rawList = Array.from(container.querySelectorAll(FOCUSABLE_SELECTOR));
    return rawList.filter((node): node is HTMLElement => isElementFocusable(node));
  }
  const collected: HTMLElement[] = [];
  const visit = (node: unknown): void => {
    if (node === null || typeof node !== 'object') {
      return;
    }
    const children = Reflect.get(node, 'children');
    if (Array.isArray(children)) {
      for (const child of children) {
        if (isElementFocusable(child)) {
          collected.push(child as HTMLElement);
        }
        visit(child);
      }
    }
  };
  visit(container);
  return collected;
}

function isElementFocusable(node: unknown): boolean {
  if (node === null || typeof node !== 'object') {
    return false;
  }
  if (Reflect.get(node, 'disabled') === true) {
    return false;
  }
  const getAttribute = Reflect.get(node, 'getAttribute');
  if (typeof getAttribute === 'function') {
    const disabledAttr = (getAttribute as (name: string) => string | null).call(
      node,
      'disabled',
    );
    if (disabledAttr !== null) {
      return false;
    }
    const tabIndexAttr = (getAttribute as (name: string) => string | null).call(
      node,
      'tabindex',
    );
    if (tabIndexAttr === '-1') {
      return false;
    }
  }
  const tabIndexProp = Reflect.get(node, 'tabIndex');
  if (typeof tabIndexProp === 'number' && tabIndexProp < 0) {
    return false;
  }
  const tagName = String(Reflect.get(node, 'tagName') ?? '').toUpperCase();
  if (
    tagName === 'BUTTON' ||
    tagName === 'INPUT' ||
    tagName === 'SELECT' ||
    tagName === 'TEXTAREA' ||
    tagName === 'A'
  ) {
    if (tagName === 'INPUT') {
      const inputType = String(Reflect.get(node, 'type') ?? '').toLowerCase();
      if (inputType === 'hidden') {
        return false;
      }
    }
    if (tagName === 'A') {
      const hrefAttr =
        typeof getAttribute === 'function'
          ? (getAttribute as (name: string) => string | null).call(node, 'href')
          : null;
      const hrefProp = Reflect.get(node, 'href');
      if (hrefAttr === null && (typeof hrefProp !== 'string' || hrefProp.length === 0)) {
        return false;
      }
    }
    return true;
  }
  return typeof tabIndexProp === 'number' && tabIndexProp >= 0;
}

/**
 * 处理模态框内的 Tab / Shift+Tab 键盘事件，将焦点严格约束在模态容器内循环：
 * - 焦点在末元素按 Tab 回到首元素，焦点在首元素按 Shift+Tab 回到末元素；
 * - 焦点若漂移至模态容器外，立即拉回对应端点的可聚焦元素。
 */
export function handleModalTabCycle(
  event: KeyboardEvent,
  dialogEl: HTMLElement | null,
): boolean {
  if (event.key !== 'Tab' || dialogEl === null) {
    return false;
  }
  const focusables = collectModalFocusableElements(dialogEl);
  if (focusables.length === 0) {
    event.preventDefault();
    event.stopPropagation();
    dialogEl.focus?.();
    return true;
  }
  const first = focusables[0];
  const last = focusables[focusables.length - 1];
  const active =
    typeof document !== 'undefined' ? (document.activeElement as HTMLElement | null) : null;
  const activeIndex = active !== null ? focusables.indexOf(active) : -1;

  if (event.shiftKey) {
    if (activeIndex <= 0) {
      event.preventDefault();
      event.stopPropagation();
      last.focus?.();
      return true;
    }
    return false;
  }

  if (activeIndex < 0 || activeIndex >= focusables.length - 1) {
    event.preventDefault();
    event.stopPropagation();
    first.focus?.();
    return true;
  }
  return false;
}
