// 键盘输入归一化、动作能力评估与快捷键裁决

import {
  ACTION_CATALOG,
  normalizeShortcut,
  type ActionDefinition,
  type ActionRuntimeContext,
} from '$lib/actions';
import { CURRENT_DELIVERED_WAVES, shouldInterceptShortcut } from '$stores/actions.svelte';
import { IGNORED_MODIFIER_KEYS, NON_REPEATABLE_ACTION_IDS } from './constants';
import { resolveEffectiveScopeContext } from './scope-utils';
import type {
  ActionCapabilityContext,
  ActionContextDisableReason,
  FocusablePaneTarget,
  KeyboardActionResolution,
  KeyboardInput,
  KeyboardPlatform,
  ResolveKeyboardActionOptions,
  SidebarTreeDomRoot,
} from './types';
import { toWaveSet } from './wave-filter';

export function isFocusableTarget(value: unknown): value is FocusablePaneTarget {
  if (value === null || typeof value !== 'object') {
    return false;
  }
  return typeof Reflect.get(value, 'focus') === 'function';
}

/** 将真实 DOM 焦点移动到侧边栏树内指定 data-node-id 对应的节点 */
export function focusSidebarTreeNode(
  root: SidebarTreeDomRoot | null,
  nodeId: string | null,
): boolean {
  if (!root || nodeId === null || nodeId.length === 0) {
    return false;
  }
  const escaped = nodeId.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  const candidate = root.querySelector(`[data-node-id="${escaped}"]`);
  if (!isFocusableTarget(candidate)) {
    return false;
  }
  candidate.focus();
  return true;
}

/** 根据运行环境检测默认快捷键平台（Node/macOS 默认返回 macos） */
export function detectKeyboardPlatform(): KeyboardPlatform {
  if (typeof navigator === 'undefined') {
    return 'macos';
  }
  const source = `${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`;
  return /Mac|iPhone|iPad|iPod/i.test(source) ? 'macos' : 'windows';
}

/**
 * 判定输入事件是否需要在撤销快捷键上回退至物理键位 `KeyZ`（W1B-R1-P2-02）：
 * - 仅限定于纯主修饰键撤销组合（macOS Cmd+KeyZ / Windows Ctrl+KeyZ，不含 Shift/Alt），不改变其他快捷键行为；
 * - 仅当 `event.key` 不可用（缺失、空白、`Unidentified`/`Dead`/`Process` 或非可见 ASCII 字符如俄语 `я`）时才回退至 `'Z'`；
 * - 有效拉丁字符（如 QWERTZ 下 `key='y', code='KeyZ'`）保留原始 `event.key`，绝不误触发撤销或拦截原生重做。
 */
function shouldFallbackToUndoPhysicalKey(
  input: Exclude<KeyboardInput, string>,
  platform: KeyboardPlatform,
): boolean {
  if (input.code !== 'KeyZ' || input.altKey === true || input.shiftKey === true) {
    return false;
  }
  const hasPrimaryUndoMod =
    platform === 'macos'
      ? input.metaKey === true && input.ctrlKey !== true
      : input.ctrlKey === true && input.metaKey !== true;
  if (!hasPrimaryUndoMod || input.key === ' ') {
    return false;
  }
  const rawKey = typeof input.key === 'string' ? input.key.trim() : '';
  const isPrintableAsciiSingleChar =
    rawKey.length === 1 && rawKey >= '!' && rawKey <= '~';
  return !isPrintableAsciiSingleChar;
}

/** 将快捷键字符串或类 KeyboardEvent 对象归一化为与 ACTION_CATALOG 一致的表达式 */
export function formatKeyboardInputShortcut(
  input: KeyboardInput,
  platform: KeyboardPlatform,
): string | null {
  if (typeof input === 'string') {
    const normalized = normalizeShortcut(input);
    return normalized.length > 0 ? normalized : null;
  }

  if (input.key && IGNORED_MODIFIER_KEYS.has(input.key)) {
    return null;
  }

  const fallbackUndoPhysicalKey = shouldFallbackToUndoPhysicalKey(input, platform);
  if (!input.key && input.code !== 'Space' && !fallbackUndoPhysicalKey) {
    return null;
  }

  const parts: string[] = [];
  if (platform === 'macos') {
    if (input.metaKey) {
      parts.push('Cmd');
    }
    if (input.ctrlKey) {
      parts.push('Ctrl');
    }
  } else {
    if (input.ctrlKey) {
      parts.push('Ctrl');
    }
    if (input.metaKey) {
      parts.push('Meta');
    }
  }

  if (input.altKey) {
    parts.push('Alt');
  }
  if (input.shiftKey) {
    parts.push('Shift');
  }

  let keyToken =
    input.key === ' ' || input.code === 'Space'
      ? 'Space'
      : fallbackUndoPhysicalKey
        ? 'Z'
        : input.key;
  // macOS 按住 Option(Alt) 时字符键会被映射成特殊符号，按物理键位 code 还原字母和数字
  if (input.altKey && input.code) {
    const keyMatch = /^Key([A-Z])$/.exec(input.code);
    const digitMatch = /^Digit([0-9])$/.exec(input.code);
    if (keyMatch) {
      keyToken = keyMatch[1];
    } else if (digitMatch) {
      keyToken = digitMatch[1];
    }
  }

  parts.push(keyToken);
  const normalized = normalizeShortcut(parts.join('+'));
  return normalized.length > 0 ? normalized : null;
}

/** 按后端快照 AllowedActions 与流程状态校验单个动作的逐项能力权限 */
export function evaluateActionCapability(
  actionId: string,
  capabilities: ActionCapabilityContext,
): { eligible: boolean; reason?: ActionContextDisableReason } {
  const { allowedActions, operationKind, conflictCount } = capabilities;

  switch (actionId) {
    case 'repo.commit':
      if (conflictCount > 0) {
        return { eligible: false, reason: 'repo_conflict' };
      }
      if (!allowedActions.canCommit) {
        return { eligible: false, reason: 'cannot_commit' };
      }
      return { eligible: true };

    case 'working_copy.stage_all':
      if (!allowedActions.canStage) {
        return { eligible: false, reason: 'cannot_stage' };
      }
      return { eligible: true };

    case 'working_copy.unstage_all':
      if (!allowedActions.canUnstage) {
        return { eligible: false, reason: 'cannot_unstage' };
      }
      return { eligible: true };

    case 'working_copy.toggle_stage_selected':
      if (!allowedActions.canStage && !allowedActions.canUnstage) {
        return { eligible: false, reason: 'cannot_stage' };
      }
      return { eligible: true };

    case 'repo.operation_continue':
      if (operationKind === 'None') {
        return { eligible: false, reason: 'no_active_operation' };
      }
      if (conflictCount > 0) {
        return { eligible: false, reason: 'repo_conflict' };
      }
      if (!allowedActions.canContinueOperation) {
        return { eligible: false, reason: 'cannot_continue_operation' };
      }
      return { eligible: true };

    case 'repo.operation_skip':
      if (operationKind === 'None') {
        return { eligible: false, reason: 'no_active_operation' };
      }
      // Git Merge 永不支持 Skip；同时严格遵循后端 canSkipOperation 字段
      if (operationKind === 'Merging' || !allowedActions.canSkipOperation) {
        return { eligible: false, reason: 'cannot_skip_operation' };
      }
      return { eligible: true };

    case 'repo.operation_abort':
      if (operationKind === 'None') {
        return { eligible: false, reason: 'no_active_operation' };
      }
      if (!allowedActions.canAbortOperation) {
        return { eligible: false, reason: 'cannot_abort_operation' };
      }
      return { eligible: true };

    case 'branch.new':
      if (!allowedActions.canCreateBranchAtHead) {
        return { eligible: false, reason: 'cannot_create_branch_at_head' };
      }
      return { eligible: true };

    default:
      return { eligible: true };
  }
}

/** 评估单个动作的纯上下文前提条件与后端逐动作能力（不涉及波次与焦点作用域） */
export function evaluateActionContextEligibility(
  action: ActionDefinition,
  ctx: ActionRuntimeContext,
  capabilities?: ActionCapabilityContext,
): { eligible: boolean; reason?: ActionContextDisableReason } {
  const rule = action.enabledWhen;
  if (rule.disabledDuringBusy && ctx.isBusy) {
    return { eligible: false, reason: 'busy' };
  }
  if (rule.requiresRepo && !ctx.hasRepo) {
    return { eligible: false, reason: 'no_repo' };
  }
  if (rule.requiresNonEmptySelection && !ctx.hasSelection) {
    return { eligible: false, reason: 'no_selection' };
  }
  if (rule.requiresStagedChanges && !ctx.hasStagedChanges) {
    return { eligible: false, reason: 'no_staged_changes' };
  }
  if (rule.requiresUnstagedChanges && !ctx.hasUnstagedChanges) {
    return { eligible: false, reason: 'no_unstaged_changes' };
  }
  if (rule.requiresActiveOperation && !ctx.hasActiveOperation) {
    return { eligible: false, reason: 'no_active_operation' };
  }
  if (rule.requiresUpstream && !ctx.hasUpstream) {
    return { eligible: false, reason: 'no_upstream' };
  }

  if (capabilities !== undefined && ctx.hasRepo) {
    const capResult = evaluateActionCapability(action.id, capabilities);
    if (!capResult.eligible) {
      return capResult;
    }
  }

  return { eligible: true };
}

/**
 * 对照 ACTION_CATALOG、shouldInterceptShortcut、逐动作能力与当前上下文裁决键盘按键：
 * - 已拦截事件（defaultPrevented === true）直接忽略；
 * - 文本输入态下 native_first（如 Cmd/Ctrl+Z、Cmd/Ctrl+C）严格让渡给原生文本编辑；
 * - disabled_in_text_input（如 Space、Stage All）在文本输入态下严禁触发；
 * - 非幂等写动作（如 Space 暂存切换）严格忽略按键连发（repeat === true）；
 * - 非输入态下校验焦点作用域、交付波次（默认 CURRENT_DELIVERED_WAVES）与逐动作能力。
 */
export function resolveKeyboardAction(
  input: KeyboardInput,
  ctx: ActionRuntimeContext,
  options: ResolveKeyboardActionOptions = {},
): KeyboardActionResolution {
  const platform = options.platform ?? detectKeyboardPlatform();
  const shortcut = formatKeyboardInputShortcut(input, platform);

  if (typeof input !== 'string' && input.defaultPrevented === true) {
    return {
      outcome: 'ignored_default_prevented',
      shortcut: shortcut ?? '',
      platform,
      action: null,
      actionId: null,
      priority: null,
      shouldPreventDefault: false,
      reason: 'event_already_default_prevented',
    };
  }

  if (!shortcut) {
    return {
      outcome: 'unmatched',
      shortcut: '',
      platform,
      action: null,
      actionId: null,
      priority: null,
      shouldPreventDefault: false,
      reason: 'ignored_or_empty_key',
    };
  }

  const matchedActions = ACTION_CATALOG.filter((action) => {
    const raw = platform === 'macos' ? action.macosShortcut : action.windowsShortcut;
    return raw !== null && normalizeShortcut(raw) === shortcut;
  });

  if (matchedActions.length === 0) {
    return {
      outcome: 'unmatched',
      shortcut,
      platform,
      action: null,
      actionId: null,
      priority: null,
      shouldPreventDefault: false,
      reason: 'no_matching_action',
    };
  }

  const mapWorkingCopyToFileList = options.mapWorkingCopyToFileList ?? false;
  const action =
    matchedActions.find((candidate) =>
      shouldInterceptShortcut(
        candidate,
        resolveEffectiveScopeContext(candidate, ctx, mapWorkingCopyToFileList),
      ),
    ) ?? matchedActions[0];

  const effectiveCtx = resolveEffectiveScopeContext(action, ctx, mapWorkingCopyToFileList);

  // 文本输入框聚焦时，先于波次与仓库状态裁决输入优先级，确保 Cmd/Ctrl+Z 绝不落入仓库撤销路径
  if (effectiveCtx.isTextInputFocused) {
    if (action.textInputPriority === 'native_first') {
      return {
        outcome: 'native_text',
        shortcut,
        platform,
        action,
        actionId: action.id,
        priority: action.textInputPriority,
        shouldPreventDefault: false,
        reason: 'yielded_to_native_text_input',
      };
    }

    if (action.textInputPriority === 'disabled_in_text_input') {
      return {
        outcome: 'disabled_in_text_input',
        shortcut,
        platform,
        action,
        actionId: action.id,
        priority: action.textInputPriority,
        shouldPreventDefault: false,
        reason: 'disabled_in_text_input',
      };
    }
  }

  // 非幂等写动作与切换动作严禁响应长按连发（event.repeat === true）
  if (
    typeof input !== 'string' &&
    input.repeat === true &&
    NON_REPEATABLE_ACTION_IDS.has(action.id)
  ) {
    return {
      outcome: 'ignored_repeat',
      shortcut,
      platform,
      action,
      actionId: action.id,
      priority: action.textInputPriority,
      shouldPreventDefault: false,
      reason: 'key_repeat_ignored',
    };
  }

  if (!shouldInterceptShortcut(action, effectiveCtx)) {
    return {
      outcome: 'scope_mismatch',
      shortcut,
      platform,
      action,
      actionId: action.id,
      priority: action.textInputPriority,
      shouldPreventDefault: false,
      reason: 'focus_scope_mismatch',
    };
  }

  const allowedWaves = toWaveSet(options.deliveredWaves, CURRENT_DELIVERED_WAVES);
  if (allowedWaves !== null && !allowedWaves.has(action.implementedInWave)) {
    return {
      outcome: 'not_implemented',
      shortcut,
      platform,
      action,
      actionId: action.id,
      priority: action.textInputPriority,
      shouldPreventDefault: false,
      reason: `not_implemented_in_wave:${action.implementedInWave}`,
    };
  }

  const eligibility = evaluateActionContextEligibility(
    action,
    effectiveCtx,
    options.capabilities,
  );
  if (!eligibility.eligible) {
    return {
      outcome: 'disabled',
      shortcut,
      platform,
      action,
      actionId: action.id,
      priority: action.textInputPriority,
      shouldPreventDefault: false,
      reason: eligibility.reason ?? 'disabled',
    };
  }

  return {
    outcome: 'execute',
    shortcut,
    platform,
    action,
    actionId: action.id,
    priority: action.textInputPriority,
    shouldPreventDefault: true,
    reason: 'ready',
  };
}
