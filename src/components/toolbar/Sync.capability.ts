import { getActionById, normalizeShortcut, type ActionRuntimeContext } from '$lib/actions';
import type { RepoSnapshot } from '$lib/ipc';
import { evaluateActionEnablement, type ActionsStore } from '$stores/actions.svelte';
import {
  detectKeyboardPlatform,
  type DeliveredWavesOption,
  type KeyboardPlatform,
} from '$stores/focus.svelte';
import {
  SYNC_DEFAULT_DELIVERED_WAVES,
  SYNC_ACTION_IDS,
  type SyncBranchTrackingInfo,
  type SyncActionCapability,
} from './Sync.types';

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
    return SYNC_DEFAULT_DELIVERED_WAVES;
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

/**
 * 评估 remote.fetch / remote.pull 的统一启用能力：
 * 复用 ACTION_CATALOG 的 enabledWhen 与 actionsStore 的 evaluateActionEnablement / canExecute 裁决逻辑。
 */
export function evaluateSyncActionCapability(
  actionId: typeof SYNC_ACTION_IDS.FETCH | typeof SYNC_ACTION_IDS.PULL,
  ctx: ActionRuntimeContext,
  options: {
    snapshot: RepoSnapshot | null;
    tracking: SyncBranchTrackingInfo;
    syncActive: boolean;
    actions?: ActionsStore;
    syncWithStore?: boolean;
    deliveredWaves?: DeliveredWavesOption;
    deliveredActionIds?: ReadonlySet<string> | readonly string[];
    explicitOverride?: boolean;
    platform?: KeyboardPlatform;
  },
): SyncActionCapability {
  const platform = options.platform ?? detectKeyboardPlatform();
  const action = getActionById(actionId);
  const shortcutLabel = formatActionShortcut(actionId, platform);
  const baseTitle = action
    ? shortcutLabel
      ? `${action.title} (${shortcutLabel})`
      : action.title
    : actionId;

  if (!action) {
    return {
      actionId,
      enabled: false,
      reason: '未注册的同步动作',
      shortcutLabel,
      title: `${baseTitle} — 未注册的同步动作`,
    };
  }

  if (options.syncActive) {
    return {
      actionId,
      enabled: false,
      reason: '同步操作正在进行中，请等待完成或先取消',
      shortcutLabel,
      title: `${baseTitle} — 同步操作正在进行中，请等待完成或先取消`,
    };
  }

  if (options.explicitOverride === false) {
    return {
      actionId,
      enabled: false,
      reason: '当前状态不可执行此同步操作',
      shortcutLabel,
      title: `${baseTitle} — 当前状态不可执行此同步操作`,
    };
  }

  const waveSet = resolveWaveSet(options.deliveredWaves);
  const extraIds = resolveActionIdSet(options.deliveredActionIds);

  // 1. 严格按 ACTION_CATALOG.enabledWhen 给出明确中文禁用原因
  if (action.enabledWhen.requiresRepo && !ctx.hasRepo) {
    return {
      actionId,
      enabled: false,
      reason: '请先打开本地仓库',
      shortcutLabel,
      title: `${baseTitle} — 请先打开本地仓库`,
    };
  }

  if (action.enabledWhen.disabledDuringBusy && ctx.isBusy) {
    return {
      actionId,
      enabled: false,
      reason: '仓库正在执行其他操作，请稍候',
      shortcutLabel,
      title: `${baseTitle} — 仓库正在执行其他操作，请稍候`,
    };
  }

  if (actionId === SYNC_ACTION_IDS.PULL) {
    const snap = options.snapshot;
    if (snap !== null && (snap.operationKind !== 'None' || snap.conflictCount > 0)) {
      const msg = '仓库存在进行中的合并/变基或未解决冲突，请先处理后再 Pull';
      return {
        actionId,
        enabled: false,
        reason: msg,
        shortcutLabel,
        title: `${baseTitle} — ${msg}`,
      };
    }
    if (snap !== null && snap.headKind === 'Detached') {
      const msg = '当前处于分离头状态，无法直接 Pull';
      return {
        actionId,
        enabled: false,
        reason: msg,
        shortcutLabel,
        title: `${baseTitle} — ${msg}`,
      };
    }
    if (action.enabledWhen.requiresUpstream && !ctx.hasUpstream) {
      const msg =
        options.tracking.upstreamStatus === 'unknown'
          ? '正在确认上游跟踪分支状态，暂不可 Pull'
          : '当前分支尚未配置上游远端跟踪分支';
      return {
        actionId,
        enabled: false,
        reason: msg,
        shortcutLabel,
        title: `${baseTitle} — ${msg}`,
      };
    }
  }

  // 2. 与 actionsStore 能力裁决对齐（当绑定隔离 store 或显式启用 syncWithStore 时委托 canExecute）
  if (options.syncWithStore === true && options.actions !== undefined) {
    if (!options.actions.canExecute(actionId, ctx)) {
      const msg = options.actions.hasHandler(actionId)
        ? '当前上下文下不可执行此操作'
        : '当前动作未绑定处理器或未在当前波次开放';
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

  return {
    actionId,
    enabled: true,
    reason: null,
    shortcutLabel,
    title: baseTitle,
  };
}

export function isEventTargetInside(
  container: HTMLElement | null,
  target: EventTarget | null,
): boolean {
  if (container === null || target === null || typeof target !== 'object') {
    return false;
  }
  if (container === target) {
    return true;
  }
  if (
    typeof Node !== 'undefined' &&
    typeof container.contains === 'function' &&
    target instanceof Node
  ) {
    return container.contains(target);
  }
  let cursor: unknown = target;
  while (cursor !== null && typeof cursor === 'object') {
    if (cursor === container) {
      return true;
    }
    const parentNode: unknown = Reflect.get(cursor, 'parentNode');
    const parent: unknown = Reflect.get(cursor, 'parent');
    cursor = parentNode ?? parent ?? null;
  }
  return false;
}
