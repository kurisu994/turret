// 侧边栏组件 Props 与分区展示模型类型（纯类型模块，不依赖组件）
import type { RefEntry, RefTreeSnapshot } from '$lib/ipc_m11';
import type {
  DeliveredWavesOption,
  FocusStore,
  KeyboardPlatform,
  SidebarBranchInput,
  SidebarRemoteInput,
  SidebarSelectionItem,
  SidebarSubmoduleInput,
  SidebarTagInput,
  SidebarVisibleNode,
} from '$stores/focus.svelte';
import type {
  BranchContextActionEvent,
  BranchSelectionEvent,
} from './branches-types';

/** 侧边栏单个分区渲染条目 */
export interface SidebarSectionEntry {
  sectionId: import('$stores/focus.svelte').SidebarSectionId;
  title: string;
  header: SidebarVisibleNode | undefined;
  items: SidebarVisibleNode[];
}

export interface SidebarProps {
  /** Working Copy 未提交变更数量，大于 0 时展示角标 */
  workingCopyChangeCount?: number;
  /** 本地分支列表（支持斜杠层级自动聚合成文件夹节点） */
  branches?: readonly SidebarBranchInput[];
  /** 远端列表（可包含远端分支子节点，内部自动规范化去重） */
  remotes?: readonly SidebarRemoteInput[];
  /** 标签列表 */
  tags?: readonly SidebarTagInput[];
  /** 子模块列表（计划波次 30B.4，未交付前以明确禁用占位呈现） */
  submodules?: readonly SidebarSubmoduleInput[];
  /** 完整仓库引用树快照（传入非 undefined 值时在 BRANCHES / REMOTES / TAGS 启用 Branches.svelte / RefTree.svelte，缺省兼容既有 10B.3 单测） */
  refTree?: RefTreeSnapshot | null;
  /** 受控引用树选中标识（支持 fullName 或 shortName，供 Branches / RefTree 高亮当前浏览引用） */
  selectedRef?: string | null;
  /** BRANCHES 区块工作区脏标记覆盖（省略时遵循 refTree.dirty） */
  branchesDirty?: boolean;
  /** BRANCHES 区块上次 Fetch 时间戳覆盖（省略时遵循 refTree.lastFetchTimestampMs） */
  branchesLastFetchTimestampMs?: number | null;
  /** 仓库当前是否忙碌（禁用分支右键写操作与双击 Checkout） */
  isBusy?: boolean;
  /** 统一禁用分支写操作开关 */
  branchesDisabled?: boolean;
  /** 是否在 BRANCHES 区块展示上次 Fetch 与工作区脏状态元信息（默认 true） */
  showBranchesStatusMeta?: boolean;
  /** 受控选中节点 ID；传入非 undefined 值（含 null）时始终由外部同步，省略时进入非受控模式 */
  selectedId?: string | null;
  /** 非受控模式下的初始默认选中节点 ID（默认 workspace:working_copy） */
  defaultSelectedId?: string | null;
  /** 初始折叠的分区或分支文件夹节点 ID 列表 */
  initialCollapsedIds?: readonly string[];
  /** 仅测试显式注入已交付波次（生产默认遵循 actionsStore 的 CURRENT_DELIVERED_WAVES） */
  deliveredWaves?: DeliveredWavesOption;
  /** 绑定的焦点 Store 实例（默认全局 focusStore） */
  focus?: FocusStore;
  /** 快捷键平台覆盖（默认按宿主自动检测） */
  platform?: KeyboardPlatform;
  /** 是否在侧边栏顶部展示 Bookmarks 视图切换入口（默认 false 以 100% 兼容既有 10B.3 单测） */
  showBookmarksEntry?: boolean;
  /** Bookmarks 视图当前是否处于激活态 */
  bookmarksSelected?: boolean;
  /** 单击或 Enter 选中可用侧边栏项回调 */
  onSelect?: (item: SidebarSelectionItem) => void;
  /** 单击顶部 Bookmarks 入口回调 */
  onSelectBookmarks?: () => void;
  /** 折叠或展开分区/文件夹/远端回调 */
  onToggleCollapse?: (nodeId: string, collapsed: boolean) => void;
  /** 单击/Enter 浏览引用历史回调（intent 恒为 BrowseHistory，绝不改 HEAD） */
  onBrowseRef?: (event: BranchSelectionEvent) => void;
  /** 双击或右键菜单「Checkout」检出引用回调（intent 恒为 Checkout） */
  onCheckoutRef?: (event: BranchSelectionEvent) => void;
  /** 分支右键菜单统一动作回调（全部 6 项均触发） */
  onBranchContextAction?: (event: BranchContextActionEvent) => void;
  /** 分支右键菜单：基于该远端分支创建本地跟踪分支 */
  onCreateTrackingBranch?: (entry: RefEntry) => void;
  /** 分支右键菜单：基于该分支新建分支（New Branch from…） */
  onNewBranchFrom?: (entry: RefEntry) => void;
  /** 分支右键菜单：重命名分支（Rename…） */
  onRenameBranch?: (entry: RefEntry) => void;
  /** 分支右键菜单：删除分支（Delete…） */
  onDeleteBranch?: (entry: RefEntry) => void;
  /** 分支右键菜单：合并到当前分支（Merge into current） */
  onMergeIntoCurrent?: (entry: RefEntry) => void;
  /** 分支右键菜单：将当前分支变基到该分支（Rebase current onto…） */
  onRebaseCurrentOnto?: (entry: RefEntry) => void;
}
