
// 引用树公共类型与标题契约（纯类型/常量模块，不依赖组件）
import type { HeadKind } from '$lib/ipc';
import type { RefEntry, RefSelectionIntent, RefTreeSnapshot } from '$lib/ipc_m11';

export type RefTreeMode = 'local' | 'remote' | 'tags' | 'all';

/** 引用树分组域标识 */
export type RefTreeGroupKind = 'local' | 'remote' | 'tag';

/** 引用树可见节点类别 */
export type RefTreeNodeKind = 'section' | 'remote_group' | 'folder' | 'ref';

/** 引用树分区标题映射（用于 mode === 'all' 全量模式） */
export const REF_TREE_GROUP_TITLES: Readonly<Record<RefTreeGroupKind, string>> = {
  local: 'BRANCHES',
  remote: 'REMOTES',
  tag: 'TAGS',
};

/** 引用树文件夹节点（按 `/` 路径层级自动聚合） */
export interface RefTreeFolderNode {
  kind: 'folder';
  id: string;
  group: RefTreeGroupKind;
  name: string;
  /** 当前组内的相对目录路径（例如 feat 或 feat/ui） */
  path: string;
  remoteName: string | null;
  depth: number;
  refCount: number;
  hasHead: boolean;
  children: RefTreeNode[];
}

/** 远端分组节点（按 remoteName 聚合远端分支） */
export interface RefTreeRemoteGroupNode {
  kind: 'remote_group';
  id: string;
  group: 'remote';
  remoteName: string;
  name: string;
  depth: number;
  refCount: number;
  hasHead: boolean;
  children: RefTreeNode[];
}

/** 引用树叶子节点（对应真实 Git 引用条目） */
export interface RefTreeLeafNode {
  kind: 'ref';
  id: string;
  group: RefTreeGroupKind;
  /** 叶子短名（路径最后一段；不折叠标签路径时为完整 shortName） */
  name: string;
  /** 用于提示与展示的相对引用路径（例如 feat/ui/tree 或 origin/feat/ui/tree） */
  displayPath: string;
  /** 完整 Git 引用名（例如 refs/heads/feat/ui/tree） */
  fullName: string;
  remoteName: string | null;
  depth: number;
  entry: RefEntry;
}

/** 引用树静态层级节点联合类型 */
export type RefTreeNode =
  | RefTreeFolderNode
  | RefTreeRemoteGroupNode
  | RefTreeLeafNode;

/** 展平后的单个可见引用树节点 */
export interface RefTreeVisibleNode {
  id: string;
  kind: RefTreeNodeKind;
  group: RefTreeGroupKind;
  label: string;
  /** 用于展示完整路径的显示名（例如 feat/ui/tree 或 origin/main） */
  displayPath: string;
  /** 完整 Git 引用名或节点语义标识 */
  fullName: string;
  /** 悬停 title 提示文本（确保长分支名截断后仍可完整查看） */
  title: string;
  depth: number;
  parentId: string | null;
  expandable: boolean;
  expanded: boolean;
  selectable: boolean;
  refCount?: number;
  hasHead?: boolean;
  remoteName?: string | null;
  entry?: RefEntry;
}

/** 引用选择意图回调载荷（严格区分 BrowseHistory 与 Checkout） */
export interface RefTreeSelectPayload {
  entry: RefEntry;
  node: RefTreeVisibleNode;
  intent: RefSelectionIntent;
  source: 'click' | 'double_click' | 'keyboard';
}

/** 引用右键/上下文菜单触发载荷 */
export interface RefTreeContextMenuPayload {
  entry: RefEntry;
  node: RefTreeVisibleNode;
  clientX: number;
  clientY: number;
}

/** 领先/落后/分叉差值展示摘要 */
export interface RefSyncDeltaView {
  ahead: number;
  behind: number;
  diverged: boolean;
  hasDelta: boolean;
  ariaLabel: string;
}

/** 引用树键盘导航裁决结果 */
export type RefTreeKeyAction =
  | { type: 'focus'; nodeId: string }
  | { type: 'expand'; nodeId: string }
  | { type: 'collapse'; nodeId: string }
  | { type: 'toggle'; nodeId: string }
  | {
      type: 'select';
      node: RefTreeVisibleNode;
      entry: RefEntry;
      intent: RefSelectionIntent;
    }
  | { type: 'context_menu'; node: RefTreeVisibleNode; entry: RefEntry }
  | { type: 'none' };

/** 构建展平可见引用树节点的输入参数 */
export interface BuildVisibleRefTreeInput {
  mode?: RefTreeMode;
  snapshot?: RefTreeSnapshot | null;
  entries?: readonly RefEntry[];
  collapsedIds?: ReadonlySet<string> | readonly string[];
  collapseTagPaths?: boolean;
  /** 是否处于分离头态（为 true 时禁止把任何本地或远端分支标为当前 HEAD） */
  isDetachedHead?: boolean;
}

/** RefTree.svelte 对外公开的 Svelte 5 $props() 接口 */
export interface RefTreeProps {
  /** 展示模式：local / remote / tags / all（默认 'local'） */
  mode?: RefTreeMode;
  /** 完整仓库引用树快照（提供分支、远端、标签、dirty 与 lastFetchTimestampMs） */
  snapshot?: RefTreeSnapshot | null;
  /** 可选直接传入的引用条目列表（传入时优先于 snapshot 内对应列表） */
  entries?: readonly RefEntry[];
  /** 当前仓库权威 HEAD 类型（用于严格识别分离头并防误标本地分支） */
  headKind?: HeadKind | null;
  /** 当前仓库权威 HEAD 提交 OID（供分离头提示展示） */
  headOid?: string | null;
  /** 工作区脏标记覆盖（省略时取 snapshot.dirty） */
  dirty?: boolean;
  /** 上次 Fetch 时间戳毫秒数覆盖（省略时取 snapshot.lastFetchTimestampMs） */
  lastFetchTimestampMs?: number | null;
  /** 当前时间戳覆盖（用于测试确定性相对时间文案） */
  nowMs?: number;
  /** 受控选中引用标识（支持 fullName、shortName 或节点 ID） */
  selectedRef?: string | null;
  /** 非受控模式默认选中引用标识 */
  defaultSelectedRef?: string | null;
  /** 初始折叠节点 ID 列表 */
  initialCollapsedIds?: readonly string[];
  /** 标签是否按 `/` 路径层级折叠（默认 true） */
  collapseTagPaths?: boolean;
  /** 是否展示顶部状态元信息条（上次 Fetch 时间与工作区脏状态；默认按是否存在快照/状态自动显示） */
  showMetaBar?: boolean;
  /** 是否在双击当前 HEAD 分支时抑制 Checkout 回调（默认 false） */
  disableHeadCheckout?: boolean;
  /** 树容器的无障碍标签 */
  ariaLabel?: string;
  /** 空列表提示文案 */
  emptyText?: string;
  /** data-testid 前缀（默认 'ref-tree'） */
  testIdPrefix?: string;
  /** 折叠或展开任意节点回调 */
  onToggleCollapse?: (nodeId: string, collapsed: boolean) => void;
  /** 统一引用选择意图回调（单击/Enter 为 BrowseHistory，双击为 Checkout） */
  onSelect?: (payload: RefTreeSelectPayload) => void;
  /** 仅历史浏览回调（单击或 Enter，intent 恒为 'BrowseHistory'） */
  onBrowseRef?: (payload: RefTreeSelectPayload) => void;
  /** 检出引用回调（双击触发，intent 恒为 'Checkout'） */
  onCheckoutRef?: (payload: RefTreeSelectPayload) => void;
  /** 右键菜单或键盘菜单键回调（仅引用叶子节点触发） */
  onContextMenu?: (payload: RefTreeContextMenuPayload) => void;
}
