
// 侧边栏分支区块与右键菜单公共类型契约（纯类型模块，不依赖组件）
import type { HeadKind } from '$lib/ipc';
import type { RefEntry, RefSelectionIntent, RefTreeSnapshot } from '$lib/ipc_m11';
import type { RefTreeMode } from './ref-tree-types';

export type {
  RefSyncDeltaView,
  RefTreeContextMenuPayload,
  RefTreeFolderNode,
  RefTreeLeafNode,
  RefTreeMode,
  RefTreeNode,
  RefTreeRemoteGroupNode,
  RefTreeSelectPayload,
  RefTreeVisibleNode,
} from './ref-tree-types';

export type BranchContextMenuActionId =
  | 'checkout'
  | 'create_tracking_branch'
  | 'new_branch_from'
  | 'rename'
  | 'delete'
  | 'merge_into_current'
  | 'rebase_current_onto';

/** 本地分支与标签右键菜单动作固定顺序 */
export const BRANCH_CONTEXT_MENU_ACTION_ORDER: readonly BranchContextMenuActionId[] = [
  'checkout',
  'new_branch_from',
  'rename',
  'delete',
  'merge_into_current',
  'rebase_current_onto',
] as const;

/** 可跟踪远端分支右键菜单动作固定顺序（与「检出（分离头）」明确区分） */
export const REMOTE_BRANCH_CONTEXT_MENU_ACTION_ORDER: readonly BranchContextMenuActionId[] = [
  'checkout',
  'create_tracking_branch',
  'new_branch_from',
  'rename',
  'delete',
  'merge_into_current',
  'rebase_current_onto',
] as const;

/** 分支右键菜单文案映射 */
export const BRANCH_CONTEXT_MENU_LABELS: Readonly<
  Record<BranchContextMenuActionId, string>
> = {
  checkout: 'Checkout',
  create_tracking_branch: '创建本地跟踪分支…',
  new_branch_from: 'New Branch from…',
  rename: 'Rename…',
  delete: 'Delete…',
  merge_into_current: 'Merge into current',
  rebase_current_onto: 'Rebase current onto…',
};

/** 单条分支上下文菜单项描述（含禁用状态、方向/作用副说明与中文禁用原因） */
export interface BranchContextMenuItem {
  id: BranchContextMenuActionId;
  label: string;
  /** 可选方向或作用副说明（如合并/变基目标方向，帮助用户无歧义判断影响对象） */
  description?: string | null;
  disabled: boolean;
  disabledReason: string | null;
  destructive: boolean;
}

/** 分支右键菜单角色标签 */
export type BranchContextMenuRole = 'local' | 'remote' | 'tag' | 'detached';

/** 分支右键菜单打开态快照 */
export interface BranchContextMenuState {
  entry: RefEntry;
  triggerNodeId: string;
  clientX: number;
  clientY: number;
  /** 是否针对分离头（Detached HEAD）触发的上下文菜单 */
  isDetachedHead?: boolean;
}

/** 分支选择回调载荷（严格区分 BrowseHistory 与 Checkout 两类意图） */
export interface BranchSelectionEvent {
  entry: RefEntry;
  /** 完整 Git 引用名（如 refs/heads/feat/a），可直接传递给 repoListHistory 或 检出引用 IPC */
  refName: string;
  /** 简短引用名（如 feat/a） */
  shortName: string;
  /** 明确的选择意图：单击/Enter 为 BrowseHistory，双击/菜单 Checkout 为 Checkout */
  intent: RefSelectionIntent;
  /** 触发来源 */
  source: 'click' | 'double_click' | 'keyboard' | 'context_menu';
}

/** 分支右键/上下文菜单动作回调载荷 */
export interface BranchContextActionEvent {
  action: BranchContextMenuActionId;
  entry: RefEntry;
  refName: string;
  shortName: string;
  /** 当 action === 'checkout' 时明确携带 'Checkout' 意图 */
  intent?: RefSelectionIntent;
}

/** 构建分支上下文菜单项的选项 */
export interface BuildBranchContextMenuOptions {
  isBusy?: boolean;
  disabled?: boolean;
  /** 当前检出的本地分支短名（用于生成清晰的合并/变基方向说明） */
  currentHeadBranch?: string | null;
  /** 当前仓库 HEAD 类型（Normal / Detached / Unborn） */
  currentHeadKind?: HeadKind | null;
  /** 当前仓库 HEAD 提交 OID（分离头下用于展示短 SHA） */
  currentHeadOid?: string | null;
}

/** Branches.svelte 对外公开的 Svelte 5 $props() 接口 */
export interface BranchesProps {
  /** 完整仓库引用树快照（提供 localBranches、dirty、lastFetchTimestampMs 与 repoId） */
  snapshot?: RefTreeSnapshot | null;
  /** 可选直接传入本地分支（或指定 mode 对应的引用）列表，传入时优先于 snapshot 内列表 */
  branches?: readonly RefEntry[];
  /** 透传给 RefTree 的模式（默认 'local'） */
  mode?: RefTreeMode;
  /** 当前仓库权威 HEAD 类型（用于严格展示分离头与合并/变基方向提示） */
  headKind?: HeadKind | null;
  /** 当前仓库权威 HEAD 提交 OID（用于分离头展示与原地建分支） */
  headOid?: string | null;
  /** 当前仓库检出的本地分支短名（用于右键菜单方向说明） */
  headBranch?: string | null;
  /** 是否允许在当前分离头提交处原地创建分支 */
  canCreateBranchAtHead?: boolean;
  /** 当前是否正在浏览分离头 HEAD 的提交历史（用于高亮分离头卡片） */
  isDetachedHeadSelected?: boolean;
  /** 工作区脏标记覆盖（省略时取 snapshot.dirty） */
  dirty?: boolean;
  /** 上次 Fetch 时间戳毫秒数覆盖（省略时取 snapshot.lastFetchTimestampMs） */
  lastFetchTimestampMs?: number | null;
  /** 当前时间戳覆盖（供测试稳定格式化相对时间） */
  nowMs?: number;
  /** 受控选中引用（支持 fullName 或 shortName） */
  selectedRef?: string | null;
  /** 非受控模式默认选中引用 */
  defaultSelectedRef?: string | null;
  /** 初始折叠节点 ID 列表 */
  initialCollapsedIds?: readonly string[];
  /** 标签路径折叠开关（仅 mode 为 tags/all 时生效，默认 true） */
  collapseTagPaths?: boolean;
  /** 受控区块展开态（省略时由内部管理） */
  expanded?: boolean;
  /** 非受控模式下区块初始是否展开（默认 true） */
  defaultExpanded?: boolean;
  /** 是否渲染 BRANCHES 区块头部（默认 true；嵌入已有标题栏的父级时可设为 false） */
  showSectionHeader?: boolean;
  /** 区块标题（默认 'BRANCHES'） */
  title?: string;
  /** 是否展示上次 Fetch 时间与工作区脏状态摘要条（默认 true） */
  showStatusMeta?: boolean;
  /** 仓库当前是否处于忙碌态（忙碌时禁用写操作菜单项与双击检出） */
  isBusy?: boolean;
  /** 统一禁用写操作标记（默认 false） */
  disabled?: boolean;
  /** 空分支列表文案（省略时按 mode 选用默认提示，local 模式默认 'No local branches'） */
  emptyText?: string;
  /** 内部 RefTree 的无障碍标签覆盖（省略时按 mode 区分本地分支/远端分支/标签引用树） */
  ariaLabel?: string;
  /** 内部 RefTree 的 data-testid 前缀（默认 'branches-tree'） */
  treeTestIdPrefix?: string;
  /** BRANCHES 区块展开/折叠回调 */
  onToggleSection?: (expanded: boolean) => void;
  /** 树内文件夹节点折叠/展开回调 */
  onToggleCollapse?: (nodeId: string, collapsed: boolean) => void;
  /** 统一引用选择意图回调（严格区分 intent: 'BrowseHistory' | 'Checkout'） */
  onSelectRef?: (event: BranchSelectionEvent) => void;
  /** 仅历史浏览回调（单击或 Enter 触发，绝不修改 HEAD） */
  onBrowseRef?: (event: BranchSelectionEvent) => void;
  /** 检出分支回调（双击或右键菜单「Checkout」触发，交由父级调用 检出引用 IPC） */
  onCheckoutRef?: (event: BranchSelectionEvent) => void;
  /** 右键菜单统一动作回调（全部 6 项均回调） */
  onContextAction?: (event: BranchContextActionEvent) => void;
  /** 右键菜单专项回调：基于该远端分支创建本地跟踪分支（仅对非 HEAD 符号引用的远端分支可用） */
  onCreateTrackingBranch?: (entry: RefEntry) => void;
  /** 右键菜单专项回调：基于该分支新建分支（New Branch from…） */
  onNewBranchFrom?: (entry: RefEntry) => void;
  /** 右键菜单专项回调：重命名分支（Rename…） */
  onRenameBranch?: (entry: RefEntry) => void;
  /** 右键菜单专项回调：删除分支（Delete…） */
  onDeleteBranch?: (entry: RefEntry) => void;
  /** 右键菜单专项回调：合并到当前分支（Merge into current） */
  onMergeIntoCurrent?: (entry: RefEntry) => void;
  /** 右键菜单专项回调：将当前分支变基到该分支（Rebase current onto…） */
  onRebaseCurrentOnto?: (entry: RefEntry) => void;
  /** 分离头状态条/右键菜单回调：基于当前分离头提交创建新本地分支 */
  onCreateBranchAtHead?: (headOid: string) => void;
}
