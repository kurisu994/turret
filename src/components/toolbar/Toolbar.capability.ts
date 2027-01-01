import {
  PRODUCTION_EXTRA_DELIVERED_ACTION_IDS,
  TAURI_ACTION_EVENT_NAME,
  evaluateTextInputFocusGuard,
  getActionById,
  isActionStagedChangesSatisfied,
  type ActionDefinition,
  type ActionRuntimeContext,
} from '$lib/actions';
import { CURRENT_DELIVERED_WAVES, PRODUCTION_DELIVERED_WAVES } from '$stores/actions.svelte';
import {
  detectKeyboardPlatform,
  type DeliveredWavesOption,
  type KeyboardPlatform,
} from '$stores/focus.svelte';
import {
  TOOLBAR_DELIVERED_WAVES,
  type ToolbarActionSource,
  type ToolbarActionEnablement,
  type ToolbarActionSkipReason,
  type ToolbarButtonDescriptor,
  TOOLBAR_DISPLAY_ACTION_ORDER,
  formatToolbarShortcutLabel,
  TOOLBAR_SHORT_LABELS,
  TOOLBAR_TEST_IDS,
  EVENT_ID_TO_ACTION_ID,
} from './Toolbar.types';

function resolveWaveSet(option: DeliveredWavesOption | undefined): ReadonlySet<string> | null {
  if (option === 'all') {
    return null;
  }
  if (option === 'current_baseline') {
    return CURRENT_DELIVERED_WAVES;
  }
  if (option === undefined) {
    return TOOLBAR_DELIVERED_WAVES;
  }
  return new Set<string>(option);
}

/** 解析与波次选项配套的精准已交付动作 ID 白名单（仅在默认或生产波次下自动放行 repo.open_quickly，绝不污染 10P 基线或误开 11B.1 其他动作） */
function resolveExtraDeliveredActionIds(
  option: DeliveredWavesOption | undefined,
  explicitIds?: ReadonlySet<string> | readonly string[],
): ReadonlySet<string> | null {
  if (explicitIds !== undefined) {
    return explicitIds instanceof Set ? explicitIds : new Set<string>(explicitIds);
  }
  if (
    option === undefined ||
    option === PRODUCTION_DELIVERED_WAVES ||
    option === TOOLBAR_DELIVERED_WAVES
  ) {
    return PRODUCTION_EXTRA_DELIVERED_ACTION_IDS;
  }
  return null;
}

function matchesActionFocusScope(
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

/**
 * 评估指定动作在当前焦点、仓库状态、忙碌状态与交付波次下的启用/禁用结论：
 * 严格复用 ACTION_CATALOG 的 enabledWhen / focusScopes / textInputPriority，
 * 并经 evaluateTextInputFocusGuard 统一 keyboard 与 native_menu 文本输入焦点保护规则（10F P0-07）。
 */
export function evaluateToolbarActionEnablement(
  actionId: string,
  ctx: ActionRuntimeContext,
  options?: {
    deliveredWaves?: DeliveredWavesOption;
    deliveredActionIds?: ReadonlySet<string> | readonly string[];
    inFlightActionIds?: ReadonlySet<string>;
    hasHandler?: boolean;
    enforceFocusScope?: boolean;
    isShortcut?: boolean;
    source?: ToolbarActionSource;
  },
): ToolbarActionEnablement {
  const action = getActionById(actionId);
  if (!action) {
    return { enabled: false, implemented: false, reason: 'not_found' };
  }

  const allowedWaves = resolveWaveSet(options?.deliveredWaves);
  const extraActionIds = resolveExtraDeliveredActionIds(
    options?.deliveredWaves,
    options?.deliveredActionIds,
  );
  const implemented =
    allowedWaves === null ||
    allowedWaves.has(action.implementedInWave) ||
    (extraActionIds !== null && extraActionIds.has(action.id));

  const effectiveSource: ToolbarActionSource =
    options?.source ?? (options?.isShortcut ? 'keyboard' : 'toolbar_button');
  const focusGuard = evaluateTextInputFocusGuard(
    action,
    ctx.isTextInputFocused,
    effectiveSource,
  );
  if (focusGuard !== 'allow') {
    return { enabled: false, implemented, reason: focusGuard };
  }

  if (
    (options?.enforceFocusScope ?? true) &&
    !matchesActionFocusScope(action, ctx)
  ) {
    return { enabled: false, implemented, reason: 'scope_mismatch' };
  }

  if (!implemented) {
    return { enabled: false, implemented: false, reason: 'not_implemented' };
  }

  if (options?.inFlightActionIds?.has(action.id)) {
    return { enabled: false, implemented: true, reason: 'in_flight' };
  }

  const rule = action.enabledWhen;
  if (rule.disabledDuringBusy && ctx.isBusy) {
    return { enabled: false, implemented: true, reason: 'busy' };
  }
  if (rule.requiresRepo && !ctx.hasRepo) {
    return { enabled: false, implemented: true, reason: 'no_repo' };
  }
  if (rule.requiresNonEmptySelection && !ctx.hasSelection) {
    return { enabled: false, implemented: true, reason: 'no_selection' };
  }
  if (!isActionStagedChangesSatisfied(action, ctx)) {
    return { enabled: false, implemented: true, reason: 'no_staged_changes' };
  }
  if (rule.requiresUnstagedChanges && !ctx.hasUnstagedChanges) {
    return { enabled: false, implemented: true, reason: 'no_unstaged_changes' };
  }
  if (rule.requiresActiveOperation && !ctx.hasActiveOperation) {
    return { enabled: false, implemented: true, reason: 'no_active_operation' };
  }
  if (rule.requiresUpstream && !ctx.hasUpstream) {
    return { enabled: false, implemented: true, reason: 'no_upstream' };
  }

  if (options?.hasHandler === false) {
    return { enabled: false, implemented: true, reason: 'no_handler' };
  }

  return { enabled: true, implemented: true, reason: null };
}

/** 将禁用原因转为面向用户与辅助技术的中文提示文案 */
export function describeToolbarDisableReason(
  action: ActionDefinition,
  reason: ToolbarActionSkipReason | null,
): string | null {
  switch (reason) {
    case null:
      return null;
    case 'not_implemented':
      return `未接入（计划波次 ${action.implementedInWave}）`;
    case 'no_handler':
      return '当前未绑定动作处理器';
    case 'no_repo':
      return '请先打开本地仓库';
    case 'busy':
      return '仓库正在执行其他操作，请稍候';
    case 'in_flight':
      return '当前操作正在执行中，请勿重复触发';
    case 'no_selection':
      return '请先选择目标条目';
    case 'no_staged_changes':
      return '当前没有已暂存变更';
    case 'no_unstaged_changes':
      return '当前没有未暂存变更';
    case 'no_active_operation':
      return '当前没有进行中的合并或变基流程';
    case 'no_upstream':
      return '当前分支尚未配置上游远端跟踪分支';
    case 'scope_mismatch':
      return '当前焦点区域不支持此操作';
    case 'disabled_in_text_input':
    case 'yielded_to_text_input':
      return '文本输入聚焦期间不可触发此快捷键';
    case 'deduplicated':
      return '重复触发已忽略';
    case 'inactive_window':
      return '当前窗口非活动状态，菜单事件已忽略';
    case 'window_mismatch':
      return '目标窗口与当前窗口不匹配，菜单事件已丢弃';
    case 'repo_mismatch':
      return '目标仓库与当前活动仓库不一致，事件已丢弃';
    case 'stale_generation':
      return '仓库上下文已切换，过期事件已丢弃';
    case 'capability_disabled':
      return '当前仓库状态下不可执行此操作';
    case 'not_found':
      return '未注册的动作';
    case 'handler_error':
      return '操作执行失败';
    case 'disposed':
      return '控制器已销毁';
  }
}

/** 构建顶部工具栏全部按钮的可渲染状态列表 */
export function buildToolbarButtonDescriptors(
  ctx: ActionRuntimeContext,
  options?: {
    deliveredWaves?: DeliveredWavesOption;
    deliveredActionIds?: ReadonlySet<string> | readonly string[];
    inFlightActionIds?: ReadonlySet<string>;
    hasHandler?: (actionId: string) => boolean;
    isActionAllowedByHost?: (actionId: string) => boolean;
    platform?: KeyboardPlatform;
    actionIds?: readonly string[];
  },
): ToolbarButtonDescriptor[] {
  const platform = options?.platform ?? detectKeyboardPlatform();
  const actionIds = options?.actionIds ?? TOOLBAR_DISPLAY_ACTION_ORDER;
  const descriptors: ToolbarButtonDescriptor[] = [];

  for (const actionId of actionIds) {
    const action = getActionById(actionId);
    if (!action) {
      continue;
    }
    let evalResult = evaluateToolbarActionEnablement(actionId, ctx, {
      deliveredWaves: options?.deliveredWaves,
      deliveredActionIds: options?.deliveredActionIds,
      inFlightActionIds: options?.inFlightActionIds,
      hasHandler: options?.hasHandler ? options.hasHandler(actionId) : undefined,
      enforceFocusScope: true,
      isShortcut: false,
    });
    if (
      evalResult.enabled &&
      options?.isActionAllowedByHost &&
      !options.isActionAllowedByHost(actionId)
    ) {
      evalResult = {
        enabled: false,
        implemented: evalResult.implemented,
        reason: 'capability_disabled',
      };
    }
    const shortcutLabel = formatToolbarShortcutLabel(action, platform);
    const disabledHint = describeToolbarDisableReason(action, evalResult.reason);
    const baseTitle = shortcutLabel
      ? `${action.title} (${shortcutLabel})`
      : action.title;

    descriptors.push({
      actionId: action.id,
      label: TOOLBAR_SHORT_LABELS[action.id] ?? action.title,
      title: disabledHint ? `${baseTitle} — ${disabledHint}` : baseTitle,
      shortcutLabel,
      enabled: evalResult.enabled,
      disabledReason: evalResult.reason,
      disabledHint,
      inFlight: options?.inFlightActionIds?.has(action.id) ?? false,
      implemented: evalResult.implemented,
      plannedWave: action.implementedInWave,
      cancellable: action.cancellable,
      testId: TOOLBAR_TEST_IDS[action.id] ?? `toolbar-btn-${action.id}`,
    });
  }

  return descriptors;
}

/**
 * 从 Tauri 原生菜单事件信封中解析标准 actionId、repoId、invocationId、windowLabel 与 selectionEpoch：
 * 同时支持全局 `turret:action`（载荷为 `{ actionId, repoId, invocationId, windowLabel?, selectionEpoch? }` 或纯字符串）
 * 与动作专属 `action.eventId`。
 */
export function parseNativeMenuActionPayload(
  eventName: string,
  payload: unknown,
): {
  actionId: string;
  repoId: string | null;
  invocationId: string | null;
  windowLabel: string | null;
  selectionEpoch: number | null;
} | null {
  let actionId: string | null = null;
  let repoId: string | null = null;
  let invocationId: string | null = null;
  let windowLabel: string | null = null;
  let selectionEpoch: number | null = null;

  if (typeof payload === 'string' && payload.trim().length > 0) {
    actionId = payload.trim();
  } else if (payload !== null && typeof payload === 'object') {
    const rawActionId = Reflect.get(payload, 'actionId');
    if (typeof rawActionId === 'string' && rawActionId.trim().length > 0) {
      actionId = rawActionId.trim();
    }
    const rawRepoId = Reflect.get(payload, 'repoId');
    if (typeof rawRepoId === 'string' && rawRepoId.trim().length > 0) {
      repoId = rawRepoId.trim();
    }
    const rawInvocationId = Reflect.get(payload, 'invocationId');
    if (typeof rawInvocationId === 'string' && rawInvocationId.trim().length > 0) {
      invocationId = rawInvocationId.trim();
    }
    const rawWindowLabel = Reflect.get(payload, 'windowLabel');
    if (typeof rawWindowLabel === 'string' && rawWindowLabel.trim().length > 0) {
      windowLabel = rawWindowLabel.trim();
    }
    const rawSelectionEpoch = Reflect.get(payload, 'selectionEpoch');
    if (typeof rawSelectionEpoch === 'number' && Number.isSafeInteger(rawSelectionEpoch)) {
      selectionEpoch = rawSelectionEpoch;
    }
  }

  if (actionId === null && eventName !== TAURI_ACTION_EVENT_NAME) {
    const mapped = EVENT_ID_TO_ACTION_ID.get(eventName);
    if (mapped) {
      actionId = mapped;
    }
  }

  if (actionId === null || !getActionById(actionId)) {
    return null;
  }

  return {
    actionId,
    repoId,
    invocationId,
    windowLabel,
    selectionEpoch,
  };
}

export function extractPayloadRepoGeneration(payload: unknown): number | null {
  if (payload === null || typeof payload !== 'object') {
    return null;
  }
  const rawSelectionEpoch = Reflect.get(payload, 'selectionEpoch');
  if (typeof rawSelectionEpoch === 'number' && Number.isSafeInteger(rawSelectionEpoch)) {
    return rawSelectionEpoch;
  }
  const rawRepoGen = Reflect.get(payload, 'repoGeneration');
  if (typeof rawRepoGen === 'number' && Number.isSafeInteger(rawRepoGen)) {
    return rawRepoGen;
  }
  const rawGen = Reflect.get(payload, 'generation');
  if (typeof rawGen === 'number' && Number.isSafeInteger(rawGen)) {
    return rawGen;
  }
  return null;
}
