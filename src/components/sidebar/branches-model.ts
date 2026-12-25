
// 侧边栏分支区块纯逻辑：Checkout 规则、6 项右键菜单、Fetch 时间与模式默认文案
import type { RefEntry, RefTreeSnapshot } from '$lib/ipc_m11';
import type { RefTreeMode } from './ref-tree-types';
import {
  BRANCH_CONTEXT_MENU_ACTION_ORDER,
  BRANCH_CONTEXT_MENU_LABELS,
  type BranchContextMenuItem,
  type BuildBranchContextMenuOptions,
} from './branches-types';

/** 判断目标引用当前是否允许执行 Checkout 操作 */
export function isBranchCheckoutAllowed(
  entry: RefEntry,
  options: BuildBranchContextMenuOptions = {},
): { allowed: boolean; reason: string | null } {
  if (entry.isHead) {
    return {
      allowed: false,
      reason: '当前已检出该分支（HEAD），无需重复检出',
    };
  }
  if (options.isBusy) {
    return {
      allowed: false,
      reason: '仓库正在执行其他操作，暂不可检出',
    };
  }
  if (options.disabled) {
    return {
      allowed: false,
      reason: '当前仓库暂不可执行分支操作',
    };
  }
  return { allowed: true, reason: null };
}

/**
 * 为指定引用构建分支右键/上下文菜单全部 6 项及其启用态与中文禁用原因：
 * 1. Checkout
 * 2. New Branch from…
 * 3. Rename…
 * 4. Delete…
 * 5. Merge into current
 * 6. Rebase current onto…
 * 当前分支（isHead）的「Checkout」与「Delete…」（及自指向的 Merge/Rebase）明确禁用并附带中文原因。
 */
export function buildBranchContextMenuItems(
  entry: RefEntry,
  options: BuildBranchContextMenuOptions = {},
): BranchContextMenuItem[] {
  const busyOrDisabledReason = options.isBusy
    ? '仓库正在执行其他操作，暂不可执行此操作'
    : options.disabled
      ? '当前仓库暂不可执行分支操作'
      : null;
  const isLocal = entry.kind === 'LocalBranch';

  return BRANCH_CONTEXT_MENU_ACTION_ORDER.map((actionId): BranchContextMenuItem => {
    const label = BRANCH_CONTEXT_MENU_LABELS[actionId];
    const destructive = actionId === 'delete';

    if (actionId === 'checkout') {
      const check = isBranchCheckoutAllowed(entry, options);
      return {
        id: actionId,
        label,
        disabled: !check.allowed,
        disabledReason: check.reason,
        destructive,
      };
    }

    if (actionId === 'new_branch_from') {
      return {
        id: actionId,
        label,
        disabled: busyOrDisabledReason !== null,
        disabledReason: busyOrDisabledReason,
        destructive,
      };
    }

    if (actionId === 'rename') {
      if (!isLocal) {
        return {
          id: actionId,
          label,
          disabled: true,
          disabledReason: '仅支持重命名本地分支',
          destructive,
        };
      }
      return {
        id: actionId,
        label,
        disabled: busyOrDisabledReason !== null,
        disabledReason: busyOrDisabledReason,
        destructive,
      };
    }

    if (actionId === 'delete') {
      if (entry.isHead) {
        return {
          id: actionId,
          label,
          disabled: true,
          disabledReason: '无法删除当前检出的分支（HEAD），请先切换到其他分支',
          destructive,
        };
      }
      if (!isLocal) {
        return {
          id: actionId,
          label,
          disabled: true,
          disabledReason: '当前分支菜单仅支持删除本地分支',
          destructive,
        };
      }
      return {
        id: actionId,
        label,
        disabled: busyOrDisabledReason !== null,
        disabledReason: busyOrDisabledReason,
        destructive,
      };
    }

    if (actionId === 'merge_into_current') {
      if (entry.isHead) {
        return {
          id: actionId,
          label,
          disabled: true,
          disabledReason: '当前分支即合并目标，无法合并到自身',
          destructive,
        };
      }
      return {
        id: actionId,
        label,
        disabled: busyOrDisabledReason !== null,
        disabledReason: busyOrDisabledReason,
        destructive,
      };
    }

    // rebase_current_onto
    if (entry.isHead) {
      return {
        id: actionId,
        label,
        disabled: true,
        disabledReason: '当前分支即变基目标，无法变基到自身',
        destructive,
      };
    }
    return {
      id: actionId,
      label,
      disabled: busyOrDisabledReason !== null,
      disabledReason: busyOrDisabledReason,
      destructive,
    };
  });
}

/** 将上次 Fetch 毫秒时间戳格式化为直观中文文案（独立纯函数，不依赖跨组件运行时导入） */
export function formatBranchesLastFetchTime(
  timestampMs: number | null | undefined,
  nowMs: number = Date.now(),
): string {
  if (
    timestampMs === null ||
    timestampMs === undefined ||
    typeof timestampMs !== 'number' ||
    !Number.isFinite(timestampMs) ||
    timestampMs <= 0
  ) {
    return '尚未 Fetch';
  }
  const diffMs = Math.max(0, nowMs - timestampMs);
  if (diffMs < 60_000) {
    return '刚刚 Fetch';
  }
  const minutes = Math.floor(diffMs / 60_000);
  if (minutes < 60) {
    return `${minutes} 分钟前 Fetch`;
  }
  const hours = Math.floor(minutes / 60);
  if (hours < 24) {
    return `${hours} 小时前 Fetch`;
  }
  const days = Math.floor(hours / 24);
  if (days < 30) {
    return `${days} 天前 Fetch`;
  }
  const date = new Date(timestampMs);
  const yyyy = date.getUTCFullYear();
  const mm = String(date.getUTCMonth() + 1).padStart(2, '0');
  const dd = String(date.getUTCDate()).padStart(2, '0');
  return `上次 Fetch ${yyyy}-${mm}-${dd}`;
}

/** 提取当前区块展示的引用列表 */
export function resolveBranchesEntries(
  snapshot: RefTreeSnapshot | null | undefined,
  branches: readonly RefEntry[] | undefined,
  mode: RefTreeMode = 'local',
): readonly RefEntry[] {
  if (branches !== undefined) {
    return branches;
  }
  if (!snapshot) {
    return [];
  }
  if (mode === 'remote') {
    return snapshot.remoteBranches;
  }
  if (mode === 'tags') {
    return snapshot.tags;
  }
  if (mode === 'all') {
    return [
      ...snapshot.localBranches,
      ...snapshot.remoteBranches,
      ...snapshot.tags,
    ];
  }
  return snapshot.localBranches;
}

/** 按引用树模式解析默认无障碍标签，支持外部 ariaLabel 显式覆盖 */
export function resolveBranchesTreeAriaLabel(
  mode: RefTreeMode = 'local',
  ariaLabel?: string,
): string {
  if (ariaLabel !== undefined && ariaLabel.trim().length > 0) {
    return ariaLabel;
  }
  if (mode === 'remote') {
    return '远端分支引用树';
  }
  if (mode === 'tags') {
    return '标签引用树';
  }
  if (mode === 'all') {
    return 'Git 引用导航树';
  }
  return '本地分支引用树';
}

/** 按模式解析区块默认标题（向后兼容：local 模式默认 'BRANCHES'） */
export function resolveBranchesSectionTitle(
  mode: RefTreeMode,
  title?: string,
): string {
  if (title !== undefined) {
    return title;
  }
  if (mode === 'remote') {
    return 'REMOTES';
  }
  if (mode === 'tags') {
    return 'TAGS';
  }
  if (mode === 'all') {
    return 'REFS';
  }
  return 'BRANCHES';
}

/** 按模式解析空列表默认提示文案（向后兼容：local 模式默认 'No local branches'） */
export function resolveBranchesEmptyText(
  mode: RefTreeMode,
  emptyText?: string,
): string {
  if (emptyText !== undefined) {
    return emptyText;
  }
  if (mode === 'remote') {
    return 'No remotes configured';
  }
  if (mode === 'tags') {
    return 'No tags';
  }
  if (mode === 'all') {
    return 'No refs';
  }
  return 'No local branches';
}

/** 按目标引用类型构建上下文菜单的无障碍标签 */
export function resolveContextMenuAriaLabel(entry: RefEntry): string {
  if (entry.kind === 'Tag') {
    return `标签 ${entry.shortName} 操作菜单`;
  }
  if (entry.kind === 'RemoteBranch') {
    return `远端分支 ${entry.shortName} 操作菜单`;
  }
  return `分支 ${entry.shortName} 操作菜单`;
}
