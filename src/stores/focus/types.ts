// 焦点 Store 的公共类型、模型接口与默认常量

import type {
  ActionCategory,
  ActionDefinition,
  ActionDispatchResult,
  ActionRuntimeContext,
  FocusScope,
  TextInputPriority,
} from '$lib/actions';
import type {
  AllowedActions,
  HeadKind,
  RepoOperationKind,
} from '$lib/ipc';
import {
  CURRENT_DELIVERED_WAVES,
  type ActionsStore,
} from '$stores/actions.svelte';

export type KeyboardPlatform = 'macos' | 'windows';

/** 主工作台三栏循环焦点作用域顺序 */
export type PrimaryPaneScope = 'sidebar' | 'file_list' | 'diff_viewer';

/** Tower 经典三栏主循环序列：左栏 → 中栏文件列表 → 右栏 Diff */
export const PRIMARY_PANE_ORDER: readonly PrimaryPaneScope[] = [
  'sidebar',
  'file_list',
  'diff_viewer',
] as const;

/** 生产默认交付波次集合：直接复用冻结 actionsStore 的 CURRENT_DELIVERED_WAVES，严禁提前开放未交付波次 */
export const DEFAULT_FOCUS_DELIVERED_WAVES: ReadonlySet<string> = CURRENT_DELIVERED_WAVES;

/** 无仓库或空状态下的全禁用能力常量 */
export const EMPTY_ALLOWED_ACTIONS: Readonly<AllowedActions> = Object.freeze({
  hasStagedChanges: false,
  canCommit: false,
  canStage: false,
  canUnstage: false,
  canContinueOperation: false,
  canSkipOperation: false,
  canAbortOperation: false,
  canCreateBranchAtHead: false,
});

/** 可注册的三栏真实 DOM 聚焦目标接口（兼容真实 HTMLElement 与自定义聚焦代理） */
export interface FocusablePaneTarget {
  focus: (options?: FocusOptions) => void;
}

/** 侧边栏树容器最小 DOM 查询接口（兼容真实 HTMLDivElement 与无头测试桩） */
export interface SidebarTreeDomRoot {
  querySelector: (selector: string) => unknown;
  focus?: (options?: FocusOptions) => void;
}

/** 侧边栏严格五分区标识（对齐 docs/PROJECT_SPEC.md） */
export type SidebarSectionId =
  | 'workspace'
  | 'branches'
  | 'remotes'
  | 'tags'
  | 'submodules';

/** Tower 风格侧边栏严格五分区顺序 */
export const SIDEBAR_SECTION_ORDER: readonly SidebarSectionId[] = [
  'workspace',
  'branches',
  'remotes',
  'tags',
  'submodules',
] as const;

/** 侧边栏五分区标题映射 */
export const SIDEBAR_SECTION_TITLES: Readonly<Record<SidebarSectionId, string>> = {
  workspace: 'WORKSPACE',
  branches: 'BRANCHES',
  remotes: 'REMOTES',
  tags: 'TAGS',
  submodules: 'SUBMODULES',
};

/** 侧边栏节点类型 */
export type SidebarItemKind =
  | 'section'
  | 'workspace'
  | 'branch_folder'
  | 'branch'
  | 'remote'
  | 'remote_branch'
  | 'tag'
  | 'submodule'
  | 'placeholder';

/** 侧边栏当前选中项描述 */
export interface SidebarSelectionItem {
  id: string;
  section: SidebarSectionId;
  kind: SidebarItemKind;
  label: string;
  fullName: string;
  /** 仅真实 Git 引用节点（branch / remote / remote_branch / tag）提供显式复制文本，供独立复制动作消费 */
  copyText: string;
}

/** 侧边栏本地分支入参 */
export interface SidebarBranchInput {
  name: string;
  isHead?: boolean;
  ahead?: number;
  behind?: number;
}

/** 侧边栏远程仓库入参 */
export interface SidebarRemoteInput {
  name: string;
  url?: string;
  branches?: readonly string[];
}

/** 侧边栏标签入参 */
export interface SidebarTagInput {
  name: string;
  targetOid?: string;
  annotated?: boolean;
}

/** 侧边栏子模块入参 */
export interface SidebarSubmoduleInput {
  name: string;
  path?: string;
  headOid?: string | null;
  dirty?: boolean;
}

/** 分支层级树中的文件夹节点（按 `/` 自动聚合） */
export interface SidebarBranchFolderNode {
  kind: 'folder';
  id: string;
  name: string;
  path: string;
  depth: number;
  children: SidebarBranchTreeNode[];
  branchCount: number;
  /** 该文件夹子树中是否包含当前 HEAD 分支 */
  hasHead?: boolean;
}

/** 分支层级树中的叶子分支节点 */
export interface SidebarBranchLeafNode {
  kind: 'branch';
  id: string;
  name: string;
  fullName: string;
  depth: number;
  isHead: boolean;
  ahead: number;
  behind: number;
}

/** 分支层级树节点联合类型 */
export type SidebarBranchTreeNode = SidebarBranchFolderNode | SidebarBranchLeafNode;

/** 侧边栏扁平可见节点构建入参 */
export interface SidebarTreeInput {
  workingCopyChangeCount?: number;
  branches?: readonly SidebarBranchInput[];
  remotes?: readonly SidebarRemoteInput[];
  tags?: readonly SidebarTagInput[];
  submodules?: readonly SidebarSubmoduleInput[];
  collapsedIds?: ReadonlySet<string> | readonly string[];
  /** 显式测试注入的已交付波次（生产默认遵循 CURRENT_DELIVERED_WAVES） */
  deliveredWaves?: DeliveredWavesOption;
}

/** 展平后的单个可见侧边栏树节点 */
export interface SidebarVisibleNode {
  id: string;
  section: SidebarSectionId;
  kind: SidebarItemKind;
  label: string;
  fullName: string;
  copyText: string;
  depth: number;
  parentId: string | null;
  expandable: boolean;
  expanded: boolean;
  selectable: boolean;
  disabled: boolean;
  plannedWave?: string;
  badgeCount?: number;
  isHead?: boolean;
  /** 分支文件夹或分组子树中是否包含当前 HEAD 分支 */
  hasHead?: boolean;
  ahead?: number;
  behind?: number;
}

/** 侧边栏键盘导航意图裁决结果（严禁劫持 Cmd/Ctrl+C） */
export type SidebarKeyActionResult =
  | { type: 'focus'; nodeId: string }
  | { type: 'expand'; nodeId: string }
  | { type: 'collapse'; nodeId: string }
  | { type: 'toggle'; nodeId: string }
  | { type: 'select'; node: SidebarVisibleNode }
  | { type: 'none' };

/** 类 KeyboardEvent 结构，兼容浏览器原生事件与 Node 单测构造对象 */
export interface KeyboardEventLike {
  key: string;
  code?: string;
  metaKey?: boolean;
  ctrlKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  repeat?: boolean;
  defaultPrevented?: boolean;
  preventDefault?: () => void;
}

/** 快捷键裁决支持的输入类型 */
export type KeyboardInput = string | KeyboardEventLike;

/** 仓库快照逐动作流程能力上下文 */
export interface ActionCapabilityContext {
  allowedActions: AllowedActions;
  operationKind: RepoOperationKind;
  conflictCount: number;
  headKind?: HeadKind | null;
}

/** 动作上下文前置条件与逐动作能力不满足原因 */
export type ActionContextDisableReason =
  | 'busy'
  | 'no_repo'
  | 'no_selection'
  | 'no_staged_changes'
  | 'no_unstaged_changes'
  | 'no_active_operation'
  | 'no_upstream'
  | 'repo_conflict'
  | 'cannot_commit'
  | 'cannot_stage'
  | 'cannot_unstage'
  | 'cannot_continue_operation'
  | 'cannot_skip_operation'
  | 'cannot_abort_operation'
  | 'cannot_create_branch_at_head';

/** 菜单项禁用原因 */
export type MenuActionDisableReason =
  | 'not_implemented'
  | 'no_handler'
  | 'disabled_in_text_input'
  | 'scope_mismatch'
  | ActionContextDisableReason;

/** 键盘动作裁决状态 */
export type KeyboardResolutionOutcome =
  | 'execute'
  | 'native_text'
  | 'disabled_in_text_input'
  | 'scope_mismatch'
  | 'disabled'
  | 'not_implemented'
  | 'ignored_repeat'
  | 'ignored_default_prevented'
  | 'in_flight'
  | 'unmatched';

/** 键盘快捷键结构化裁决结果 */
export interface KeyboardActionResolution {
  outcome: KeyboardResolutionOutcome;
  shortcut: string;
  platform: KeyboardPlatform;
  action: ActionDefinition | null;
  actionId: string | null;
  priority: TextInputPriority | null;
  shouldPreventDefault: boolean;
  reason: string;
}

/** 波次过滤模式 */
export type DeliveredWavesOption =
  | ReadonlySet<string>
  | readonly string[]
  | 'all'
  | 'current_baseline';

/** 键盘裁决配置 */
export interface ResolveKeyboardActionOptions {
  platform?: KeyboardPlatform;
  deliveredWaves?: DeliveredWavesOption;
  capabilities?: ActionCapabilityContext;
  /** 允许在 working_copy 容器作用域下将中栏文件列表快捷键映射至 file_list */
  mapWorkingCopyToFileList?: boolean;
}

/** 严格对齐 edit.copy 作用域（text_input / diff_viewer / commit_list）的复制目标判定结果 */
export type CopyTarget =
  | {
      kind: 'text_selection';
      value: string;
      nativeFirst: true;
    }
  | {
      kind: 'diff_lines';
      value: string;
      items: readonly string[];
      nativeFirst: false;
    }
  | {
      kind: 'commit_details';
      value: string;
      nativeFirst: false;
    }
  | {
      kind: 'none';
      value: '';
      nativeFirst: false;
    };

/** 复制范围计算所需的最小状态快照 */
export interface CopyTargetStateInput {
  activeScope: FocusScope;
  isTextInputFocused: boolean;
  selectedText: string;
  selectedDiffLines: readonly string[];
  selectedCommitDetailsText: string;
}

/** 菜单可用性同步输出条目 */
export interface MenuActionAvailability {
  id: string;
  title: string;
  category: ActionCategory;
  enabled: boolean;
  /** 仅按运行时上下文、焦点作用域与逐动作能力计算的可用性（不含波次与处理器门禁） */
  contextEnabled: boolean;
  /** 严格委托 actionsStore.canExecute(action.id, ctx) 计算的权威基线可执行态 */
  baselineEnabled: boolean;
  /** actionsStore 中是否已注册真实处理器 */
  hasHandler: boolean;
  checked: boolean;
  checkable: boolean;
  macosMenuPath: readonly string[];
  windowsMenuPath: readonly string[];
  macosShortcut: string | null;
  windowsShortcut: string | null;
  implementedInWave: string;
  reason?: MenuActionDisableReason;
}

/** 菜单可用性计算选项 */
export interface MenuAvailabilityOptions {
  context?: Partial<ActionRuntimeContext>;
  capabilities?: ActionCapabilityContext;
  deliveredWaves?: DeliveredWavesOption;
  enforceFocusScope?: boolean;
}

/** 仓库级焦点上下文补丁字段 */
export interface RepoFocusFlags {
  hasRepo: boolean;
  hasStagedChanges: boolean;
  hasUnstagedChanges: boolean;
  hasActiveOperation: boolean;
  hasUpstream: boolean;
  isBusy: boolean;
  headKind?: HeadKind | null;
  operationKind?: RepoOperationKind;
  conflictCount?: number;
  allowedActions?: Partial<AllowedActions>;
}

/** 从 RepoSnapshot 同步时的附加选项 */
export interface SyncRepoSnapshotOptions {
  hasUpstream?: boolean;
  isBusy?: boolean;
  /** 同仓刷新时是否对已有文件选中做存在性校正（默认 true；跨仓切换始终强制清空） */
  pruneSelection?: boolean;
}

/** 正在执行中的动作互斥记录快照 */
export interface InFlightActionSnapshot {
  actionId: string;
  repoId: string | null;
  paths: readonly string[];
  generation: number;
}

/** 焦点 Store 键盘派发结果 */
export interface FocusKeyboardDispatchResult {
  resolution: KeyboardActionResolution;
  executed: boolean;
  handlerInvoked: boolean;
  dispatchResult?: ActionDispatchResult;
}

/** Store 内键盘裁决/派发调用选项 */
export interface StoreResolveKeyboardOptions extends ResolveKeyboardActionOptions {
  contextOverride?: Partial<ActionRuntimeContext>;
}

/** createFocusStore 配置项 */
export interface CreateFocusStoreOptions {
  actions?: ActionsStore;
  /** 仅用于测试显式注入未来波次；生产默认省略，严格遵循 actionsStore 的 CURRENT_DELIVERED_WAVES */
  deliveredWaves?: ReadonlySet<string> | readonly string[];
  initialScope?: FocusScope;
  platform?: KeyboardPlatform;
}

export interface InternalInFlightEntry extends InFlightActionSnapshot {
  token: symbol;
}
