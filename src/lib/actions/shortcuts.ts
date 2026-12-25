// 双端快捷键表达式规范化纯函数（统一修饰键顺序与主键规范命名）

const MODIFIER_ORDER: Record<string, number> = {
  Cmd: 1,
  Ctrl: 2,
  Alt: 3,
  Shift: 4,
  Meta: 5,
};

/** 归一化快捷键表达式，统一修饰键顺序与主键大小写 */
export function normalizeShortcut(shortcut: string): string {
  // 单个空格字符需在 trim 之前识别为 Space 键
  if (shortcut === ' ') {
    return 'Space';
  }

  const parts = shortcut
    .split('+')
    .map((part) => (part === ' ' ? 'Space' : part.trim()))
    .filter((part) => part.length > 0);

  if (parts.length === 0) {
    return '';
  }

  const modifiers: string[] = [];
  let primaryKey = '';

  for (const rawPart of parts) {
    const lower = rawPart.toLowerCase();
    if (lower === 'cmd' || lower === 'command' || lower === 'super') {
      if (!modifiers.includes('Cmd')) {
        modifiers.push('Cmd');
      }
    } else if (lower === 'ctrl' || lower === 'control') {
      if (!modifiers.includes('Ctrl')) {
        modifiers.push('Ctrl');
      }
    } else if (lower === 'alt' || lower === 'option' || lower === 'opt') {
      if (!modifiers.includes('Alt')) {
        modifiers.push('Alt');
      }
    } else if (lower === 'shift') {
      if (!modifiers.includes('Shift')) {
        modifiers.push('Shift');
      }
    } else if (lower === 'meta') {
      if (!modifiers.includes('Meta')) {
        modifiers.push('Meta');
      }
    } else {
      primaryKey = normalizePrimaryKey(rawPart);
    }
  }

  modifiers.sort((a, b) => (MODIFIER_ORDER[a] ?? 99) - (MODIFIER_ORDER[b] ?? 99));
  return primaryKey ? [...modifiers, primaryKey].join('+') : modifiers.join('+');
}

/** 归一化快捷键主键（如 Space、Enter、Escape、功能键与单字符大写） */
function normalizePrimaryKey(rawKey: string): string {
  const lower = rawKey.toLowerCase();
  if (lower === ' ' || lower === 'space' || lower === 'spacebar') {
    return 'Space';
  }
  if (lower === 'enter' || lower === 'return') {
    return 'Enter';
  }
  if (lower === 'esc' || lower === 'escape') {
    return 'Escape';
  }
  if (lower === 'tab') {
    return 'Tab';
  }
  if (lower === 'backspace') {
    return 'Backspace';
  }
  if (lower === 'delete' || lower === 'del') {
    return 'Delete';
  }
  if (/^f\d{1,2}$/i.test(rawKey)) {
    return rawKey.toUpperCase();
  }
  if (rawKey.length === 1) {
    return rawKey.toUpperCase();
  }
  return rawKey[0].toUpperCase() + rawKey.slice(1);
}
