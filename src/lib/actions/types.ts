// 双端统一动作契约、运行时上下文、派发结果与原生菜单同步类型定义

import type { CommandError } from '../ipc/errors';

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
