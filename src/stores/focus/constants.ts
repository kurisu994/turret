// 焦点 Store 内部动作互斥与不可重复触发常量

import type { SidebarItemKind } from './types';

/** 修饰键本身不构成独立快捷键 */
export const IGNORED_MODIFIER_KEYS: ReadonlySet<string> = new Set([
  'Meta',
  'Control',
  'Alt',
  'Shift',
  'CapsLock',
]);

/** 禁止按住连发（event.repeat === true）的非幂等写操作与开关动作集合 */
export const NON_REPEATABLE_ACTION_IDS: ReadonlySet<string> = new Set([
  'working_copy.toggle_stage_selected',
  'working_copy.stage_all',
  'working_copy.unstage_all',
  'repo.commit',
  'repo.amend_toggle',
  'repo.stash_save',
  'repo.operation_continue',
  'repo.operation_skip',
  'repo.operation_abort',
  'composer.ai_generate',
  'edit.undo',
  'edit.redo',
  'branch.new',
  'branch.checkout',
  'tag.new',
  'remote.fetch',
  'remote.pull',
  'remote.push',
  'view.toggle_sidebar',
  'view.ignore_whitespace',
]);

/** 同仓写动作互斥集合：在途期间拒绝重复派发或并发交叠 */
export const MUTUALLY_EXCLUSIVE_WRITE_ACTION_IDS: ReadonlySet<string> = new Set([
  'working_copy.toggle_stage_selected',
  'working_copy.stage_all',
  'working_copy.unstage_all',
  'repo.commit',
  'repo.stash_save',
  'repo.operation_continue',
  'repo.operation_skip',
  'repo.operation_abort',
]);

/** 允许独立“复制引用名”动作提取的真实 Git 引用节点类型 */
export const EXPLICIT_COPYABLE_SIDEBAR_REF_KINDS: ReadonlySet<SidebarItemKind> = new Set([
  'branch',
  'remote',
  'remote_branch',
  'tag',
]);
