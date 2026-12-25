// AI 生成快捷键平台检测、提示文案与事件匹配

import { getActionById, normalizeShortcut } from '$lib/actions';
import type { AiKeyboardEventLike } from './ai-types';
import { AI_GENERATE_ACTION_ID, type AiShortcutPlatform } from './types';

const IGNORED_AI_MODIFIER_KEYS: ReadonlySet<string> = new Set([
  'Meta',
  'Control',
  'Alt',
  'Shift',
  'CapsLock',
]);

/** 检测当前运行环境的快捷键平台家族（macOS vs Windows/Linux） */
export function detectAiShortcutPlatform(): AiShortcutPlatform {
  if (typeof navigator === 'undefined') {
    return 'macos';
  }
  const source = `${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`;
  return /Mac|iPhone|iPad|iPod/i.test(source) ? 'macos' : 'windows';
}

/** 从冻结动作目录读取 `composer.ai_generate` 在指定平台的标准快捷键提示文本 */
export function getAiGenerateShortcutLabel(
  platform: AiShortcutPlatform = detectAiShortcutPlatform(),
): string {
  const action = getActionById(AI_GENERATE_ACTION_ID);
  const shortcut =
    platform === 'macos' ? action?.macosShortcut : action?.windowsShortcut;
  return shortcut ?? (platform === 'macos' ? 'Cmd+Shift+G' : 'Ctrl+Shift+G');
}

/** 将键盘事件归一化为与 ACTION_CATALOG 一致的快捷键表达式 */
export function formatAiKeyboardEventShortcut(
  event: AiKeyboardEventLike,
  platform: AiShortcutPlatform,
): string | null {
  if (!event.key && !event.code) {
    return null;
  }
  if (IGNORED_AI_MODIFIER_KEYS.has(event.key)) {
    return null;
  }

  const parts: string[] = [];
  if (platform === 'macos') {
    if (event.metaKey) {
      parts.push('Cmd');
    }
    if (event.ctrlKey) {
      parts.push('Ctrl');
    }
  } else {
    if (event.ctrlKey) {
      parts.push('Ctrl');
    }
    if (event.metaKey) {
      parts.push('Meta');
    }
  }

  if (event.altKey) {
    parts.push('Alt');
  }
  if (event.shiftKey) {
    parts.push('Shift');
  }

  let keyToken = event.key === ' ' || event.code === 'Space' ? 'Space' : event.key;
  if (event.code) {
    const keyMatch = /^Key([A-Z])$/.exec(event.code);
    const digitMatch = /^Digit([0-9])$/.exec(event.code);
    if (event.altKey && keyMatch) {
      keyToken = keyMatch[1];
    } else if (event.altKey && digitMatch) {
      keyToken = digitMatch[1];
    } else if ((!keyToken || keyToken.length === 0) && keyMatch) {
      keyToken = keyMatch[1];
    }
  }

  parts.push(keyToken);
  const normalized = normalizeShortcut(parts.join('+'));
  return normalized.length > 0 ? normalized : null;
}

/** 判定键盘事件是否精确命中当前平台下的 AI 生成快捷键（Cmd+Shift+G / Ctrl+Shift+G） */
export function matchesAiGenerateShortcut(
  event: AiKeyboardEventLike,
  platform: AiShortcutPlatform = detectAiShortcutPlatform(),
): boolean {
  const expected = normalizeShortcut(getAiGenerateShortcutLabel(platform));
  const actual = formatAiKeyboardEventShortcut(event, platform);
  return actual !== null && expected.length > 0 && actual === expected;
}
