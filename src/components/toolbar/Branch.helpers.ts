import { getActionById, normalizeShortcut, type ActionRuntimeContext } from '$lib/actions';
import type { RepoSnapshot } from '$lib/ipc';
import type { RefEntry, RefTreeSnapshot } from '$lib/ipc_m11';
import { evaluateActionEnablement, type ActionsStore } from '$stores/actions.svelte';
import {
  detectKeyboardPlatform,
  type DeliveredWavesOption,
  type KeyboardPlatform,
} from '$stores/focus.svelte';
import {
  type BranchDropdownItem,
  type BranchCurrentSummary,
  type BranchFocusableTarget,
  BRANCH_DEFAULT_DELIVERED_WAVES,
  BRANCH_ACTION_IDS,
  type BranchActionCapability,
} from './Branch.types';

/** 构建本地分支下拉列表视图模型（当前 HEAD 置顶，保留脏态与 ahead/behind 差值） */
export function buildBranchDropdownItems(
  snapshot: RepoSnapshot | null,
  refs: RefTreeSnapshot | null,
): BranchDropdownItem[] {
  if (snapshot === null) {
    return [];
  }
  const matchingRefs =
    refs !== null && refs.repoId === snapshot.repoId ? refs : null;
  const isDirty =
    (matchingRefs?.dirty === true) || snapshot.files.length > 0;

  if (matchingRefs !== null && matchingRefs.localBranches.length > 0) {
    const items: BranchDropdownItem[] = matchingRefs.localBranches.map(
      (entry: RefEntry) => {
        const ab = entry.aheadBehind;
        const ahead = ab ? Math.max(0, ab.ahead) : 0;
        const behind = ab ? Math.max(0, ab.behind) : 0;
        const fullName =
          entry.fullName.trim().length > 0
            ? entry.fullName.trim()
            : `refs/heads/${entry.shortName}`;
        const isHead =
          snapshot.headKind === 'Normal'
            ? snapshot.headBranch !== null && snapshot.headBranch.trim().length > 0
              ? entry.shortName === snapshot.headBranch.trim() ||
                fullName === snapshot.headBranch.trim()
              : entry.isHead
            : false;
        return {
          shortName: entry.shortName,
          fullName,
          targetOid: entry.targetOid,
          isHead,
          upstreamFullName: entry.upstreamFullName,
          ahead,
          behind,
          diverged: ab ? ab.diverged || (ahead > 0 && behind > 0) : false,
          hasAheadBehind: ab !== null,
          dirty: isHead && isDirty,
        };
      },
    );
    items.sort((a, b) => {
      if (a.isHead !== b.isHead) {
        return a.isHead ? -1 : 1;
      }
      return a.shortName.localeCompare(b.shortName);
    });
    return items;
  }

  if (
    snapshot.headKind === 'Normal' &&
    snapshot.headBranch !== null &&
    snapshot.headBranch.trim().length > 0
  ) {
    const shortName = snapshot.headBranch.trim();
    return [
      {
        shortName,
        fullName: `refs/heads/${shortName}`,
        targetOid: snapshot.headOid ?? '',
        isHead: true,
        upstreamFullName: null,
        ahead: 0,
        behind: 0,
        diverged: false,
        hasAheadBehind: false,
        dirty: isDirty,
      },
    ];
  }

  return [];
}

/** 构建工具栏当前分支按钮摘要 */
export function buildBranchCurrentSummary(
  snapshot: RepoSnapshot | null,
  refs: RefTreeSnapshot | null,
  items: readonly BranchDropdownItem[],
): BranchCurrentSummary {
  if (snapshot === null) {
    return {
      hasRepo: false,
      headKind: null,
      branchName: null,
      displayLabel: '未打开仓库',
      dirty: false,
      ahead: 0,
      behind: 0,
      diverged: false,
    };
  }

  const matchingRefs =
    refs !== null && refs.repoId === snapshot.repoId ? refs : null;
  const dirty = (matchingRefs?.dirty === true) || snapshot.files.length > 0;
  const headItem = items.find((item) => item.isHead) ?? null;
  const shortOid =
    snapshot.headOid && snapshot.headOid.trim().length > 0
      ? snapshot.headOid.trim().slice(0, 7)
      : null;

  let displayLabel: string;
  switch (snapshot.headKind) {
    case 'Normal':
      displayLabel = snapshot.headBranch ?? headItem?.shortName ?? 'HEAD';
      break;
    case 'Unborn':
      displayLabel = `Unborn (${snapshot.headBranch ?? 'main'})`;
      break;
    case 'Detached':
      displayLabel = shortOid ? `Detached @ ${shortOid}` : 'Detached HEAD';
      break;
  }

  return {
    hasRepo: true,
    headKind: snapshot.headKind,
    branchName:
      snapshot.headKind === 'Normal'
        ? (snapshot.headBranch ?? headItem?.shortName ?? null)
        : null,
    displayLabel,
    dirty,
    ahead: headItem?.ahead ?? 0,
    behind: headItem?.behind ?? 0,
    diverged: headItem?.diverged ?? false,
  };
}

/** 安全捕获当前拥有 focus() 的元素，支持判断节点是否仍挂载在树中 */
export function captureBranchFocusTarget(
  element: unknown,
): BranchFocusableTarget | null {
  if (element === null || element === undefined || typeof element !== 'object') {
    return null;
  }
  const focusFn: unknown = Reflect.get(element, 'focus');
  if (typeof focusFn !== 'function') {
    return null;
  }
  return {
    focus() {
      Reflect.apply(focusFn, element, []);
    },
    isAlive() {
      const connected: unknown = Reflect.get(element, 'isConnected');
      if (typeof connected === 'boolean') {
        return connected;
      }
      const parentNode: unknown = Reflect.get(element, 'parentNode');
      const parent: unknown = Reflect.get(element, 'parent');
      return parentNode !== null && parentNode !== undefined
        ? true
        : parent !== null && parent !== undefined;
    },
  };
}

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
    return BRANCH_DEFAULT_DELIVERED_WAVES;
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

/** 评估 branch.new / branch.checkout 的统一启用能力（共用 ACTION_CATALOG 与 actionsStore 规则） */
export function evaluateBranchActionCapability(
  actionId: typeof BRANCH_ACTION_IDS.NEW | typeof BRANCH_ACTION_IDS.CHECKOUT,
  ctx: ActionRuntimeContext,
  options: {
    snapshot: RepoSnapshot | null;
    actions?: ActionsStore;
    syncWithStore?: boolean;
    deliveredWaves?: DeliveredWavesOption;
    deliveredActionIds?: ReadonlySet<string> | readonly string[];
    platform?: KeyboardPlatform;
    /** 为 true 时评估基于显式起点（如远端跟踪分支）建分支的能力，不依赖当前 HEAD 是否已出生（P2-04） */
    allowExplicitStartPoint?: boolean;
  },
): BranchActionCapability {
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
      reason: '未注册的分支动作',
      shortcutLabel,
      title: `${baseTitle} — 未注册的分支动作`,
    };
  }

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

  if (
    actionId === BRANCH_ACTION_IDS.NEW &&
    options.allowExplicitStartPoint !== true &&
    options.snapshot !== null &&
    options.snapshot.headKind === 'Unborn' &&
    !options.snapshot.allowedActions.canCreateBranchAtHead
  ) {
    const msg = '空仓库尚无提交，无法基于当前 HEAD 创建新分支';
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
        ? '当前上下文下不可执行此分支操作'
        : '当前分支动作未绑定处理器或未开放';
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
