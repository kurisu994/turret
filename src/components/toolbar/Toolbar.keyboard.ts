import {
  ACTION_CATALOG,
  normalizeShortcut,
  type ActionRuntimeContext,
} from '$lib/actions';
import { shouldInterceptShortcut } from '$stores/actions.svelte';
import {
  detectKeyboardPlatform,
  formatKeyboardInputShortcut,
  type KeyboardEventLike,
  type KeyboardPlatform,
} from '$stores/focus.svelte';
import type {
  ToolbarActionEnablement,
  ToolbarDispatchMeta,
  ToolbarDispatchOutcome,
} from './Toolbar.types';

/** 快捷键路由子流程所需的最小控制器访问接口 */
export interface ToolbarKeyboardHost {
  isDisposed(): boolean;
  getDefaultPlatform(): KeyboardPlatform | undefined;
  getContext(override?: Partial<ActionRuntimeContext>): ActionRuntimeContext;
  now(): number;
  hasHandler(actionId: string): boolean;
  isDuplicateTrigger(
    actionId: string,
    invocationToken: string | null,
    timestampMs: number,
  ): 'in_flight' | 'deduplicated' | null;
  evaluateShortcutEnablement(
    actionId: string,
    ctx: ActionRuntimeContext,
  ): ToolbarActionEnablement;
  recordOutcome(outcome: ToolbarDispatchOutcome): void;
  dispatchKeyboard(
    actionId: string,
    meta: ToolbarDispatchMeta,
  ): Promise<ToolbarDispatchOutcome>;
}

/**
 * 处理键盘快捷键事件并与工具栏按钮/原生菜单走同一分发与去重管线：
 * - 文本输入焦点下，native_first 与 disabled_in_text_input 绝不调用 preventDefault；
 * - 短窗内刚由原生菜单或按钮执行过且有处理器时，阻止 WebView 默认副作用并记为 deduplicated；
 * - 不可执行或无处理器时绝不拦截浏览器/系统默认行为。
 */
export async function handleToolbarKeyDown(
  host: ToolbarKeyboardHost,
  event: KeyboardEventLike,
  keyOpts?: {
    platform?: KeyboardPlatform;
    contextOverride?: Partial<ActionRuntimeContext>;
  },
): Promise<ToolbarDispatchOutcome | null> {
  if (host.isDisposed() || event.defaultPrevented === true || event.repeat === true) {
    return null;
  }

  const platform =
    keyOpts?.platform ?? host.getDefaultPlatform() ?? detectKeyboardPlatform();
  const pressedShortcut = formatKeyboardInputShortcut(event, platform);
  if (!pressedShortcut) {
    return null;
  }

  const ctx = host.getContext(keyOpts?.contextOverride);
  const matchedActions = ACTION_CATALOG.filter((action) => {
    const raw =
      platform === 'macos' ? action.macosShortcut : action.windowsShortcut;
    return raw !== null && normalizeShortcut(raw) === pressedShortcut;
  });

  if (matchedActions.length === 0) {
    return null;
  }

  const action =
    matchedActions.find((candidate) => shouldInterceptShortcut(candidate, ctx)) ??
    matchedActions[0];

  // 文本输入焦点下，native_first 与 disabled_in_text_input 均不调用 preventDefault
  if (ctx.isTextInputFocused) {
    if (action.textInputPriority === 'native_first') {
      return {
        actionId: action.id,
        source: 'keyboard',
        executed: false,
        deduplicated: false,
        reason: 'yielded_to_text_input',
      };
    }
    if (action.textInputPriority === 'disabled_in_text_input') {
      return {
        actionId: action.id,
        source: 'keyboard',
        executed: false,
        deduplicated: false,
        reason: 'disabled_in_text_input',
      };
    }
  }

  // 若短窗内刚通过原生菜单或按钮执行过同一动作，阻止 WebView 默认重载/快捷键副作用并记为去重
  const preDup = host.isDuplicateTrigger(action.id, null, host.now());
  if (preDup !== null && host.hasHandler(action.id)) {
    event.preventDefault?.();
    const dedupOutcome: ToolbarDispatchOutcome = {
      actionId: action.id,
      source: 'keyboard',
      executed: false,
      deduplicated: true,
      reason: preDup,
    };
    host.recordOutcome(dedupOutcome);
    return dedupOutcome;
  }

  const enablement = host.evaluateShortcutEnablement(action.id, ctx);

  // 不可执行或无处理器时绝不拦截浏览器/系统默认行为
  if (!enablement.enabled) {
    return {
      actionId: action.id,
      source: 'keyboard',
      executed: false,
      deduplicated: false,
      reason: enablement.reason ?? 'not_implemented',
    };
  }

  event.preventDefault?.();
  return await host.dispatchKeyboard(action.id, {
    contextOverride: keyOpts?.contextOverride,
    platform,
  });
}
