// 应用壳公共类型、波次交付白名单与事件名常量（10F/11B/11C/11D）
import {
  M11B_NATIVE_MENU_ACTION_IDS,
  M11B_SHELL_DELIVERED_ACTION_IDS,
} from '$lib/actions';
import { PRODUCTION_DELIVERED_WAVES } from '$stores/actions.svelte';

/** 应用壳明暗主题模式 */
export type ThemeMode = 'auto' | 'light' | 'dark';

/** 应用壳顶层主视图模式 */
export type ShellActiveView = 'working_copy' | 'history' | 'stashes' | 'bookmarks';

/** 设置抽屉页签标识 */
export type SettingsTab = 'ai' | 'general' | 'identity';

/** 主应用壳当前已交付波次集合（纳入 11D.1 Clone、12B.4 Stash、12D.3 Remotes 与 12E.2 Tags） */
export const APP_SHELL_DELIVERED_WAVES: ReadonlySet<string> = new Set([
  ...PRODUCTION_DELIVERED_WAVES,
  '11B.1',
  '11B.2',
  '11B.3',
  '11C.1',
  '11C.2',
  '11C.3',
  '11D.1',
  '12B.4',
  '12D.3',
  '12E.2',
]);

/** 主壳放行动作白名单（统一包含 11B/11C/11D、12A.3 view.diff_split、12B.4 Stash、12D.3 Remotes、12E.2 Tags 与 20C.3 edit.undo；绝不开放仓库级 edit.redo） */
export const APP_SHELL_DELIVERED_ACTION_IDS: ReadonlySet<string> = new Set([
  ...M11B_SHELL_DELIVERED_ACTION_IDS,
  'branch.new',
  'branch.checkout',
  'file.clone_repo',
  'view.diff_split',
  'view.stashes',
  'repo.stash_save',
  'remote.manage',
  'tag.new',
  'edit.undo',
]);

/** 原生菜单状态同步与唯一监听清单（纳入 file.clone_repo、branch.new / branch.checkout、12B.4 Stash、12D.3 Remotes、12E.2 Tags 与 20C.3 edit.undo；绝不包含 edit.redo） */
export const APP_SHELL_NATIVE_MENU_ACTION_IDS: readonly string[] = [
  ...M11B_NATIVE_MENU_ACTION_IDS,
  'branch.new',
  'branch.checkout',
  'file.clone_repo',
  'view.stashes',
  'repo.stash_save',
  'remote.manage',
  'tag.new',
  'edit.undo',
];

/** 后端窗口关闭通知事件名（用于运行期清理外部已打开窗口映射） */
export const WINDOW_CLOSED_EVENT = 'turret:window-closed';

/** 后端仓库关闭通知事件名（用于运行期清理外部已打开窗口映射） */
export const REPO_CLOSED_EVENT = 'turret:repo-closed';
