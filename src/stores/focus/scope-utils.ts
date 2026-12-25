// 焦点作用域上下文映射与菜单作用域匹配辅助

import type {
  ActionDefinition,
  ActionRuntimeContext,
  FocusScope,
} from '$lib/actions';
import type { PrimaryPaneScope } from './types';

/** 将 working_copy 容器作用域按选项映射为中栏文件列表上下文 */
export function resolveEffectiveScopeContext(
  action: ActionDefinition,
  ctx: ActionRuntimeContext,
  mapWorkingCopyToFileList: boolean,
): ActionRuntimeContext {
  if (
    mapWorkingCopyToFileList &&
    !ctx.isTextInputFocused &&
    ctx.focusScope === 'working_copy' &&
    action.focusScopes.includes('file_list')
  ) {
    return {
      ...ctx,
      focusScope: 'file_list',
    };
  }
  return ctx;
}

/** 判断动作的焦点作用域声明是否与当前上下文匹配 */
export function matchesFocusScopeForMenu(
  action: ActionDefinition,
  ctx: ActionRuntimeContext,
): boolean {
  if (action.focusScopes.includes('global')) {
    return true;
  }
  if (action.focusScopes.includes(ctx.focusScope)) {
    return true;
  }
  if (ctx.isTextInputFocused && action.focusScopes.includes('text_input')) {
    return true;
  }
  return false;
}

/** 将焦点作用域映射到三栏主循环下标（不在主循环内返回 -1） */
export function mapScopeToPaneIndex(
  scope: FocusScope,
  lastNonInputScope: FocusScope,
): number {
  const effective = scope === 'text_input' ? lastNonInputScope : scope;
  if (effective === 'sidebar') {
    return 0;
  }
  if (
    effective === 'file_list' ||
    effective === 'working_copy' ||
    effective === 'composer' ||
    effective === 'commit_list' ||
    effective === 'stash_list'
  ) {
    return 1;
  }
  if (effective === 'diff_viewer') {
    return 2;
  }
  return -1;
}

/** 判断作用域是否属于三栏主循环聚焦目标 */
export function isPrimaryPaneScope(scope: FocusScope): scope is PrimaryPaneScope {
  return scope === 'sidebar' || scope === 'file_list' || scope === 'diff_viewer';
}
