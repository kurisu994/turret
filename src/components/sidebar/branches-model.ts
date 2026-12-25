
// 侧边栏分支区块纯逻辑：Checkout 规则、右键菜单（含远端分支创建本地跟踪分支）、Fetch 时间与模式默认文案
import type { RefEntry, RefTreeSnapshot } from '$lib/ipc_m11';
import { formatDetachedShortOid } from './detached-head-model';
import { resolveRemoteBranchParts } from './ref-tree-build';
import type { RefTreeMode } from './ref-tree-types';
import {
  BRANCH_CONTEXT_MENU_ACTION_ORDER,
  BRANCH_CONTEXT_MENU_LABELS,
  REMOTE_BRANCH_CONTEXT_MENU_ACTION_ORDER,
  type BranchContextMenuItem,
  type BranchContextMenuRole,
  type BuildBranchContextMenuOptions,
} from './branches-types';

/** 远端分支「检出（分离头）」文案，与「创建本地跟踪分支…」明确区分 */
export const REMOTE_BRANCH_CHECKOUT_DETACHED_LABEL = '检出（分离头）';

/**
 * 判断引用条目是否为远端 HEAD 符号引用（如 refs/remotes/origin/HEAD 或 origin/HEAD，R3-P2-01）：
 * - 当后端已结合有效 fetch refspec 核实该条目为非符号直接引用并填充合法 `trackableBranchName`（如自定义 refspec 下的 `release/HEAD`）时，
 *   绝不仅凭相对路径名称 `HEAD` 误隐藏跟踪菜单；
 * - 缺省无后端映射元数据时，仍过滤顶层相对路径为 `HEAD` 的符号引用。
 */
export function isRemoteSymbolicHeadEntry(entry: RefEntry): boolean {
  if (entry.kind !== 'RemoteBranch') {
    return false;
  }
  if (
    typeof entry.trackableBranchName === 'string' &&
    entry.trackableBranchName.length > 0 &&
    entry.trackableBranchName !== 'HEAD'
  ) {
    return false;
  }
  const parts = resolveRemoteBranchParts(entry);
  if (parts === null) {
    return true;
  }
  return parts.relativePath === 'HEAD';
}

/** 从远端跟踪分支条目推导建议的本地分支名（优先使用后端有效 refspec 推导的 `trackableBranchName`，否则剥离远端前缀）与上游展示名 */
export function suggestLocalBranchNameFromRemote(entry: RefEntry): {
  localBranchName: string;
  upstreamDisplayName: string;
} | null {
  if (entry.kind !== 'RemoteBranch' || isRemoteSymbolicHeadEntry(entry)) {
    return null;
  }
  const parts = resolveRemoteBranchParts(entry);
  if (parts === null || parts.relativePath.length === 0) {
    return null;
  }
  const localBranchName =
    typeof entry.trackableBranchName === 'string' &&
    entry.trackableBranchName.length > 0 &&
    entry.trackableBranchName !== 'HEAD'
      ? entry.trackableBranchName
      : parts.relativePath;
  return {
    localBranchName,
    upstreamDisplayName: parts.displayPath,
  };
}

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
 * 为指定引用构建分支右键/上下文菜单项及其启用态与中文禁用原因：
 * - 本地分支与标签固定 6 项：Checkout、New Branch from…、Rename…、Delete…、Merge into current、Rebase current onto…；
 * - 普通远端跟踪分支（排除 origin/HEAD 等符号引用）额外提供「创建本地跟踪分支…」，并将 Checkout 文案明确标注为「检出（分离头）」；
 * - 当前分支（isHead）的「Checkout」与「Delete…」（及自指向的 Merge/Rebase）明确禁用并附带中文原因。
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
  const isRemote = entry.kind === 'RemoteBranch';
  const isTrackableRemote = isRemote && !isRemoteSymbolicHeadEntry(entry);
  const actionOrder = isTrackableRemote
    ? REMOTE_BRANCH_CONTEXT_MENU_ACTION_ORDER
    : BRANCH_CONTEXT_MENU_ACTION_ORDER;

  const isDetachedHead = options.currentHeadKind === 'Detached';
  const isUnbornHead = options.currentHeadKind === 'Unborn';
  const trimmedHeadBranch = options.currentHeadBranch?.trim() ?? '';
  const detachedShortOid = formatDetachedShortOid(options.currentHeadOid);
  const currentTargetLabel = isDetachedHead
    ? detachedShortOid
      ? `当前分离头（detached @ ${detachedShortOid}）`
      : '当前分离头'
    : trimmedHeadBranch.length > 0
      ? `当前分支 ${trimmedHeadBranch}`
      : '当前分支';
  const rebaseSourcePhrase = isDetachedHead
    ? `${currentTargetLabel}的提交`
    : trimmedHeadBranch.length > 0
      ? `当前分支 ${trimmedHeadBranch} 的提交`
      : '当前分支的提交';

  return actionOrder.map((actionId): BranchContextMenuItem => {
    const label =
      actionId === 'checkout' && isRemote
        ? REMOTE_BRANCH_CHECKOUT_DETACHED_LABEL
        : BRANCH_CONTEXT_MENU_LABELS[actionId];
    const destructive = actionId === 'delete';

    if (actionId === 'checkout') {
      const check = isBranchCheckoutAllowed(entry, options);
      const description = check.allowed
        ? isRemote
          ? `检出 ${entry.shortName} 的提交（进入分离头状态，不创建本地分支）`
          : entry.kind === 'Tag'
            ? `检出标签 ${entry.shortName}（进入分离头状态）`
            : `切换到本地分支 ${entry.shortName}`
        : null;
      return {
        id: actionId,
        label,
        description,
        disabled: !check.allowed,
        disabledReason: check.reason,
        destructive,
      };
    }

    if (actionId === 'create_tracking_branch') {
      return {
        id: actionId,
        label,
        description:
          busyOrDisabledReason === null
            ? `基于 ${entry.shortName} 新建本地分支并建立上游跟踪`
            : null,
        disabled: busyOrDisabledReason !== null,
        disabledReason: busyOrDisabledReason,
        destructive,
      };
    }

    if (actionId === 'new_branch_from') {
      return {
        id: actionId,
        label,
        description: null,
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
          description: null,
          disabled: true,
          disabledReason: '仅支持重命名本地分支',
          destructive,
        };
      }
      return {
        id: actionId,
        label,
        description: null,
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
          description: null,
          disabled: true,
          disabledReason: '无法删除当前检出的分支（HEAD），请先切换到其他分支',
          destructive,
        };
      }
      if (!isLocal) {
        return {
          id: actionId,
          label,
          description: null,
          disabled: true,
          disabledReason: '当前分支菜单仅支持删除本地分支',
          destructive,
        };
      }
      return {
        id: actionId,
        label,
        description: null,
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
          description: null,
          disabled: true,
          disabledReason: '当前分支即合并目标，无法合并到自身',
          destructive,
        };
      }
      if (isUnbornHead) {
        return {
          id: actionId,
          label,
          description: null,
          disabled: true,
          disabledReason: '当前仓库尚未创建首个提交，无法执行合并',
          destructive,
        };
      }
      return {
        id: actionId,
        label,
        description:
          busyOrDisabledReason === null
            ? `将 ${entry.shortName} 合入${currentTargetLabel}`
            : null,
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
        description: null,
        disabled: true,
        disabledReason: '当前分支即变基目标，无法变基到自身',
        destructive,
      };
    }
    if (isUnbornHead) {
      return {
        id: actionId,
        label,
        description: null,
        disabled: true,
        disabledReason: '当前仓库尚未创建首个提交，无法执行变基',
        destructive,
      };
    }
    return {
      id: actionId,
      label,
      description:
        busyOrDisabledReason === null
          ? `将${rebaseSourcePhrase}重放到 ${entry.shortName} 上`
          : null,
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

/** 按目标引用类型解析右键菜单头部角色标识与中文标签 */
export function resolveContextMenuRoleBadge(
  entry: RefEntry,
  isDetachedHead = false,
): { role: BranchContextMenuRole; label: string } {
  if (isDetachedHead) {
    return { role: 'detached', label: '分离头' };
  }
  if (entry.kind === 'RemoteBranch') {
    return { role: 'remote', label: '远端' };
  }
  if (entry.kind === 'Tag') {
    return { role: 'tag', label: '标签' };
  }
  return { role: 'local', label: '本地' };
}

/** 按目标引用类型构建上下文菜单的无障碍标签 */
export function resolveContextMenuAriaLabel(
  entry: RefEntry,
  isDetachedHead = false,
): string {
  if (isDetachedHead) {
    return `分离头 ${entry.shortName} 操作菜单`;
  }
  if (entry.kind === 'Tag') {
    return `标签 ${entry.shortName} 操作菜单`;
  }
  if (entry.kind === 'RemoteBranch') {
    return `远端分支 ${entry.shortName} 操作菜单`;
  }
  return `分支 ${entry.shortName} 操作菜单`;
}
