// 生产与 M11B 已交付动作白名单、文本输入焦点保护裁决与原生菜单同步构建纯函数

import type {
  ActionDefinition,
  ActionRuntimeContext,
  ActionTriggerSource,
  BuildNativeMenuSyncItemsOptions,
  NativeMenuSyncItem,
  TextInputFocusGuardDecision,
} from './types';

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

/** 依据统一焦点保护规则与当前仓库能力构建原生菜单同步项列表（通过注入查询回调避免反向依赖动作目录入口） */
export function buildNativeMenuSyncItemsFromLookup(
  ctx: ActionRuntimeContext,
  lookupAction: (actionId: string) => ActionDefinition | undefined,
  options?: BuildNativeMenuSyncItemsOptions,
): NativeMenuSyncItem[] {
  const actionIds = options?.actionIds ?? PRODUCTION_NATIVE_MENU_ACTION_IDS;
  const items: NativeMenuSyncItem[] = [];

  for (const actionId of actionIds) {
    const action = lookupAction(actionId);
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

/** 筛选指定已交付波次集合（及可选精准动作 ID 白名单）对应的冻结动作定义列表 */
export function filterDeliveredActionsForWaves(
  catalog: readonly ActionDefinition[],
  deliveredWaves: ReadonlySet<string>,
  deliveredActionIds?: ReadonlySet<string>,
): ActionDefinition[] {
  return catalog.filter(
    (action) =>
      deliveredWaves.has(action.implementedInWave) ||
      (deliveredActionIds !== undefined && deliveredActionIds.has(action.id)),
  );
}
