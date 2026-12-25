// 侧栏分离头（Detached HEAD）解析、条目消毒与专属右键菜单纯逻辑
import type { HeadKind } from '$lib/ipc';
import type { RefEntry, RefTreeSnapshot } from '$lib/ipc_m11';
import { normalizeOptionalCommitOid } from '../../app/branch-input';
import {
  BRANCH_CONTEXT_MENU_ACTION_ORDER,
  BRANCH_CONTEXT_MENU_LABELS,
  type BranchContextMenuItem,
} from './branches-types';

/** 侧栏分离头展示模型（绝不携带上游跟踪与 ahead/behind 差值） */
export interface SidebarDetachedHeadInfo {
  isDetached: true;
  /** 经 40/64 位十六进制校验的完整提交 OID（格式非法或缺失时为 null） */
  fullOid: string | null;
  /** 7 位短提交哈希（展示用，兼容未知 OID 时返回 null） */
  shortOid: string | null;
  /** 主展示文案，例如 HEAD (detached @ deadbee) */
  label: string;
  /** 完整悬停与无障碍说明 */
  ariaLabel: string;
  /** 是否允许在当前分离头提交处原地创建新分支 */
  canCreateBranch: boolean;
}

/** 格式化 7 位短提交 OID（输入为空或无效返回 null） */
export function formatDetachedShortOid(oid: string | null | undefined): string | null {
  if (typeof oid !== 'string') {
    return null;
  }
  const trimmed = oid.trim();
  if (trimmed.length === 0) {
    return null;
  }
  return trimmed.slice(0, 7);
}

/**
 * 解析当前仓库是否处于分离头状态（Detached HEAD）：
 * - 显式传入 `headKind === 'Detached'` 时权威认定为分离头；
 * - 显式传入 `headKind === 'Normal' | 'Unborn'` 时权威认定非分离头；
 * - 未传入 `headKind` 时，当且仅当 `snapshot !== null && snapshot.headRef === null && snapshot.headOid 非空`
 *   且没有任何本地分支标记 `isHead: true` 时推断为分离头。
 */
export function resolveSidebarDetachedHeadInfo(params: {
  headKind?: HeadKind | null;
  headOid?: string | null;
  snapshot?: RefTreeSnapshot | null;
  canCreateBranchAtHead?: boolean;
  isBusy?: boolean;
  disabled?: boolean;
}): SidebarDetachedHeadInfo | null {
  const { headKind, headOid, snapshot } = params;

  let isDetached = false;
  if (headKind === 'Detached') {
    isDetached = true;
  } else if (headKind === 'Normal' || headKind === 'Unborn') {
    isDetached = false;
  } else if (snapshot !== null && snapshot !== undefined) {
    const rawHeadRef = snapshot.headRef?.trim() ?? '';
    const rawHeadOid = snapshot.headOid?.trim() ?? '';
    const hasLocalHead = snapshot.localBranches.some((entry) => entry.isHead);
    isDetached = rawHeadRef.length === 0 && rawHeadOid.length > 0 && !hasLocalHead;
  }

  if (!isDetached) {
    return null;
  }

  const rawOid =
    headOid !== undefined && headOid !== null && headOid.trim().length > 0
      ? headOid
      : (snapshot?.headOid ?? null);
  const fullOid = normalizeOptionalCommitOid(rawOid);
  const shortOid = formatDetachedShortOid(fullOid ?? rawOid);
  const label = shortOid ? `HEAD (detached @ ${shortOid})` : 'HEAD (detached)';
  const ariaLabel = shortOid
    ? `当前处于分离头状态（Detached HEAD @ ${shortOid}），未检出任何本地分支，无上游跟踪关系`
    : '当前处于分离头状态（Detached HEAD），未检出任何本地分支，无上游跟踪关系';

  const canCreateBranch =
    fullOid !== null &&
    params.canCreateBranchAtHead !== false &&
    params.isBusy !== true &&
    params.disabled !== true;

  return {
    isDetached: true,
    fullOid,
    shortOid,
    label,
    ariaLabel,
    canCreateBranch,
  };
}

/**
 * 依据当前是否处于分离头态以及条目类型消毒引用条目：
 * - 分离头态下强制将所有分支的 `isHead` 置为 `false`，杜绝把任何本地分支误标为当前 HEAD；
 * - 远端分支与标签强制移除任何意外的 `isHead` 与 `aheadBehind` 字段，杜绝显示虚假跟踪差值。
 */
export function sanitizeRefEntriesForDisplay(
  entries: readonly RefEntry[],
  isDetachedHead: boolean,
): RefEntry[] {
  let mutated = false;
  const result = entries.map((entry): RefEntry => {
    if (entry.kind !== 'LocalBranch') {
      if (entry.isHead || entry.aheadBehind !== null) {
        mutated = true;
        return {
          ...entry,
          isHead: false,
          aheadBehind: null,
        };
      }
      return entry;
    }
    if (isDetachedHead && entry.isHead) {
      mutated = true;
      return {
        ...entry,
        isHead: false,
      };
    }
    return entry;
  });
  return mutated ? result : [...entries];
}

/** 构建分离头上下文菜单的合成 RefEntry（用于复用统一菜单头与事件结构） */
export function buildDetachedHeadMenuEntry(info: SidebarDetachedHeadInfo): RefEntry {
  return {
    fullName: 'HEAD',
    shortName: info.label,
    kind: 'LocalBranch',
    targetOid: info.fullOid ?? '',
    isHead: true,
    upstreamFullName: null,
    aheadBehind: null,
    remoteName: null,
  };
}

/**
 * 为分离头（Detached HEAD）构建右键菜单项：
 * - 允许基于当前分离头提交创建新本地分支（需具备有效 OID 且非忙碌/禁用）；
 * - 禁用 Checkout / Rename / Delete / Merge into current / Rebase current onto 并给出清晰中文原因。
 */
export function buildDetachedHeadContextMenuItems(
  info: SidebarDetachedHeadInfo,
  options: {
    hasCreateBranchHandler?: boolean;
    isBusy?: boolean;
    disabled?: boolean;
  } = {},
): BranchContextMenuItem[] {
  const busyOrDisabledReason = options.isBusy
    ? '仓库正在执行其他操作，暂不可执行此操作'
    : options.disabled
      ? '当前仓库暂不可执行分支操作'
      : null;

  return BRANCH_CONTEXT_MENU_ACTION_ORDER.map((actionId): BranchContextMenuItem => {
    const label = BRANCH_CONTEXT_MENU_LABELS[actionId];
    const destructive = actionId === 'delete';

    if (actionId === 'new_branch_from') {
      if (busyOrDisabledReason !== null) {
        return {
          id: actionId,
          label: '基于当前分离头创建分支…',
          description: info.shortOid ? `从提交 ${info.shortOid} 新建本地分支` : null,
          disabled: true,
          disabledReason: busyOrDisabledReason,
          destructive,
        };
      }
      if (!info.canCreateBranch || options.hasCreateBranchHandler === false) {
        return {
          id: actionId,
          label: '基于当前分离头创建分支…',
          description: null,
          disabled: true,
          disabledReason:
            info.fullOid === null
              ? '当前分离头缺少有效提交 OID，无法原地创建分支'
              : '当前状态暂不允许基于此分离头创建分支',
          destructive,
        };
      }
      return {
        id: actionId,
        label: '基于当前分离头创建分支…',
        description: info.shortOid
          ? `从当前分离头提交 ${info.shortOid} 创建新本地分支`
          : '从当前分离头提交创建新本地分支',
        disabled: false,
        disabledReason: null,
        destructive,
      };
    }

    if (actionId === 'checkout') {
      return {
        id: actionId,
        label,
        disabled: true,
        disabledReason: '当前已处于该分离头提交（HEAD），无需重复检出',
        destructive,
      };
    }

    if (actionId === 'rename') {
      return {
        id: actionId,
        label,
        disabled: true,
        disabledReason: '分离头不是本地分支，无法重命名',
        destructive,
      };
    }

    if (actionId === 'delete') {
      return {
        id: actionId,
        label,
        disabled: true,
        disabledReason: '分离头不是本地分支，无法删除',
        destructive,
      };
    }

    if (actionId === 'merge_into_current') {
      return {
        id: actionId,
        label,
        disabled: true,
        disabledReason: '当前即该分离头提交，无法合并到自身',
        destructive,
      };
    }

    return {
      id: actionId,
      label,
      disabled: true,
      disabledReason: '当前即该分离头提交，无法变基到自身',
      destructive,
    };
  });
}
