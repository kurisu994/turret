// 双端统一动作目录、菜单路径、快捷键、合法 Tauri 事件名与焦点优先级契约

import type { CommandError } from './ipc';

/** Tauri 2.13.1 合法全局动作事件名（不含 '.'，仅允许字母、数字、'-'、'/'、':'、'_'） */
export const TAURI_ACTION_EVENT_NAME = 'turret:action';

/** 动作所属十大分类 */
export type ActionCategory =
  | 'application'
  | 'file'
  | 'edit'
  | 'view'
  | 'repository'
  | 'branch'
  | 'remote'
  | 'window'
  | 'help'
  | 'settings';

/** 界面区域焦点作用域（与 isTextInputFocused 正交） */
export type FocusScope =
  | 'global'
  | 'bookmarks'
  | 'sidebar'
  | 'working_copy'
  | 'file_list'
  | 'composer'
  | 'commit_list'
  | 'stash_list'
  | 'diff_viewer'
  | 'text_input';

/** 文本输入框聚焦时的快捷键裁决优先级 */
export type TextInputPriority =
  | 'native_first'
  | 'app_handles'
  | 'disabled_in_text_input';

/** 动作启用前提条件 */
export interface ActionEnablementRule {
  requiresRepo: boolean;
  requiresNonEmptySelection?: boolean;
  requiresStagedChanges?: boolean;
  requiresUnstagedChanges?: boolean;
  requiresActiveOperation?: boolean;
  requiresUpstream?: boolean;
  disabledDuringBusy?: boolean;
}

/** 冻结的双端动作定义 */
export interface ActionDefinition {
  id: string;
  title: string;
  category: ActionCategory;
  macosMenuPath: readonly string[];
  windowsMenuPath: readonly string[];
  macosShortcut: string | null;
  windowsShortcut: string | null;
  focusScopes: readonly FocusScope[];
  enabledWhen: ActionEnablementRule;
  textInputPriority: TextInputPriority;
  checkable: boolean;
  implementedInWave: string;
  eventId: string;
  cancellable: boolean;
  platformDifferenceNote?: string;
}

/** ActionDefinition 兼容别名 */
export type ActionCatalogEntry = ActionDefinition;

/** 动作执行与快捷键裁决的实时上下文 */
export interface ActionRuntimeContext {
  focusScope: FocusScope;
  isTextInputFocused: boolean;
  hasRepo: boolean;
  hasSelection: boolean;
  hasStagedChanges: boolean;
  hasUnstagedChanges: boolean;
  hasActiveOperation: boolean;
  hasUpstream: boolean;
  isBusy: boolean;
  /** 是否处于已就绪且允许仅修改提交说明的 Amend 模式（统一放行 repo.commit 与 composer.ai_generate，消除 App 与 Toolbar 启用矛盾） */
  allowMessageOnlyAmend?: boolean;
}

/** 动作派发未执行原因 */
export type ActionDispatchSkipReason =
  | 'not_found'
  | 'not_implemented'
  | 'no_handler'
  | 'disabled'
  | 'handler_error'
  | 'yielded_to_text_input';

/** 动作派发结果 */
export interface ActionDispatchResult {
  actionId: string;
  executed: boolean;
  reason?: ActionDispatchSkipReason;
  error?: CommandError;
}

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

/** 10P 冻结全量双端动作目录（共 43 项，覆盖全部 10 个分类；eventId 严格遵循 Tauri 2.13.1 无 '.' 命名规则） */
export const ACTION_CATALOG: readonly ActionDefinition[] = [
  // 1. Application & Settings
  {
    id: 'app.about',
    title: 'About Turret',
    category: 'application',
    macosMenuPath: ['Turret', 'About Turret'],
    windowsMenuPath: ['Help', 'About Turret'],
    macosShortcut: null,
    windowsShortcut: null,
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '10P',
    eventId: 'turret:action:app/about',
    cancellable: false,
    platformDifferenceNote: 'macOS 归属应用主菜单，Windows 归属 Help 菜单。',
  },
  {
    id: 'app.settings',
    title: 'Settings...',
    category: 'settings',
    macosMenuPath: ['Turret', 'Settings...'],
    windowsMenuPath: ['File', 'Settings...'],
    macosShortcut: 'Cmd+,',
    windowsShortcut: 'Ctrl+,',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '10D.4',
    eventId: 'turret:action:app/settings',
    cancellable: false,
    platformDifferenceNote: 'macOS 位于应用菜单，Windows 位于 File 菜单。',
  },
  {
    id: 'app.quick_actions',
    title: 'Quick Actions...',
    category: 'application',
    macosMenuPath: ['View', 'Quick Actions...'],
    windowsMenuPath: ['View', 'Quick Actions...'],
    macosShortcut: 'Cmd+Shift+A',
    windowsShortcut: 'Alt+Shift+A',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '30A.3',
    eventId: 'turret:action:app/quick_actions',
    cancellable: true,
    platformDifferenceNote: 'Windows 使用 Alt+Shift+A 以保留 Ctrl+Shift+A 给 Stage All。',
  },
  {
    id: 'app.quit',
    title: 'Quit Turret',
    category: 'application',
    macosMenuPath: ['Turret', 'Quit Turret'],
    windowsMenuPath: ['File', 'Exit'],
    macosShortcut: 'Cmd+Q',
    windowsShortcut: 'Alt+F4',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '10P',
    eventId: 'turret:action:app/quit',
    cancellable: false,
    platformDifferenceNote: '遵循平台各自退出菜单命名与标准快捷键。',
  },

  // 2. File
  {
    id: 'repo.open_quickly',
    title: 'Open Quickly...',
    category: 'file',
    macosMenuPath: ['File', 'Open Quickly...'],
    windowsMenuPath: ['File', 'Open Quickly...'],
    macosShortcut: 'Cmd+Shift+O',
    windowsShortcut: 'Ctrl+O',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '11B.1',
    eventId: 'turret:action:repo/open_quickly',
    cancellable: true,
    platformDifferenceNote: '对齐官方 Tower 双端键位：macOS Cmd+Shift+O / Windows Ctrl+O。',
  },
  {
    id: 'file.open_repo',
    title: 'Open Repository...',
    category: 'file',
    macosMenuPath: ['File', 'Open Repository...'],
    windowsMenuPath: ['File', 'Open Repository...'],
    macosShortcut: 'Cmd+O',
    windowsShortcut: 'Ctrl+Shift+O',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '10E.3',
    eventId: 'turret:action:file/open_repo',
    cancellable: true,
    platformDifferenceNote: 'Windows 下 Ctrl+O 已固定分配给 Open Quickly。',
  },
  {
    id: 'file.clone_repo',
    title: 'Clone Repository...',
    category: 'file',
    macosMenuPath: ['File', 'Clone Repository...'],
    windowsMenuPath: ['File', 'Clone Repository...'],
    macosShortcut: 'Cmd+Shift+N',
    windowsShortcut: 'Ctrl+Shift+N',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '11D.1',
    eventId: 'turret:action:file/clone_repo',
    cancellable: true,
  },
  {
    id: 'file.init_repo',
    title: 'New Local Repository...',
    category: 'file',
    macosMenuPath: ['File', 'New Local Repository...'],
    windowsMenuPath: ['File', 'New Local Repository...'],
    macosShortcut: 'Cmd+Alt+N',
    windowsShortcut: 'Ctrl+Alt+N',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '11A.3',
    eventId: 'turret:action:file/init_repo',
    cancellable: false,
  },
  {
    id: 'file.close_window',
    title: 'Close Window',
    category: 'file',
    macosMenuPath: ['File', 'Close Window'],
    windowsMenuPath: ['File', 'Close Window'],
    macosShortcut: 'Cmd+W',
    windowsShortcut: 'Ctrl+W',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '10P',
    eventId: 'turret:action:file/close_window',
    cancellable: false,
  },

  // 3. Edit
  {
    id: 'edit.undo',
    title: 'Undo',
    category: 'edit',
    macosMenuPath: ['Edit', 'Undo'],
    windowsMenuPath: ['Edit', 'Undo'],
    macosShortcut: 'Cmd+Z',
    windowsShortcut: 'Ctrl+Z',
    focusScopes: ['global', 'text_input'],
    enabledWhen: { requiresRepo: true, disabledDuringBusy: true },
    textInputPriority: 'native_first',
    checkable: false,
    implementedInWave: '20C.3',
    eventId: 'turret:action:edit/undo',
    cancellable: false,
    platformDifferenceNote: '文本输入焦点优先走系统原生编辑撤销，非输入焦点执行分级仓库撤销栈。',
  },
  {
    id: 'edit.redo',
    title: 'Redo',
    category: 'edit',
    macosMenuPath: ['Edit', 'Redo'],
    windowsMenuPath: ['Edit', 'Redo'],
    macosShortcut: 'Cmd+Shift+Z',
    windowsShortcut: 'Ctrl+Y',
    focusScopes: ['global', 'text_input'],
    enabledWhen: { requiresRepo: true, disabledDuringBusy: true },
    textInputPriority: 'native_first',
    checkable: false,
    implementedInWave: '20C.3',
    eventId: 'turret:action:edit/redo',
    cancellable: false,
    platformDifferenceNote: '遵循平台原生 Redo 键位（macOS Cmd+Shift+Z / Windows Ctrl+Y）。',
  },
  {
    id: 'edit.cut',
    title: 'Cut',
    category: 'edit',
    macosMenuPath: ['Edit', 'Cut'],
    windowsMenuPath: ['Edit', 'Cut'],
    macosShortcut: 'Cmd+X',
    windowsShortcut: 'Ctrl+X',
    focusScopes: ['text_input'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'native_first',
    checkable: false,
    implementedInWave: '10P',
    eventId: 'turret:action:edit/cut',
    cancellable: false,
  },
  {
    id: 'edit.copy',
    title: 'Copy',
    category: 'edit',
    macosMenuPath: ['Edit', 'Copy'],
    windowsMenuPath: ['Edit', 'Copy'],
    macosShortcut: 'Cmd+C',
    windowsShortcut: 'Ctrl+C',
    focusScopes: ['text_input', 'diff_viewer', 'commit_list'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'native_first',
    checkable: false,
    implementedInWave: '10P',
    eventId: 'turret:action:edit/copy',
    cancellable: false,
  },
  {
    id: 'edit.paste',
    title: 'Paste',
    category: 'edit',
    macosMenuPath: ['Edit', 'Paste'],
    windowsMenuPath: ['Edit', 'Paste'],
    macosShortcut: 'Cmd+V',
    windowsShortcut: 'Ctrl+V',
    focusScopes: ['text_input'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'native_first',
    checkable: false,
    implementedInWave: '10P',
    eventId: 'turret:action:edit/paste',
    cancellable: false,
  },
  {
    id: 'edit.select_all',
    title: 'Select All',
    category: 'edit',
    macosMenuPath: ['Edit', 'Select All'],
    windowsMenuPath: ['Edit', 'Select All'],
    macosShortcut: 'Cmd+A',
    windowsShortcut: 'Ctrl+A',
    focusScopes: ['text_input', 'file_list', 'diff_viewer'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'native_first',
    checkable: false,
    implementedInWave: '10P',
    eventId: 'turret:action:edit/select_all',
    cancellable: false,
  },

  // 4. View
  {
    id: 'view.working_copy',
    title: 'Working Copy',
    category: 'view',
    macosMenuPath: ['View', 'Working Copy'],
    windowsMenuPath: ['View', 'Working Copy'],
    macosShortcut: 'Cmd+1',
    windowsShortcut: 'Ctrl+1',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'disabled_in_text_input',
    checkable: true,
    implementedInWave: '10P',
    eventId: 'turret:action:view/working_copy',
    cancellable: false,
  },
  {
    id: 'view.history',
    title: 'History',
    category: 'view',
    macosMenuPath: ['View', 'History'],
    windowsMenuPath: ['View', 'History'],
    macosShortcut: 'Cmd+2',
    windowsShortcut: 'Ctrl+2',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: true },
    textInputPriority: 'disabled_in_text_input',
    checkable: true,
    implementedInWave: '11B.2',
    eventId: 'turret:action:view/history',
    cancellable: false,
  },
  {
    id: 'view.stashes',
    title: 'Stashes',
    category: 'view',
    macosMenuPath: ['View', 'Stashes'],
    windowsMenuPath: ['View', 'Stashes'],
    macosShortcut: 'Cmd+3',
    windowsShortcut: 'Ctrl+3',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: true },
    textInputPriority: 'disabled_in_text_input',
    checkable: true,
    implementedInWave: '12B.4',
    eventId: 'turret:action:view/stashes',
    cancellable: false,
  },
  {
    id: 'view.diff_unified',
    title: 'Unified Diff',
    category: 'view',
    macosMenuPath: ['View', 'Diff', 'Unified'],
    windowsMenuPath: ['View', 'Diff', 'Unified'],
    macosShortcut: 'Cmd+Alt+1',
    windowsShortcut: 'Ctrl+Alt+1',
    focusScopes: ['global', 'diff_viewer'],
    enabledWhen: { requiresRepo: true },
    textInputPriority: 'disabled_in_text_input',
    checkable: true,
    implementedInWave: '10E.1',
    eventId: 'turret:action:view/diff_unified',
    cancellable: false,
  },
  {
    id: 'view.diff_split',
    title: 'Split Diff',
    category: 'view',
    macosMenuPath: ['View', 'Diff', 'Split'],
    windowsMenuPath: ['View', 'Diff', 'Split'],
    macosShortcut: 'Cmd+Alt+2',
    windowsShortcut: 'Ctrl+Alt+2',
    focusScopes: ['global', 'diff_viewer'],
    enabledWhen: { requiresRepo: true },
    textInputPriority: 'disabled_in_text_input',
    checkable: true,
    implementedInWave: '12A.3',
    eventId: 'turret:action:view/diff_split',
    cancellable: false,
  },
  {
    id: 'view.ignore_whitespace',
    title: 'Ignore Whitespace',
    category: 'view',
    macosMenuPath: ['View', 'Diff', 'Ignore Whitespace'],
    windowsMenuPath: ['View', 'Diff', 'Ignore Whitespace'],
    macosShortcut: 'Cmd+Alt+W',
    windowsShortcut: 'Ctrl+Alt+W',
    focusScopes: ['global', 'diff_viewer'],
    enabledWhen: { requiresRepo: true },
    textInputPriority: 'disabled_in_text_input',
    checkable: true,
    implementedInWave: '10E.1',
    eventId: 'turret:action:view/ignore_whitespace',
    cancellable: false,
  },
  {
    id: 'view.toggle_sidebar',
    title: 'Toggle Sidebar',
    category: 'view',
    macosMenuPath: ['View', 'Toggle Sidebar'],
    windowsMenuPath: ['View', 'Toggle Sidebar'],
    macosShortcut: 'Cmd+Alt+S',
    windowsShortcut: 'Ctrl+Alt+S',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: true,
    implementedInWave: '10F.1',
    eventId: 'turret:action:view/toggle_sidebar',
    cancellable: false,
  },

  // 5. Repository & Working Copy
  {
    id: 'working_copy.stage_all',
    title: 'Stage All',
    category: 'repository',
    macosMenuPath: ['Repository', 'Stage All'],
    windowsMenuPath: ['Repository', 'Stage All'],
    macosShortcut: 'Cmd+Shift+E',
    windowsShortcut: 'Ctrl+Shift+A',
    focusScopes: ['global', 'working_copy', 'file_list'],
    enabledWhen: {
      requiresRepo: true,
      requiresUnstagedChanges: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '10C.1',
    eventId: 'turret:action:working_copy/stage_all',
    cancellable: false,
    platformDifferenceNote: '对齐官方 Tower：macOS Cmd+Shift+E / Windows Ctrl+Shift+A。',
  },
  {
    id: 'working_copy.unstage_all',
    title: 'Unstage All',
    category: 'repository',
    macosMenuPath: ['Repository', 'Unstage All'],
    windowsMenuPath: ['Repository', 'Unstage All'],
    macosShortcut: 'Cmd+Shift+U',
    windowsShortcut: 'Ctrl+Shift+U',
    focusScopes: ['global', 'working_copy', 'file_list'],
    enabledWhen: {
      requiresRepo: true,
      requiresStagedChanges: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '10C.1',
    eventId: 'turret:action:working_copy/unstage_all',
    cancellable: false,
  },
  {
    id: 'working_copy.toggle_stage_selected',
    title: 'Stage / Unstage Selected',
    category: 'repository',
    macosMenuPath: ['Repository', 'Stage / Unstage Selected'],
    windowsMenuPath: ['Repository', 'Stage / Unstage Selected'],
    macosShortcut: 'Space',
    windowsShortcut: 'Space',
    focusScopes: ['file_list'],
    enabledWhen: {
      requiresRepo: true,
      requiresNonEmptySelection: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '10B.3',
    eventId: 'turret:action:working_copy/toggle_stage_selected',
    cancellable: false,
  },
  {
    id: 'repo.refresh',
    title: 'Refresh',
    category: 'repository',
    macosMenuPath: ['Repository', 'Refresh'],
    windowsMenuPath: ['Repository', 'Refresh'],
    macosShortcut: 'Cmd+R',
    windowsShortcut: 'F5',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: true },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '10E.3',
    eventId: 'turret:action:repo/refresh',
    cancellable: true,
    platformDifferenceNote: 'macOS 使用 Cmd+R，Windows 使用 F5。',
  },
  {
    id: 'repo.commit',
    title: 'Commit',
    category: 'repository',
    macosMenuPath: ['Repository', 'Commit'],
    windowsMenuPath: ['Repository', 'Commit'],
    macosShortcut: 'Cmd+Enter',
    windowsShortcut: 'Ctrl+Enter',
    focusScopes: ['working_copy', 'composer'],
    enabledWhen: {
      requiresRepo: true,
      requiresStagedChanges: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '10D.2',
    eventId: 'turret:action:repo/commit',
    cancellable: true,
  },
  {
    id: 'composer.ai_generate',
    title: 'Generate Commit Message with AI',
    category: 'repository',
    macosMenuPath: ['Repository', 'Generate Commit Message with AI'],
    windowsMenuPath: ['Repository', 'Generate Commit Message with AI'],
    macosShortcut: 'Cmd+Shift+G',
    windowsShortcut: 'Ctrl+Shift+G',
    focusScopes: ['working_copy', 'composer'],
    enabledWhen: {
      requiresRepo: true,
      requiresStagedChanges: true,
    },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '10E.2',
    eventId: 'turret:action:composer/ai_generate',
    cancellable: true,
  },
  {
    id: 'repo.amend_toggle',
    title: 'Amend Last Commit',
    category: 'repository',
    macosMenuPath: ['Repository', 'Amend Last Commit'],
    windowsMenuPath: ['Repository', 'Amend Last Commit'],
    macosShortcut: 'Cmd+Shift+M',
    windowsShortcut: 'Ctrl+Shift+M',
    focusScopes: ['working_copy', 'composer'],
    enabledWhen: {
      requiresRepo: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'app_handles',
    checkable: true,
    implementedInWave: '11B.3',
    eventId: 'turret:action:repo/amend_toggle',
    cancellable: false,
  },
  {
    id: 'repo.stash_save',
    title: 'Save Stash...',
    category: 'repository',
    macosMenuPath: ['Repository', 'Save Stash...'],
    windowsMenuPath: ['Repository', 'Save Stash...'],
    macosShortcut: 'Cmd+Shift+S',
    windowsShortcut: 'Ctrl+Shift+S',
    focusScopes: ['global', 'working_copy'],
    enabledWhen: {
      requiresRepo: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '12B.4',
    eventId: 'turret:action:repo/stash_save',
    cancellable: true,
  },
  {
    id: 'repo.operation_continue',
    title: 'Continue Operation',
    category: 'repository',
    macosMenuPath: ['Repository', 'Continue Operation'],
    windowsMenuPath: ['Repository', 'Continue Operation'],
    macosShortcut: null,
    windowsShortcut: null,
    focusScopes: ['global', 'working_copy'],
    enabledWhen: {
      requiresRepo: true,
      requiresActiveOperation: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '10C.1',
    eventId: 'turret:action:repo/operation_continue',
    cancellable: true,
  },
  {
    id: 'repo.operation_skip',
    title: 'Skip Current Step',
    category: 'repository',
    macosMenuPath: ['Repository', 'Skip Current Step'],
    windowsMenuPath: ['Repository', 'Skip Current Step'],
    macosShortcut: null,
    windowsShortcut: null,
    focusScopes: ['global', 'working_copy'],
    enabledWhen: {
      requiresRepo: true,
      requiresActiveOperation: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '10C.1',
    eventId: 'turret:action:repo/operation_skip',
    cancellable: true,
  },
  {
    id: 'repo.operation_abort',
    title: 'Abort Operation',
    category: 'repository',
    macosMenuPath: ['Repository', 'Abort Operation'],
    windowsMenuPath: ['Repository', 'Abort Operation'],
    macosShortcut: null,
    windowsShortcut: null,
    focusScopes: ['global', 'working_copy'],
    enabledWhen: {
      requiresRepo: true,
      requiresActiveOperation: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '10C.1',
    eventId: 'turret:action:repo/operation_abort',
    cancellable: false,
  },

  // 6. Branch & Tag
  {
    id: 'branch.new',
    title: 'New Branch...',
    category: 'branch',
    macosMenuPath: ['Branch', 'New Branch...'],
    windowsMenuPath: ['Branch', 'New Branch...'],
    macosShortcut: 'Cmd+B',
    windowsShortcut: 'Ctrl+B',
    focusScopes: ['global', 'sidebar'],
    enabledWhen: {
      requiresRepo: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '11C.1',
    eventId: 'turret:action:branch/new',
    cancellable: false,
  },
  {
    id: 'branch.checkout',
    title: 'Checkout...',
    category: 'branch',
    macosMenuPath: ['Branch', 'Checkout...'],
    windowsMenuPath: ['Branch', 'Checkout...'],
    macosShortcut: 'Cmd+Shift+B',
    windowsShortcut: 'Ctrl+Shift+B',
    focusScopes: ['global', 'sidebar'],
    enabledWhen: {
      requiresRepo: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '11C.1',
    eventId: 'turret:action:branch/checkout',
    cancellable: true,
  },
  {
    id: 'tag.new',
    title: 'New Tag...',
    category: 'branch',
    macosMenuPath: ['Branch', 'New Tag...'],
    windowsMenuPath: ['Branch', 'New Tag...'],
    macosShortcut: 'Cmd+T',
    windowsShortcut: 'Ctrl+T',
    focusScopes: ['global', 'sidebar', 'commit_list'],
    enabledWhen: {
      requiresRepo: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '12E.2',
    eventId: 'turret:action:tag/new',
    cancellable: false,
  },

  // 7. Remote
  {
    id: 'remote.fetch',
    title: 'Fetch',
    category: 'remote',
    macosMenuPath: ['Remote', 'Fetch'],
    windowsMenuPath: ['Remote', 'Fetch'],
    macosShortcut: 'Cmd+Alt+F',
    windowsShortcut: 'Ctrl+Alt+F',
    focusScopes: ['global'],
    enabledWhen: {
      requiresRepo: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '11C.3',
    eventId: 'turret:action:remote/fetch',
    cancellable: true,
  },
  {
    id: 'remote.pull',
    title: 'Pull...',
    category: 'remote',
    macosMenuPath: ['Remote', 'Pull...'],
    windowsMenuPath: ['Remote', 'Pull...'],
    macosShortcut: 'Cmd+Shift+L',
    windowsShortcut: 'Ctrl+Shift+L',
    focusScopes: ['global'],
    enabledWhen: {
      requiresRepo: true,
      requiresUpstream: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '11C.3',
    eventId: 'turret:action:remote/pull',
    cancellable: true,
  },
  {
    id: 'remote.push',
    title: 'Push...',
    category: 'remote',
    macosMenuPath: ['Remote', 'Push...'],
    windowsMenuPath: ['Remote', 'Push...'],
    macosShortcut: 'Cmd+Shift+P',
    windowsShortcut: 'Ctrl+Shift+P',
    focusScopes: ['global'],
    enabledWhen: {
      requiresRepo: true,
      disabledDuringBusy: true,
    },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '11C.3',
    eventId: 'turret:action:remote/push',
    cancellable: true,
  },
  {
    id: 'remote.manage',
    title: 'Manage Remotes...',
    category: 'remote',
    macosMenuPath: ['Remote', 'Manage Remotes...'],
    windowsMenuPath: ['Remote', 'Manage Remotes...'],
    macosShortcut: null,
    windowsShortcut: null,
    focusScopes: ['global', 'sidebar'],
    enabledWhen: { requiresRepo: true },
    textInputPriority: 'disabled_in_text_input',
    checkable: false,
    implementedInWave: '12D.3',
    eventId: 'turret:action:remote/manage',
    cancellable: false,
  },

  // 8. Window
  {
    id: 'window.minimize',
    title: 'Minimize',
    category: 'window',
    macosMenuPath: ['Window', 'Minimize'],
    windowsMenuPath: ['Window', 'Minimize'],
    macosShortcut: 'Cmd+M',
    windowsShortcut: null,
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '10P',
    eventId: 'turret:action:window/minimize',
    cancellable: false,
    platformDifferenceNote: 'Windows 最小化由系统窗口标题栏承担，不占用 Ctrl+M。',
  },
  {
    id: 'window.bookmarks',
    title: 'Bookmarks',
    category: 'window',
    macosMenuPath: ['Window', 'Bookmarks'],
    windowsMenuPath: ['Window', 'Bookmarks'],
    macosShortcut: 'Cmd+0',
    windowsShortcut: 'Ctrl+0',
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '11B.1',
    eventId: 'turret:action:window/bookmarks',
    cancellable: false,
  },

  // 9. Help
  {
    id: 'help.documentation',
    title: 'Turret Documentation',
    category: 'help',
    macosMenuPath: ['Help', 'Turret Documentation'],
    windowsMenuPath: ['Help', 'Turret Documentation'],
    macosShortcut: null,
    windowsShortcut: null,
    focusScopes: ['global'],
    enabledWhen: { requiresRepo: false },
    textInputPriority: 'app_handles',
    checkable: false,
    implementedInWave: '10P',
    eventId: 'turret:action:help/documentation',
    cancellable: false,
  },
];

const ACTION_BY_ID = new Map<string, ActionDefinition>(
  ACTION_CATALOG.map((action) => [action.id, action]),
);

/** 根据 actionId 查找冻结动作定义 */
export function getActionById(id: string): ActionDefinition | undefined {
  return ACTION_BY_ID.get(id);
}

/** 11A 提前接入生产可执行动作的精准白名单（放行 repo.open_quickly，不误开 11B.1 的 window.bookmarks 等未交付动作） */
export const PRODUCTION_EXTRA_DELIVERED_ACTION_IDS: ReadonlySet<string> = new Set([
  'repo.open_quickly',
]);

/** 10F / 11A 生产主壳必须绑定的全量应用级已交付动作 ID 清单（含 repo.open_quickly、10F.1 view.toggle_sidebar 与操作出口） */
export const PRODUCTION_REQUIRED_ACTION_IDS = [
  'app.about',
  'app.settings',
  'view.working_copy',
  'view.diff_unified',
  'view.ignore_whitespace',
  'view.toggle_sidebar',
  'repo.open_quickly',
  'file.open_repo',
  'repo.refresh',
  'repo.commit',
  'composer.ai_generate',
  'working_copy.stage_all',
  'working_copy.unstage_all',
  'working_copy.toggle_stage_selected',
  'repo.operation_continue',
  'repo.operation_skip',
  'repo.operation_abort',
  'help.documentation',
] as const;

/** 交由桌面原生窗口生命周期处理的已交付动作 ID 清单 */
export const WINDOW_LIFECYCLE_ACTION_IDS = [
  'window.minimize',
  'file.close_window',
  'app.quit',
] as const;

/** 文本输入框聚焦期间交由系统/WebView 原生编辑栈处理的动作 ID 清单 */
export const NATIVE_TEXT_EDIT_ACTION_IDS = [
  'edit.cut',
  'edit.copy',
  'edit.paste',
  'edit.select_all',
] as const;

/** 10F 原生菜单与生产主壳统一订阅的已交付动作全集（应用级动作 + 窗口生命周期动作） */
export const PRODUCTION_NATIVE_MENU_ACTION_IDS: readonly string[] = [
  ...PRODUCTION_REQUIRED_ACTION_IDS,
  ...WINDOW_LIFECYCLE_ACTION_IDS,
] as const;

/** 11B 阶段主壳额外接通的视图、Amend 与生产同步动作 ID 清单（与 Rust lib.rs 原生菜单白名单精确一致） */
export const M11B_SHELL_ACTION_IDS = [
  'view.history',
  'window.bookmarks',
  'repo.amend_toggle',
  'remote.fetch',
  'remote.pull',
  'remote.push',
] as const;

/** 11B 主壳额外放行的动作 ID 白名单（保持 PRODUCTION_EXTRA_DELIVERED_ACTION_IDS 对 10E/a14 契约单测向后兼容） */
export const M11B_SHELL_DELIVERED_ACTION_IDS: ReadonlySet<string> = new Set([
  ...PRODUCTION_EXTRA_DELIVERED_ACTION_IDS,
  ...M11B_SHELL_ACTION_IDS,
]);

/** 11B 生产主壳与原生菜单统一同步、监听并分发的完整动作 ID 清单 */
export const M11B_NATIVE_MENU_ACTION_IDS: readonly string[] = [
  ...PRODUCTION_NATIVE_MENU_ACTION_IDS,
  ...M11B_SHELL_ACTION_IDS,
] as const;

/** 动作触发入口来源（用于统一 keyboard 与 native_menu 焦点保护规则） */
export type ActionTriggerSource =
  | 'keyboard'
  | 'native_menu'
  | 'toolbar_button'
  | 'programmatic';

/** 文本输入焦点保护裁决结果 */
export type TextInputFocusGuardDecision =
  | 'allow'
  | 'yielded_to_text_input'
  | 'disabled_in_text_input';

/** 同步至后端原生菜单的单项状态描述 */
export interface NativeMenuSyncItem {
  id: string;
  enabled: boolean;
  checked?: boolean;
}

/** 同步至后端原生菜单的完整窗口上下文与菜单项状态载荷 */
export interface NativeMenuSyncPayload {
  windowLabel: string;
  repoId: string | null;
  selectionEpoch: number;
  items: NativeMenuSyncItem[];
}

/** 构建原生菜单同步项列表时的能力补充上下文 */
export interface BuildNativeMenuSyncItemsOptions {
  actionIds?: readonly string[];
  isChecked?: (actionId: string) => boolean;
  canCommit?: boolean;
  canStage?: boolean;
  canUnstage?: boolean;
  canContinueOperation?: boolean;
  canSkipOperation?: boolean;
  canAbortOperation?: boolean;
  canAiGenerate?: boolean;
  canAmendToggle?: boolean;
  canFetch?: boolean;
  canPull?: boolean;
  canPush?: boolean;
}

/**
 * 统一裁决动作的 `requiresStagedChanges` 前提是否满足：
 * - 普通动作严格要求 `ctx.hasStagedChanges === true`；
 * - 仅修改说明的 Amend 模式（`ctx.allowMessageOnlyAmend === true`）统一放行 `repo.commit` 与 `composer.ai_generate`，
 *   供原生菜单同步（`buildNativeMenuSyncItems`）与工具栏/菜单执行（`Toolbar.svelte`）共用，彻底消除启用判断矛盾。
 */
export function isActionStagedChangesSatisfied(
  action: ActionDefinition,
  ctx: ActionRuntimeContext,
): boolean {
  if (!action.enabledWhen.requiresStagedChanges) {
    return true;
  }
  if (ctx.hasStagedChanges) {
    return true;
  }
  return (
    ctx.allowMessageOnlyAmend === true &&
    (action.id === 'repo.commit' || action.id === 'composer.ai_generate')
  );
}

/**
 * 统一裁决 keyboard 与 native_menu 在文本输入聚焦期间的焦点保护策略：
 * - 非文本输入焦点直接放行；
 * - `keyboard` 路径严格遵循 `action.textInputPriority`（`native_first` 让渡系统编辑栈、`disabled_in_text_input` 禁用）；
 * - `native_menu` 路径对 `working_copy.*` 等列表/仓库写操作与其他非视图的 `disabled_in_text_input` 动作
 *   执行与键盘路径一致的焦点保护，同时保留 `app.settings`（`app_handles`）与 `view.*` 等非破坏性视图切换动作。
 */
export function evaluateTextInputFocusGuard(
  action: ActionDefinition,
  isTextInputFocused: boolean,
  source: ActionTriggerSource,
): TextInputFocusGuardDecision {
  if (!isTextInputFocused) {
    return 'allow';
  }
  if (source === 'keyboard') {
    if (action.textInputPriority === 'native_first') {
      return 'yielded_to_text_input';
    }
    if (action.textInputPriority === 'disabled_in_text_input') {
      return 'disabled_in_text_input';
    }
    return 'allow';
  }
  if (source === 'native_menu') {
    if (action.textInputPriority === 'native_first') {
      return 'yielded_to_text_input';
    }
    if (action.textInputPriority === 'disabled_in_text_input') {
      if (action.category === 'view') {
        return 'allow';
      }
      return 'disabled_in_text_input';
    }
    return 'allow';
  }
  return 'allow';
}

/** 依据统一焦点保护规则与当前仓库能力构建原生菜单同步项列表 */
export function buildNativeMenuSyncItems(
  ctx: ActionRuntimeContext,
  options?: BuildNativeMenuSyncItemsOptions,
): NativeMenuSyncItem[] {
  const actionIds = options?.actionIds ?? PRODUCTION_NATIVE_MENU_ACTION_IDS;
  const items: NativeMenuSyncItem[] = [];

  for (const actionId of actionIds) {
    const action = getActionById(actionId);
    if (!action) {
      continue;
    }

    let enabled =
      evaluateTextInputFocusGuard(action, ctx.isTextInputFocused, 'native_menu') ===
      'allow';

    if (enabled) {
      const rule = action.enabledWhen;
      if (rule.disabledDuringBusy && ctx.isBusy) {
        enabled = false;
      } else if (rule.requiresRepo && !ctx.hasRepo) {
        enabled = false;
      } else if (rule.requiresNonEmptySelection && !ctx.hasSelection) {
        enabled = false;
      } else if (!isActionStagedChangesSatisfied(action, ctx)) {
        enabled = false;
      } else if (rule.requiresUnstagedChanges && !ctx.hasUnstagedChanges) {
        enabled = false;
      } else if (rule.requiresActiveOperation && !ctx.hasActiveOperation) {
        enabled = false;
      } else if (rule.requiresUpstream && !ctx.hasUpstream) {
        enabled = false;
      }
    }

    if (enabled && options !== undefined) {
      switch (action.id) {
        case 'repo.commit':
          if (options.canCommit === false) {
            enabled = false;
          }
          break;
        case 'working_copy.stage_all':
          if (options.canStage === false) {
            enabled = false;
          }
          break;
        case 'working_copy.unstage_all':
          if (options.canUnstage === false) {
            enabled = false;
          }
          break;
        case 'working_copy.toggle_stage_selected':
          if (options.canStage === false && options.canUnstage === false) {
            enabled = false;
          }
          break;
        case 'repo.operation_continue':
          if (options.canContinueOperation === false) {
            enabled = false;
          }
          break;
        case 'repo.operation_skip':
          if (options.canSkipOperation === false) {
            enabled = false;
          }
          break;
        case 'repo.operation_abort':
          if (options.canAbortOperation === false) {
            enabled = false;
          }
          break;
        case 'composer.ai_generate':
          if (options.canAiGenerate === false) {
            enabled = false;
          }
          break;
        case 'repo.amend_toggle':
          if (options.canAmendToggle === false) {
            enabled = false;
          }
          break;
        case 'remote.fetch':
          if (options.canFetch === false) {
            enabled = false;
          }
          break;
        case 'remote.pull':
          if (options.canPull === false) {
            enabled = false;
          }
          break;
        case 'remote.push':
          if (options.canPush === false) {
            enabled = false;
          }
          break;
        default:
          break;
      }
    }

    const item: NativeMenuSyncItem = {
      id: action.id,
      enabled,
    };
    if (action.checkable) {
      item.checked = options?.isChecked?.(action.id) ?? false;
    }
    items.push(item);
  }

  return items;
}

/** 返回指定已交付波次集合（及可选精准动作 ID 白名单）对应的全部冻结动作定义 */
export function getDeliveredActionsForWaves(
  deliveredWaves: ReadonlySet<string>,
  deliveredActionIds?: ReadonlySet<string>,
): ActionDefinition[] {
  return ACTION_CATALOG.filter(
    (action) =>
      deliveredWaves.has(action.implementedInWave) ||
      (deliveredActionIds !== undefined && deliveredActionIds.has(action.id)),
  );
}
