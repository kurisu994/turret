// 真实 DOM 焦点作用域与文本输入态解析

import type { FocusScope } from '$lib/actions';
import type { DomFocusElementLike, ResolvedDomFocusContext } from './ai-types';

const VALID_DOM_FOCUS_SCOPES: ReadonlySet<FocusScope> = new Set<FocusScope>([
  'global',
  'bookmarks',
  'sidebar',
  'working_copy',
  'file_list',
  'composer',
  'commit_list',
  'stash_list',
  'diff_viewer',
  'text_input',
]);

const NON_TEXT_INPUT_TYPES: ReadonlySet<string> = new Set([
  'button',
  'checkbox',
  'color',
  'file',
  'hidden',
  'image',
  'radio',
  'range',
  'reset',
  'submit',
]);

function asDomElementLike(value: unknown): DomFocusElementLike | null {
  if (value === null || typeof value !== 'object') {
    return null;
  }
  const candidate = value as DomFocusElementLike;
  if (
    typeof candidate.tagName === 'string' ||
    typeof candidate.getAttribute === 'function' ||
    typeof candidate.closest === 'function'
  ) {
    return candidate;
  }
  return null;
}

function isEditableDomElement(el: DomFocusElementLike | null): boolean {
  if (el === null) {
    return false;
  }
  if (el.isContentEditable === true) {
    return true;
  }
  const tag = (el.tagName ?? '').toUpperCase();
  if (tag === 'TEXTAREA') {
    return el.readOnly !== true && el.disabled !== true;
  }
  if (tag === 'INPUT') {
    const inputType = (el.type ?? el.getAttribute?.('type') ?? 'text').toLowerCase();
    if (NON_TEXT_INPUT_TYPES.has(inputType)) {
      return false;
    }
    return el.readOnly !== true && el.disabled !== true;
  }
  return false;
}

function findFocusScopeFromDomElement(el: DomFocusElementLike | null): FocusScope | null {
  if (el === null) {
    return null;
  }
  if (typeof el.closest === 'function') {
    const host = el.closest('[data-focus-scope]');
    const raw = host?.getAttribute?.('data-focus-scope') ?? null;
    if (raw !== null && VALID_DOM_FOCUS_SCOPES.has(raw as FocusScope)) {
      return raw as FocusScope;
    }
  }
  let cursor: DomFocusElementLike | null = el;
  let guard = 0;
  while (cursor !== null && guard < 64) {
    const raw = cursor.getAttribute?.('data-focus-scope') ?? null;
    if (raw !== null && VALID_DOM_FOCUS_SCOPES.has(raw as FocusScope)) {
      return raw as FocusScope;
    }
    cursor = cursor.parentElement ?? null;
    guard += 1;
  }
  return null;
}

/** 基于真实事件目标或 `document.activeElement` 解析当前 DOM 焦点作用域与文本输入态（P1-17） */
export function resolveDomFocusContext(
  target?: EventTarget | Element | DomFocusElementLike | null,
  fallbackScope: FocusScope = 'global',
): ResolvedDomFocusContext {
  const activeEl =
    typeof document !== 'undefined' ? asDomElementLike(document.activeElement) : null;
  const targetEl = asDomElementLike(target);

  // 若事件 target 是有效子元素（而非 window/document/body），优先使用真实焦点元素或 target
  const primaryEl =
    activeEl !== null && (activeEl.tagName ?? '').toUpperCase() !== 'BODY'
      ? activeEl
      : targetEl ?? activeEl;

  const resolvedScope =
    findFocusScopeFromDomElement(primaryEl) ??
    (primaryEl !== targetEl ? findFocusScopeFromDomElement(targetEl) : null) ??
    fallbackScope;

  const isTextInputFocused =
    isEditableDomElement(primaryEl) ||
    (primaryEl !== targetEl && isEditableDomElement(targetEl));

  return {
    focusScope: resolvedScope,
    isTextInputFocused,
  };
}
