import { getActionById, normalizeShortcut, type ActionRuntimeContext } from '$lib/actions';
import type { RepoSnapshot } from '$lib/ipc';
import { evaluateActionEnablement, type ActionsStore } from '$stores/actions.svelte';
import {
  detectKeyboardPlatform,
  type DeliveredWavesOption,
  type KeyboardPlatform,
} from '$stores/focus.svelte';
import {
  PUSH_DEFAULT_DELIVERED_WAVES,
  type PushUpstreamInfo,
  type PushActionCapability,
  PUSH_ACTION_IDS,
} from './Push.types';

function resolveWaveSet(
  option: DeliveredWavesOption | undefined,
): ReadonlySet<string> | null {
  if (option === 'all') {
    return null;
  }
  if (option === 'current_baseline') {
    return new Set(['10P']);
  }
  if (option === undefined) {
    return PUSH_DEFAULT_DELIVERED_WAVES;
  }
  return option instanceof Set ? option : new Set<string>(option);
}

function resolveActionIdSet(
  ids: ReadonlySet<string> | readonly string[] | undefined,
): ReadonlySet<string> | undefined {
  if (ids === undefined) {
    return undefined;
  }
  return ids instanceof Set ? ids : new Set<string>(ids);
}

function formatActionShortcut(
  actionId: string,
  platform: KeyboardPlatform,
): string | null {
  const action = getActionById(actionId);
  if (!action) {
    return null;
  }
  const raw =
    platform === 'macos' ? action.macosShortcut : action.windowsShortcut;
  if (!raw) {
    return null;
  }
  const normalized = normalizeShortcut(raw);
  return normalized.length > 0 ? normalized : null;
}

/** 评估 remote.push 的统一启用能力（共用 ACTION_CATALOG 与 actionsStore 规则） */
export function evaluatePushActionCapability(
  ctx: ActionRuntimeContext,
  options: {
    snapshot: RepoSnapshot | null;
    upstreamInfo: PushUpstreamInfo;
    syncActive: boolean;
    actions?: ActionsStore;
    syncWithStore?: boolean;
    deliveredWaves?: DeliveredWavesOption;
    deliveredActionIds?: ReadonlySet<string> | readonly string[];
    explicitOverride?: boolean;
    explicitSourceBranch?: string | null;
    platform?: KeyboardPlatform;
  },
): PushActionCapability {
  const actionId = PUSH_ACTION_IDS.PUSH;
  const platform = options.platform ?? detectKeyboardPlatform();
  const action = getActionById(actionId);
  const shortcutLabel = formatActionShortcut(actionId, platform);
  const modeLabel = options.upstreamInfo.isPublishMode ? 'Publish' : 'Push';
  const baseTitle = shortcutLabel
    ? `${modeLabel} (${shortcutLabel})`
    : modeLabel;

  if (!action) {
    return {
      actionId,
      enabled: false,
      reason: '未注册的推送动作',
      shortcutLabel,
      title: `${baseTitle} — 未注册的推送动作`,
    };
  }

  if (options.syncActive) {
    const msg = '同步操作正在进行中，请等待完成或先取消';
    return {
      actionId,
      enabled: false,
      reason: msg,
      shortcutLabel,
      title: `${baseTitle} — ${msg}`,
    };
  }

  if (options.explicitOverride === false) {
    const msg = '当前状态不可执行推送';
    return {
      actionId,
      enabled: false,
      reason: msg,
      shortcutLabel,
      title: `${baseTitle} — ${msg}`,
    };
  }

  if (action.enabledWhen.requiresRepo && !ctx.hasRepo) {
    const msg = '请先打开本地仓库';
    return {
      actionId,
      enabled: false,
      reason: msg,
      shortcutLabel,
      title: `${baseTitle} — ${msg}`,
    };
  }

  if (action.enabledWhen.disabledDuringBusy && ctx.isBusy) {
    const msg = '仓库正在执行其他操作，请稍候';
    return {
      actionId,
      enabled: false,
      reason: msg,
      shortcutLabel,
      title: `${baseTitle} — ${msg}`,
    };
  }

  if (
    options.snapshot !== null &&
    (options.snapshot.headKind === 'Unborn' || options.snapshot.headOid === null)
  ) {
    const msg = '当前仓库尚无提交（Unborn HEAD），无法推送';
    return {
      actionId,
      enabled: false,
      reason: msg,
      shortcutLabel,
      title: `${baseTitle} — ${msg}`,
    };
  }

  // 修复 P2-04：Detached HEAD 未指定显式源分支时提前禁用普通 Push 并给出清晰中文原因
  const hasExplicitSourceBranch =
    typeof options.explicitSourceBranch === 'string' &&
    options.explicitSourceBranch.trim().length > 0;
  if (
    options.snapshot !== null &&
    options.snapshot.headKind === 'Detached' &&
    !hasExplicitSourceBranch
  ) {
    const msg =
      '当前处于分离头状态（Detached HEAD），无法直接执行普通 Push，请先创建或切换到本地分支';
    return {
      actionId,
      enabled: false,
      reason: msg,
      shortcutLabel,
      title: `${baseTitle} — ${msg}`,
    };
  }

  const waveSet = resolveWaveSet(options.deliveredWaves);
  const extraIds = resolveActionIdSet(options.deliveredActionIds);

  if (options.syncWithStore === true && options.actions !== undefined) {
    if (!options.actions.canExecute(actionId, ctx)) {
      const msg = options.actions.hasHandler(actionId)
        ? '当前上下文下不可执行推送'
        : '当前推送动作未绑定处理器或未开放';
      return {
        actionId,
        enabled: false,
        reason: msg,
        shortcutLabel,
        title: `${baseTitle} — ${msg}`,
      };
    }
  } else if (
    waveSet !== null &&
    !evaluateActionEnablement(action, ctx, waveSet, extraIds)
  ) {
    const msg = `动作未在当前波次开放（计划 ${action.implementedInWave}）`;
    return {
      actionId,
      enabled: false,
      reason: msg,
      shortcutLabel,
      title: `${baseTitle} — ${msg}`,
    };
  }

  const extraHint =
    options.upstreamInfo.upstreamStatus === 'unknown'
      ? '（上游状态未确认，将仅执行普通 Push，不会自动发布）'
      : options.upstreamInfo.isPublishMode
        ? '（当前分支无上游，点击后将发布并设置上游跟踪分支）'
        : '';

  return {
    actionId,
    enabled: true,
    reason: null,
    shortcutLabel,
    title: `${baseTitle}${extraHint}`,
  };
}
