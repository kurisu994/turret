// 基于 Svelte 5 Runes 的三栏焦点链、真实 DOM 聚焦目标、统一动作裁决、复制范围判定、逐动作能力矩阵与侧边栏树导航辅助模块

import {
  ACTION_CATALOG,
  getActionById,
  normalizeShortcut,
  type ActionCategory,
  type ActionDefinition,
  type ActionDispatchResult,
  type ActionRuntimeContext,
  type FocusScope,
  type TextInputPriority,
} from '$lib/actions';
import type {
  AllowedActions,
  HeadKind,
  RepoOperationKind,
  RepoSnapshot,
} from '$lib/ipc';
import {
  CURRENT_DELIVERED_WAVES,
  actionsStore,
  evaluateActionEnablement,
  shouldInterceptShortcut,
  type ActionsStore,
  type LocalActionHandler,
} from '$stores/actions.svelte';

/** 快捷键判定平台 */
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

interface InternalInFlightEntry extends InFlightActionSnapshot {
  token: symbol;
}

const IGNORED_MODIFIER_KEYS: ReadonlySet<string> = new Set([
  'Meta',
  'Control',
  'Alt',
  'Shift',
  'CapsLock',
]);

/** 禁止按住连发（event.repeat === true）的非幂等写操作与开关动作集合 */
const NON_REPEATABLE_ACTION_IDS: ReadonlySet<string> = new Set([
  'working_copy.toggle_stage_selected',
  'working_copy.stage_all',
  'working_copy.unstage_all',
  'repo.commit',
  'repo.amend_toggle',
  'repo.stash_save',
  'repo.operation_continue',
  'repo.operation_skip',
  'repo.operation_abort',
  'composer.ai_generate',
  'edit.undo',
  'edit.redo',
  'branch.new',
  'branch.checkout',
  'tag.new',
  'remote.fetch',
  'remote.pull',
  'remote.push',
  'view.toggle_sidebar',
  'view.ignore_whitespace',
]);

/** 同仓写动作互斥集合：在途期间拒绝重复派发或并发交叠 */
const MUTUALLY_EXCLUSIVE_WRITE_ACTION_IDS: ReadonlySet<string> = new Set([
  'working_copy.toggle_stage_selected',
  'working_copy.stage_all',
  'working_copy.unstage_all',
  'repo.commit',
  'repo.stash_save',
  'repo.operation_continue',
  'repo.operation_skip',
  'repo.operation_abort',
]);

/** 允许独立“复制引用名”动作提取的真实 Git 引用节点类型 */
const EXPLICIT_COPYABLE_SIDEBAR_REF_KINDS: ReadonlySet<SidebarItemKind> = new Set([
  'branch',
  'remote',
  'remote_branch',
  'tag',
]);

/** 判断未知值是否具备可调用的 focus() 方法 */
export function isFocusableTarget(value: unknown): value is FocusablePaneTarget {
  if (value === null || typeof value !== 'object') {
    return false;
  }
  return typeof Reflect.get(value, 'focus') === 'function';
}

/** 将真实 DOM 焦点移动到侧边栏树内指定 data-node-id 对应的节点 */
export function focusSidebarTreeNode(
  root: SidebarTreeDomRoot | null,
  nodeId: string | null,
): boolean {
  if (!root || nodeId === null || nodeId.length === 0) {
    return false;
  }
  const escaped = nodeId.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
  const candidate = root.querySelector(`[data-node-id="${escaped}"]`);
  if (!isFocusableTarget(candidate)) {
    return false;
  }
  candidate.focus();
  return true;
}

/** 根据运行环境检测默认快捷键平台（Node/macOS 默认返回 macos） */
export function detectKeyboardPlatform(): KeyboardPlatform {
  if (typeof navigator === 'undefined') {
    return 'macos';
  }
  const source = `${navigator.platform ?? ''} ${navigator.userAgent ?? ''}`;
  return /Mac|iPhone|iPad|iPod/i.test(source) ? 'macos' : 'windows';
}

/** 将快捷键字符串或类 KeyboardEvent 对象归一化为与 ACTION_CATALOG 一致的表达式 */
export function formatKeyboardInputShortcut(
  input: KeyboardInput,
  platform: KeyboardPlatform,
): string | null {
  if (typeof input === 'string') {
    const normalized = normalizeShortcut(input);
    return normalized.length > 0 ? normalized : null;
  }

  if (!input.key && input.code !== 'Space') {
    return null;
  }

  if (IGNORED_MODIFIER_KEYS.has(input.key)) {
    return null;
  }

  const parts: string[] = [];
  if (platform === 'macos') {
    if (input.metaKey) {
      parts.push('Cmd');
    }
    if (input.ctrlKey) {
      parts.push('Ctrl');
    }
  } else {
    if (input.ctrlKey) {
      parts.push('Ctrl');
    }
    if (input.metaKey) {
      parts.push('Meta');
    }
  }

  if (input.altKey) {
    parts.push('Alt');
  }
  if (input.shiftKey) {
    parts.push('Shift');
  }

  let keyToken = input.key === ' ' || input.code === 'Space' ? 'Space' : input.key;
  // macOS 按住 Option(Alt) 时字符键会被映射成特殊符号，按物理键位 code 还原字母和数字
  if (input.altKey && input.code) {
    const keyMatch = /^Key([A-Z])$/.exec(input.code);
    const digitMatch = /^Digit([0-9])$/.exec(input.code);
    if (keyMatch) {
      keyToken = keyMatch[1];
    } else if (digitMatch) {
      keyToken = digitMatch[1];
    }
  }

  parts.push(keyToken);
  const normalized = normalizeShortcut(parts.join('+'));
  return normalized.length > 0 ? normalized : null;
}

/** 按后端快照 AllowedActions 与流程状态校验单个动作的逐项能力权限 */
export function evaluateActionCapability(
  actionId: string,
  capabilities: ActionCapabilityContext,
): { eligible: boolean; reason?: ActionContextDisableReason } {
  const { allowedActions, operationKind, conflictCount } = capabilities;

  switch (actionId) {
    case 'repo.commit':
      if (conflictCount > 0) {
        return { eligible: false, reason: 'repo_conflict' };
      }
      if (!allowedActions.canCommit) {
        return { eligible: false, reason: 'cannot_commit' };
      }
      return { eligible: true };

    case 'working_copy.stage_all':
      if (!allowedActions.canStage) {
        return { eligible: false, reason: 'cannot_stage' };
      }
      return { eligible: true };

    case 'working_copy.unstage_all':
      if (!allowedActions.canUnstage) {
        return { eligible: false, reason: 'cannot_unstage' };
      }
      return { eligible: true };

    case 'working_copy.toggle_stage_selected':
      if (!allowedActions.canStage && !allowedActions.canUnstage) {
        return { eligible: false, reason: 'cannot_stage' };
      }
      return { eligible: true };

    case 'repo.operation_continue':
      if (operationKind === 'None') {
        return { eligible: false, reason: 'no_active_operation' };
      }
      if (conflictCount > 0) {
        return { eligible: false, reason: 'repo_conflict' };
      }
      if (!allowedActions.canContinueOperation) {
        return { eligible: false, reason: 'cannot_continue_operation' };
      }
      return { eligible: true };

    case 'repo.operation_skip':
      if (operationKind === 'None') {
        return { eligible: false, reason: 'no_active_operation' };
      }
      // Git Merge 永不支持 Skip；同时严格遵循后端 canSkipOperation 字段
      if (operationKind === 'Merging' || !allowedActions.canSkipOperation) {
        return { eligible: false, reason: 'cannot_skip_operation' };
      }
      return { eligible: true };

    case 'repo.operation_abort':
      if (operationKind === 'None') {
        return { eligible: false, reason: 'no_active_operation' };
      }
      if (!allowedActions.canAbortOperation) {
        return { eligible: false, reason: 'cannot_abort_operation' };
      }
      return { eligible: true };

    case 'branch.new':
      if (!allowedActions.canCreateBranchAtHead) {
        return { eligible: false, reason: 'cannot_create_branch_at_head' };
      }
      return { eligible: true };

    default:
      return { eligible: true };
  }
}

/** 评估单个动作的纯上下文前提条件与后端逐动作能力（不涉及波次与焦点作用域） */
export function evaluateActionContextEligibility(
  action: ActionDefinition,
  ctx: ActionRuntimeContext,
  capabilities?: ActionCapabilityContext,
): { eligible: boolean; reason?: ActionContextDisableReason } {
  const rule = action.enabledWhen;
  if (rule.disabledDuringBusy && ctx.isBusy) {
    return { eligible: false, reason: 'busy' };
  }
  if (rule.requiresRepo && !ctx.hasRepo) {
    return { eligible: false, reason: 'no_repo' };
  }
  if (rule.requiresNonEmptySelection && !ctx.hasSelection) {
    return { eligible: false, reason: 'no_selection' };
  }
  if (rule.requiresStagedChanges && !ctx.hasStagedChanges) {
    return { eligible: false, reason: 'no_staged_changes' };
  }
  if (rule.requiresUnstagedChanges && !ctx.hasUnstagedChanges) {
    return { eligible: false, reason: 'no_unstaged_changes' };
  }
  if (rule.requiresActiveOperation && !ctx.hasActiveOperation) {
    return { eligible: false, reason: 'no_active_operation' };
  }
  if (rule.requiresUpstream && !ctx.hasUpstream) {
    return { eligible: false, reason: 'no_upstream' };
  }

  if (capabilities !== undefined && ctx.hasRepo) {
    const capResult = evaluateActionCapability(action.id, capabilities);
    if (!capResult.eligible) {
      return capResult;
    }
  }

  return { eligible: true };
}

function toWaveSet(
  option: DeliveredWavesOption | undefined,
  fallback: ReadonlySet<string>,
): ReadonlySet<string> | null {
  if (option === 'all') {
    return null;
  }
  if (option === 'current_baseline') {
    return CURRENT_DELIVERED_WAVES;
  }
  if (option === undefined) {
    return fallback;
  }
  return new Set<string>(option);
}

function resolveEffectiveScopeContext(
  action: ActionDefinition,
  ctx: ActionRuntimeContext,
  mapWorkingCopyToFileList: boolean,
): ActionRuntimeContext {
  if (
    mapWorkingCopyToFileList &&
    !ctx.isTextInputFocused &&
    ctx.focusScope === 'working_copy' &&
    action.focusScopes.includes('file_list')
  ) {
    return {
      ...ctx,
      focusScope: 'file_list',
    };
  }
  return ctx;
}

function matchesFocusScopeForMenu(
  action: ActionDefinition,
  ctx: ActionRuntimeContext,
): boolean {
  if (action.focusScopes.includes('global')) {
    return true;
  }
  if (action.focusScopes.includes(ctx.focusScope)) {
    return true;
  }
  if (ctx.isTextInputFocused && action.focusScopes.includes('text_input')) {
    return true;
  }
  return false;
}

/**
 * 对照 ACTION_CATALOG、shouldInterceptShortcut、逐动作能力与当前上下文裁决键盘按键：
 * - 已拦截事件（defaultPrevented === true）直接忽略；
 * - 文本输入态下 native_first（如 Cmd/Ctrl+Z、Cmd/Ctrl+C）严格让渡给原生文本编辑；
 * - disabled_in_text_input（如 Space、Stage All）在文本输入态下严禁触发；
 * - 非幂等写动作（如 Space 暂存切换）严格忽略按键连发（repeat === true）；
 * - 非输入态下校验焦点作用域、交付波次（默认 CURRENT_DELIVERED_WAVES）与逐动作能力。
 */
export function resolveKeyboardAction(
  input: KeyboardInput,
  ctx: ActionRuntimeContext,
  options: ResolveKeyboardActionOptions = {},
): KeyboardActionResolution {
  const platform = options.platform ?? detectKeyboardPlatform();
  const shortcut = formatKeyboardInputShortcut(input, platform);

  if (typeof input !== 'string' && input.defaultPrevented === true) {
    return {
      outcome: 'ignored_default_prevented',
      shortcut: shortcut ?? '',
      platform,
      action: null,
      actionId: null,
      priority: null,
      shouldPreventDefault: false,
      reason: 'event_already_default_prevented',
    };
  }

  if (!shortcut) {
    return {
      outcome: 'unmatched',
      shortcut: '',
      platform,
      action: null,
      actionId: null,
      priority: null,
      shouldPreventDefault: false,
      reason: 'ignored_or_empty_key',
    };
  }

  const matchedActions = ACTION_CATALOG.filter((action) => {
    const raw = platform === 'macos' ? action.macosShortcut : action.windowsShortcut;
    return raw !== null && normalizeShortcut(raw) === shortcut;
  });

  if (matchedActions.length === 0) {
    return {
      outcome: 'unmatched',
      shortcut,
      platform,
      action: null,
      actionId: null,
      priority: null,
      shouldPreventDefault: false,
      reason: 'no_matching_action',
    };
  }

  const mapWorkingCopyToFileList = options.mapWorkingCopyToFileList ?? false;
  const action =
    matchedActions.find((candidate) =>
      shouldInterceptShortcut(
        candidate,
        resolveEffectiveScopeContext(candidate, ctx, mapWorkingCopyToFileList),
      ),
    ) ?? matchedActions[0];

  const effectiveCtx = resolveEffectiveScopeContext(action, ctx, mapWorkingCopyToFileList);

  // 文本输入框聚焦时，先于波次与仓库状态裁决输入优先级，确保 Cmd/Ctrl+Z 绝不落入仓库撤销路径
  if (effectiveCtx.isTextInputFocused) {
    if (action.textInputPriority === 'native_first') {
      return {
        outcome: 'native_text',
        shortcut,
        platform,
        action,
        actionId: action.id,
        priority: action.textInputPriority,
        shouldPreventDefault: false,
        reason: 'yielded_to_native_text_input',
      };
    }

    if (action.textInputPriority === 'disabled_in_text_input') {
      return {
        outcome: 'disabled_in_text_input',
        shortcut,
        platform,
        action,
        actionId: action.id,
        priority: action.textInputPriority,
        shouldPreventDefault: false,
        reason: 'disabled_in_text_input',
      };
    }
  }

  // 非幂等写动作与切换动作严禁响应长按连发（event.repeat === true）
  if (
    typeof input !== 'string' &&
    input.repeat === true &&
    NON_REPEATABLE_ACTION_IDS.has(action.id)
  ) {
    return {
      outcome: 'ignored_repeat',
      shortcut,
      platform,
      action,
      actionId: action.id,
      priority: action.textInputPriority,
      shouldPreventDefault: false,
      reason: 'key_repeat_ignored',
    };
  }

  if (!shouldInterceptShortcut(action, effectiveCtx)) {
    return {
      outcome: 'scope_mismatch',
      shortcut,
      platform,
      action,
      actionId: action.id,
      priority: action.textInputPriority,
      shouldPreventDefault: false,
      reason: 'focus_scope_mismatch',
    };
  }

  const allowedWaves = toWaveSet(options.deliveredWaves, CURRENT_DELIVERED_WAVES);
  if (allowedWaves !== null && !allowedWaves.has(action.implementedInWave)) {
    return {
      outcome: 'not_implemented',
      shortcut,
      platform,
      action,
      actionId: action.id,
      priority: action.textInputPriority,
      shouldPreventDefault: false,
      reason: `not_implemented_in_wave:${action.implementedInWave}`,
    };
  }

  const eligibility = evaluateActionContextEligibility(
    action,
    effectiveCtx,
    options.capabilities,
  );
  if (!eligibility.eligible) {
    return {
      outcome: 'disabled',
      shortcut,
      platform,
      action,
      actionId: action.id,
      priority: action.textInputPriority,
      shouldPreventDefault: false,
      reason: eligibility.reason ?? 'disabled',
    };
  }

  return {
    outcome: 'execute',
    shortcut,
    platform,
    action,
    actionId: action.id,
    priority: action.textInputPriority,
    shouldPreventDefault: true,
    reason: 'ready',
  };
}

/**
 * 严格遵循冻结契约 src/lib/actions.ts 中 edit.copy 的作用域定义（text_input / diff_viewer / commit_list）判定复制目标。
 * 侧边栏（sidebar）与文件列表（file_list / working_copy）绝不越界劫持 edit.copy。
 */
export function resolveCopyTargetFromState(state: CopyTargetStateInput): CopyTarget {
  if (state.isTextInputFocused || state.activeScope === 'text_input') {
    return {
      kind: 'text_selection',
      value: state.selectedText,
      nativeFirst: true,
    };
  }

  if (state.activeScope === 'diff_viewer') {
    if (state.selectedDiffLines.length === 0) {
      return { kind: 'none', value: '', nativeFirst: false };
    }
    const items = [...state.selectedDiffLines];
    return {
      kind: 'diff_lines',
      value: items.join('\n'),
      items,
      nativeFirst: false,
    };
  }

  if (state.activeScope === 'commit_list') {
    if (state.selectedCommitDetailsText.length === 0) {
      return { kind: 'none', value: '', nativeFirst: false };
    }
    return {
      kind: 'commit_details',
      value: state.selectedCommitDetailsText,
      nativeFirst: false,
    };
  }

  return { kind: 'none', value: '', nativeFirst: false };
}

/** 独立的文件路径复制辅助函数（用于右键菜单“复制路径”等明确动作，不劫持 edit.copy 也不变更选中态） */
export function resolveExplicitFilePathsCopy(paths: readonly string[]): string | null {
  const normalized = paths.map((p) => p.trim()).filter((p) => p.length > 0);
  return normalized.length > 0 ? normalized.join('\n') : null;
}

/** 独立的侧边栏 Git 引用名复制辅助函数（仅接受真实引用项，拒绝 Working Copy / 分区 / 文件夹 / 占位项，不变更选中态） */
export function resolveExplicitSidebarRefCopy(
  item: SidebarSelectionItem | null,
): string | null {
  if (item === null || !EXPLICIT_COPYABLE_SIDEBAR_REF_KINDS.has(item.kind)) {
    return null;
  }
  const value = item.copyText.trim();
  return value.length > 0 ? value : null;
}

/** 规范化远端分支引用名称，统一去除重复的 `refs/remotes/<remote>/` 或 `<remote>/` 前缀以消除重复键冲突 */
export function normalizeRemoteBranchRef(
  remoteName: string,
  rawBranch: string,
): { displayLabel: string; fullRef: string } | null {
  const trimmedRemote = remoteName.trim();
  const trimmedBranch = rawBranch.trim();
  if (trimmedRemote.length === 0 || trimmedBranch.length === 0) {
    return null;
  }

  const fullRefsPrefix = `refs/remotes/${trimmedRemote}/`;
  const shortRemotePrefix = `${trimmedRemote}/`;

  let relativeBranch = trimmedBranch;
  if (relativeBranch.startsWith(fullRefsPrefix)) {
    relativeBranch = relativeBranch.slice(fullRefsPrefix.length);
  } else if (relativeBranch.startsWith(shortRemotePrefix)) {
    relativeBranch = relativeBranch.slice(shortRemotePrefix.length);
  }

  const normalizedSegments = relativeBranch
    .split('/')
    .map((seg) => seg.trim())
    .filter((seg) => seg.length > 0);
  if (normalizedSegments.length === 0) {
    return null;
  }

  const displayLabel = normalizedSegments.join('/');
  return {
    displayLabel,
    fullRef: `${trimmedRemote}/${displayLabel}`,
  };
}

interface InternalBranchBuilderNode {
  folders: Map<string, InternalBranchBuilderNode>;
  leaves: Map<string, SidebarBranchInput>;
  path: string;
  name: string;
}

function compareNamesDeterministically(a: string, b: string): number {
  const lowerA = a.toLowerCase();
  const lowerB = b.toLowerCase();
  if (lowerA < lowerB) {
    return -1;
  }
  if (lowerA > lowerB) {
    return 1;
  }
  if (a < b) {
    return -1;
  }
  if (a > b) {
    return 1;
  }
  return 0;
}

/**
 * 将扁平本地分支列表按 `/` 分隔符聚合成可折叠的层级文件夹树。
 * 同层按叶子分支在前、文件夹在后，且各自按名称确定性排序。
 */
export function buildBranchTree(
  branches: readonly SidebarBranchInput[],
): SidebarBranchTreeNode[] {
  const root: InternalBranchBuilderNode = {
    folders: new Map(),
    leaves: new Map(),
    path: '',
    name: '',
  };

  for (const branch of branches) {
    const trimmed = branch.name.trim();
    if (trimmed.length === 0) {
      continue;
    }

    const segments = trimmed.split('/').filter((segment) => segment.length > 0);
    if (segments.length === 0) {
      continue;
    }

    const normalizedFullName = segments.join('/');
    let current = root;
    for (let i = 0; i < segments.length - 1; i += 1) {
      const seg = segments[i];
      const nextPath = current.path.length > 0 ? `${current.path}/${seg}` : seg;
      let folder = current.folders.get(seg);
      if (!folder) {
        folder = {
          folders: new Map(),
          leaves: new Map(),
          path: nextPath,
          name: seg,
        };
        current.folders.set(seg, folder);
      }
      current = folder;
    }

    const existing = current.leaves.get(normalizedFullName);
    current.leaves.set(normalizedFullName, {
      name: normalizedFullName,
      isHead: Boolean(existing?.isHead || branch.isHead),
      ahead: Math.max(existing?.ahead ?? 0, Math.max(0, branch.ahead ?? 0)),
      behind: Math.max(existing?.behind ?? 0, Math.max(0, branch.behind ?? 0)),
    });
  }

  function finalize(
    node: InternalBranchBuilderNode,
    depth: number,
  ): { items: SidebarBranchTreeNode[]; count: number } {
    const leafItems: SidebarBranchLeafNode[] = [...node.leaves.values()]
      .sort((left, right) => {
        const leftSeg = left.name.split('/').at(-1) ?? left.name;
        const rightSeg = right.name.split('/').at(-1) ?? right.name;
        return compareNamesDeterministically(leftSeg, rightSeg);
      })
      .map((branch) => {
        const leafSeg = branch.name.split('/').at(-1) ?? branch.name;
        return {
          kind: 'branch',
          id: `branch:${branch.name}`,
          name: leafSeg,
          fullName: branch.name,
          depth,
          isHead: Boolean(branch.isHead),
          ahead: Math.max(0, branch.ahead ?? 0),
          behind: Math.max(0, branch.behind ?? 0),
        };
      });

    const folderEntries = [...node.folders.values()].sort((left, right) =>
      compareNamesDeterministically(left.name, right.name),
    );

    const folderItems: SidebarBranchFolderNode[] = [];
    let nestedCount = 0;

    for (const folder of folderEntries) {
      const childResult = finalize(folder, depth + 1);
      nestedCount += childResult.count;
      folderItems.push({
        kind: 'folder',
        id: `branch-folder:${folder.path}`,
        name: folder.name,
        path: folder.path,
        depth,
        children: childResult.items,
        branchCount: childResult.count,
      });
    }

    return {
      items: [...leafItems, ...folderItems],
      count: leafItems.length + nestedCount,
    };
  }

  return finalize(root, 0).items;
}

/**
 * 按 Tower 严格五分区顺序（WORKSPACE → BRANCHES → REMOTES → TAGS → SUBMODULES）与折叠状态展平全部可见侧边栏节点。
 * - WORKSPACE 固定包含 Working Copy、History（11B.2 未交付前禁用）、Stashes（12B.4 未交付前禁用）；
 * - SUBMODULES（30B.4）在未交付前以明确禁用占位呈现；
 * - 所有远端分支、标签、子模块均经规范化与去重，确保全树节点 ID 全局唯一。
 */
export function flattenVisibleSidebarNodes(input: SidebarTreeInput): SidebarVisibleNode[] {
  const collapsed = new Set<string>(input.collapsedIds ?? []);
  const allowedWaves = toWaveSet(input.deliveredWaves, CURRENT_DELIVERED_WAVES);
  const isWaveDelivered = (wave: string): boolean =>
    allowedWaves === null || allowedWaves.has(wave);

  const historyDelivered = isWaveDelivered('11B.2');
  const stashesDelivered = isWaveDelivered('12B.4');
  const submodulesDelivered = isWaveDelivered('30B.4');

  const workingCopyCount = Math.max(0, input.workingCopyChangeCount ?? 0);
  const branches = input.branches ?? [];
  const remotes = input.remotes ?? [];
  const tags = input.tags ?? [];
  const submodules = input.submodules ?? [];

  const nodes: SidebarVisibleNode[] = [];
  const seenIds = new Set<string>();

  const pushUniqueNode = (node: SidebarVisibleNode): void => {
    if (seenIds.has(node.id)) {
      return;
    }
    seenIds.add(node.id);
    nodes.push(node);
  };

  // 1. WORKSPACE（严格包含 Working Copy / History / Stashes 三项）
  const workspaceSectionId = 'section:workspace';
  const workspaceExpanded = !collapsed.has(workspaceSectionId);
  pushUniqueNode({
    id: workspaceSectionId,
    section: 'workspace',
    kind: 'section',
    label: SIDEBAR_SECTION_TITLES.workspace,
    fullName: SIDEBAR_SECTION_TITLES.workspace,
    copyText: '',
    depth: 0,
    parentId: null,
    expandable: true,
    expanded: workspaceExpanded,
    selectable: false,
    disabled: false,
  });

  if (workspaceExpanded) {
    pushUniqueNode({
      id: 'workspace:working_copy',
      section: 'workspace',
      kind: 'workspace',
      label: 'Working Copy',
      fullName: 'Working Copy',
      copyText: '',
      depth: 0,
      parentId: workspaceSectionId,
      expandable: false,
      expanded: false,
      selectable: true,
      disabled: false,
      plannedWave: '10P',
      badgeCount: workingCopyCount,
    });
    pushUniqueNode({
      id: 'workspace:history',
      section: 'workspace',
      kind: 'workspace',
      label: 'History',
      fullName: 'History',
      copyText: '',
      depth: 0,
      parentId: workspaceSectionId,
      expandable: false,
      expanded: false,
      selectable: historyDelivered,
      disabled: !historyDelivered,
      plannedWave: '11B.2',
    });
    pushUniqueNode({
      id: 'workspace:stashes',
      section: 'workspace',
      kind: 'workspace',
      label: 'Stashes',
      fullName: 'Stashes',
      copyText: '',
      depth: 0,
      parentId: workspaceSectionId,
      expandable: false,
      expanded: false,
      selectable: stashesDelivered,
      disabled: !stashesDelivered,
      plannedWave: '12B.4',
    });
  }

  // 2. BRANCHES
  const branchTree = buildBranchTree(branches);
  const countBranchLeaves = (items: readonly SidebarBranchTreeNode[]): number =>
    items.reduce(
      (sum, item) => sum + (item.kind === 'branch' ? 1 : item.branchCount),
      0,
    );
  const totalBranchCount = countBranchLeaves(branchTree);

  const branchesSectionId = 'section:branches';
  const branchesExpanded = !collapsed.has(branchesSectionId);
  pushUniqueNode({
    id: branchesSectionId,
    section: 'branches',
    kind: 'section',
    label: SIDEBAR_SECTION_TITLES.branches,
    fullName: SIDEBAR_SECTION_TITLES.branches,
    copyText: '',
    depth: 0,
    parentId: null,
    expandable: true,
    expanded: branchesExpanded,
    selectable: false,
    disabled: false,
    badgeCount: totalBranchCount,
  });

  if (branchesExpanded) {
    const appendBranchNodes = (
      treeNodes: readonly SidebarBranchTreeNode[],
      parentId: string,
    ): void => {
      for (const treeNode of treeNodes) {
        if (treeNode.kind === 'folder') {
          const folderExpanded = !collapsed.has(treeNode.id);
          pushUniqueNode({
            id: treeNode.id,
            section: 'branches',
            kind: 'branch_folder',
            label: treeNode.name,
            fullName: treeNode.path,
            copyText: '',
            depth: treeNode.depth,
            parentId,
            expandable: true,
            expanded: folderExpanded,
            selectable: false,
            disabled: false,
            badgeCount: treeNode.branchCount,
          });
          if (folderExpanded) {
            appendBranchNodes(treeNode.children, treeNode.id);
          }
        } else {
          pushUniqueNode({
            id: treeNode.id,
            section: 'branches',
            kind: 'branch',
            label: treeNode.name,
            fullName: treeNode.fullName,
            copyText: treeNode.fullName,
            depth: treeNode.depth,
            parentId,
            expandable: false,
            expanded: false,
            selectable: true,
            disabled: false,
            isHead: treeNode.isHead,
            ahead: treeNode.ahead,
            behind: treeNode.behind,
          });
        }
      }
    };
    appendBranchNodes(branchTree, branchesSectionId);
  }

  // 3. REMOTES（按远端名合并去重，远端分支按规范化引用去重以防键冲突）
  const mergedRemotes = new Map<string, string[]>();
  for (const remote of remotes) {
    const remoteName = remote.name.trim();
    if (remoteName.length === 0) {
      continue;
    }
    const existing = mergedRemotes.get(remoteName) ?? [];
    if (remote.branches) {
      existing.push(...remote.branches);
    }
    mergedRemotes.set(remoteName, existing);
  }
  const sortedRemoteNames = [...mergedRemotes.keys()].sort(compareNamesDeterministically);

  const remotesSectionId = 'section:remotes';
  const remotesExpanded = !collapsed.has(remotesSectionId);
  pushUniqueNode({
    id: remotesSectionId,
    section: 'remotes',
    kind: 'section',
    label: SIDEBAR_SECTION_TITLES.remotes,
    fullName: SIDEBAR_SECTION_TITLES.remotes,
    copyText: '',
    depth: 0,
    parentId: null,
    expandable: true,
    expanded: remotesExpanded,
    selectable: false,
    disabled: false,
    badgeCount: sortedRemoteNames.length,
  });

  if (remotesExpanded) {
    for (const remoteName of sortedRemoteNames) {
      const remoteId = `remote:${remoteName}`;
      const rawBranches = mergedRemotes.get(remoteName) ?? [];
      const dedupedBranches = new Map<string, { displayLabel: string; fullRef: string }>();

      for (const rawBranch of rawBranches) {
        const normalized = normalizeRemoteBranchRef(remoteName, rawBranch);
        if (!normalized) {
          continue;
        }
        if (!dedupedBranches.has(normalized.fullRef)) {
          dedupedBranches.set(normalized.fullRef, normalized);
        }
      }

      const sortedRemoteBranches = [...dedupedBranches.values()].sort((left, right) =>
        compareNamesDeterministically(left.displayLabel, right.displayLabel),
      );
      const hasChildren = sortedRemoteBranches.length > 0;
      const remoteExpanded = hasChildren && !collapsed.has(remoteId);

      pushUniqueNode({
        id: remoteId,
        section: 'remotes',
        kind: 'remote',
        label: remoteName,
        fullName: remoteName,
        copyText: remoteName,
        depth: 0,
        parentId: remotesSectionId,
        expandable: hasChildren,
        expanded: remoteExpanded,
        selectable: true,
        disabled: false,
        badgeCount: hasChildren ? sortedRemoteBranches.length : undefined,
      });

      if (remoteExpanded) {
        for (const branchInfo of sortedRemoteBranches) {
          const baseId = `remote-branch:${branchInfo.fullRef}`;
          const nodeId = seenIds.has(baseId)
            ? `remote-branch:${remoteName}::${branchInfo.displayLabel}`
            : baseId;
          pushUniqueNode({
            id: nodeId,
            section: 'remotes',
            kind: 'remote_branch',
            label: branchInfo.displayLabel,
            fullName: branchInfo.fullRef,
            copyText: branchInfo.fullRef,
            depth: 1,
            parentId: remoteId,
            expandable: false,
            expanded: false,
            selectable: true,
            disabled: false,
          });
        }
      }
    }
  }

  // 4. TAGS（去重后按名称排序）
  const dedupedTagNames = new Set<string>();
  for (const tag of tags) {
    const tagName = tag.name.trim();
    if (tagName.length > 0) {
      dedupedTagNames.add(tagName);
    }
  }
  const sortedTagNames = [...dedupedTagNames].sort(compareNamesDeterministically);

  const tagsSectionId = 'section:tags';
  const tagsExpanded = !collapsed.has(tagsSectionId);
  pushUniqueNode({
    id: tagsSectionId,
    section: 'tags',
    kind: 'section',
    label: SIDEBAR_SECTION_TITLES.tags,
    fullName: SIDEBAR_SECTION_TITLES.tags,
    copyText: '',
    depth: 0,
    parentId: null,
    expandable: true,
    expanded: tagsExpanded,
    selectable: false,
    disabled: false,
    badgeCount: sortedTagNames.length,
  });

  if (tagsExpanded) {
    for (const tagName of sortedTagNames) {
      pushUniqueNode({
        id: `tag:${tagName}`,
        section: 'tags',
        kind: 'tag',
        label: tagName,
        fullName: tagName,
        copyText: tagName,
        depth: 0,
        parentId: tagsSectionId,
        expandable: false,
        expanded: false,
        selectable: true,
        disabled: false,
      });
    }
  }

  // 5. SUBMODULES（按规格 40 行完整保留；30B.4 未交付前以明确禁用占位呈现且不可选中）
  const dedupedSubmodules = new Map<string, { name: string; path: string }>();
  for (const sub of submodules) {
    const name = sub.name.trim();
    const subPath = (sub.path ?? sub.name).trim();
    const key = subPath.length > 0 ? subPath : name;
    if (key.length === 0) {
      continue;
    }
    if (!dedupedSubmodules.has(key)) {
      dedupedSubmodules.set(key, {
        name: name.length > 0 ? name : key,
        path: subPath.length > 0 ? subPath : key,
      });
    }
  }
  const sortedSubmodules = [...dedupedSubmodules.entries()].sort((left, right) =>
    compareNamesDeterministically(left[1].name, right[1].name),
  );

  const submodulesSectionId = 'section:submodules';
  const submodulesExpanded = !collapsed.has(submodulesSectionId);
  pushUniqueNode({
    id: submodulesSectionId,
    section: 'submodules',
    kind: 'section',
    label: SIDEBAR_SECTION_TITLES.submodules,
    fullName: SIDEBAR_SECTION_TITLES.submodules,
    copyText: '',
    depth: 0,
    parentId: null,
    expandable: true,
    expanded: submodulesExpanded,
    selectable: false,
    disabled: false,
    plannedWave: '30B.4',
    badgeCount: sortedSubmodules.length,
  });

  if (submodulesExpanded) {
    if (sortedSubmodules.length > 0) {
      for (const [key, sub] of sortedSubmodules) {
        pushUniqueNode({
          id: `submodule:${key}`,
          section: 'submodules',
          kind: 'submodule',
          label: sub.name,
          fullName: sub.path,
          copyText: '',
          depth: 0,
          parentId: submodulesSectionId,
          expandable: false,
          expanded: false,
          selectable: submodulesDelivered,
          disabled: !submodulesDelivered,
          plannedWave: '30B.4',
        });
      }
    } else if (!submodulesDelivered) {
      pushUniqueNode({
        id: 'submodules:placeholder',
        section: 'submodules',
        kind: 'placeholder',
        label: 'No submodules',
        fullName: 'Submodules (Planned: 30B.4)',
        copyText: '',
        depth: 0,
        parentId: submodulesSectionId,
        expandable: false,
        expanded: false,
        selectable: false,
        disabled: true,
        plannedWave: '30B.4',
      });
    }
  }

  return nodes;
}

/** 结合受控/非受控选择规则与禁用项守卫，计算侧边栏当前有效选中节点 ID */
export function resolveEffectiveSelectedId(params: {
  controlledSelectedId: string | null | undefined;
  uncontrolledSelectedId: string | null;
  visibleNodes: readonly SidebarVisibleNode[];
}): string | null {
  const candidate =
    params.controlledSelectedId !== undefined
      ? params.controlledSelectedId
      : params.uncontrolledSelectedId;

  if (candidate === null) {
    return null;
  }

  const matched = params.visibleNodes.find((node) => node.id === candidate);
  if (!matched || matched.disabled || !matched.selectable) {
    return null;
  }
  return matched.id;
}

/** 计算侧边栏可见节点列表中的下一个可聚焦节点 ID（自动跳过 disabled 占位项） */
export function getNextFocusableNodeId(
  nodes: readonly SidebarVisibleNode[],
  currentId: string | null,
  direction: 'next' | 'prev' | 'first' | 'last',
): string | null {
  const focusable = nodes.filter((node) => !node.disabled);
  if (focusable.length === 0) {
    return null;
  }

  if (direction === 'first') {
    return focusable[0].id;
  }
  if (direction === 'last') {
    return focusable[focusable.length - 1].id;
  }

  const currentIndex =
    currentId === null ? -1 : focusable.findIndex((node) => node.id === currentId);

  if (currentIndex === -1) {
    return direction === 'next' ? focusable[0].id : focusable[focusable.length - 1].id;
  }

  if (direction === 'next') {
    return focusable[Math.min(focusable.length - 1, currentIndex + 1)].id;
  }

  return focusable[Math.max(0, currentIndex - 1)].id;
}

/** 将可见侧边栏节点转换为标准选中项结构 */
export function toSidebarSelectionItem(node: SidebarVisibleNode): SidebarSelectionItem {
  return {
    id: node.id,
    section: node.section,
    kind: node.kind,
    label: node.label,
    fullName: node.fullName,
    copyText: node.copyText,
  };
}

/**
 * 裁决侧边栏树内的键盘操作（方向键移动/展开收起、Enter 确认选中或折叠）。
 * 严禁在侧边栏拦截 Cmd/Ctrl+C（遵守 edit.copy 冻结作用域）或允许选中未交付的禁用项。
 */
export function resolveSidebarKeyAction(
  nodes: readonly SidebarVisibleNode[],
  currentId: string | null,
  event: KeyboardEventLike,
  _platform: KeyboardPlatform = detectKeyboardPlatform(),
): SidebarKeyActionResult {
  if (nodes.length === 0 || event.defaultPrevented === true) {
    return { type: 'none' };
  }

  // 带修饰键的组合快捷键（含 Cmd/Ctrl+C 等）绝不在侧边栏越界拦截
  if (event.metaKey || event.ctrlKey || event.altKey) {
    return { type: 'none' };
  }

  const focusable = nodes.filter((node) => !node.disabled);
  if (focusable.length === 0) {
    return { type: 'none' };
  }

  const currentNode =
    (currentId !== null ? nodes.find((node) => node.id === currentId) : undefined) ??
    focusable[0];

  switch (event.key) {
    case 'ArrowDown': {
      const nextId = getNextFocusableNodeId(nodes, currentNode.id, 'next');
      return nextId ? { type: 'focus', nodeId: nextId } : { type: 'none' };
    }
    case 'ArrowUp': {
      const prevId = getNextFocusableNodeId(nodes, currentNode.id, 'prev');
      return prevId ? { type: 'focus', nodeId: prevId } : { type: 'none' };
    }
    case 'Home': {
      const firstId = getNextFocusableNodeId(nodes, currentNode.id, 'first');
      return firstId ? { type: 'focus', nodeId: firstId } : { type: 'none' };
    }
    case 'End': {
      const lastId = getNextFocusableNodeId(nodes, currentNode.id, 'last');
      return lastId ? { type: 'focus', nodeId: lastId } : { type: 'none' };
    }
    case 'ArrowRight': {
      if (currentNode.disabled) {
        return { type: 'none' };
      }
      if (currentNode.expandable && !currentNode.expanded) {
        return { type: 'expand', nodeId: currentNode.id };
      }
      if (currentNode.expandable && currentNode.expanded) {
        const firstChild = nodes.find(
          (node) => node.parentId === currentNode.id && !node.disabled,
        );
        return firstChild ? { type: 'focus', nodeId: firstChild.id } : { type: 'none' };
      }
      return { type: 'none' };
    }
    case 'ArrowLeft': {
      if (!currentNode.disabled && currentNode.expandable && currentNode.expanded) {
        return { type: 'collapse', nodeId: currentNode.id };
      }
      if (currentNode.parentId !== null) {
        const parentNode = nodes.find(
          (node) => node.id === currentNode.parentId && !node.disabled,
        );
        return parentNode ? { type: 'focus', nodeId: parentNode.id } : { type: 'none' };
      }
      return { type: 'none' };
    }
    case 'Enter': {
      if (currentNode.disabled) {
        return { type: 'none' };
      }
      if (currentNode.kind === 'section' || currentNode.kind === 'branch_folder') {
        return { type: 'toggle', nodeId: currentNode.id };
      }
      if (currentNode.selectable) {
        return { type: 'select', node: currentNode };
      }
      return { type: 'none' };
    }
    default:
      return { type: 'none' };
  }
}

function mapScopeToPaneIndex(
  scope: FocusScope,
  lastNonInputScope: FocusScope,
): number {
  const effective = scope === 'text_input' ? lastNonInputScope : scope;
  if (effective === 'sidebar') {
    return 0;
  }
  if (
    effective === 'file_list' ||
    effective === 'working_copy' ||
    effective === 'composer' ||
    effective === 'commit_list' ||
    effective === 'stash_list'
  ) {
    return 1;
  }
  if (effective === 'diff_viewer') {
    return 2;
  }
  return -1;
}

function isPrimaryPaneScope(scope: FocusScope): scope is PrimaryPaneScope {
  return scope === 'sidebar' || scope === 'file_list' || scope === 'diff_viewer';
}

/** 创建响应式三栏焦点管理、真实 DOM 焦点联动、统一动作派发与跨仓隔离 Store */
export function createFocusStore(options: CreateFocusStoreOptions = {}) {
  const linkedActions = options.actions ?? actionsStore;
  const initialScope: FocusScope = options.initialScope ?? 'working_copy';
  const initialIsTextInput = initialScope === 'text_input';
  const initialLastNonInputScope: FocusScope = initialIsTextInput
    ? 'working_copy'
    : initialScope;
  const defaultPlatform = options.platform;
  const hasExplicitStoreWaves = options.deliveredWaves !== undefined;
  const storeDeliveredWaves: ReadonlySet<string> = hasExplicitStoreWaves
    ? new Set<string>(options.deliveredWaves)
    : CURRENT_DELIVERED_WAVES;

  let activeScope = $state<FocusScope>(initialScope);
  let lastNonInputScope = $state<FocusScope>(initialLastNonInputScope);
  let isTextInputFocused = $state<boolean>(initialIsTextInput);

  let activeRepoId = $state<string | null>(null);
  let selectionGeneration = $state<number>(1);

  let selectedSidebarItem = $state<SidebarSelectionItem | null>(null);
  let selectedFilePaths = $state<readonly string[]>([]);
  let selectedDiffLines = $state<readonly string[]>([]);
  let selectedCommitDetailsText = $state<string>('');
  let selectedText = $state<string>('');

  let hasRepo = $state<boolean>(false);
  let headKind = $state<HeadKind | null>(null);
  let operationKind = $state<RepoOperationKind>('None');
  let operationStep = $state<number | null>(null);
  let operationTotal = $state<number | null>(null);
  let conflictCount = $state<number>(0);
  let allowedActions = $state<AllowedActions>({ ...EMPTY_ALLOWED_ACTIONS });
  let hasUpstream = $state<boolean>(false);
  let isBusy = $state<boolean>(false);

  let lastKeyboardResolution = $state<KeyboardActionResolution | null>(null);
  let inFlightEntries = $state.raw<readonly InternalInFlightEntry[]>([]);

  const paneTargets = new Map<PrimaryPaneScope, FocusablePaneTarget>();

  // 初始焦点立即同步到关联的 actionsStore（使用非响应式初始常量避免 state_referenced_locally 告警）
  linkedActions.setFocusState(initialScope, initialIsTextInput);

  const hasStagedChanges = $derived<boolean>(
    hasRepo && allowedActions.hasStagedChanges,
  );
  const hasUnstagedChanges = $derived<boolean>(hasRepo && allowedActions.canStage);
  const hasActiveOperation = $derived<boolean>(hasRepo && operationKind !== 'None');

  const hasSelection = $derived.by<boolean>(() => {
    if (isTextInputFocused) {
      return selectedText.length > 0;
    }
    if (activeScope === 'file_list' || activeScope === 'working_copy') {
      return selectedFilePaths.length > 0;
    }
    if (activeScope === 'diff_viewer') {
      return selectedDiffLines.length > 0;
    }
    if (activeScope === 'commit_list') {
      return selectedCommitDetailsText.length > 0;
    }
    if (activeScope === 'sidebar') {
      return selectedSidebarItem !== null;
    }
    return (
      selectedFilePaths.length > 0 ||
      selectedDiffLines.length > 0 ||
      selectedCommitDetailsText.length > 0 ||
      selectedSidebarItem !== null
    );
  });

  const activePane = $derived.by<PrimaryPaneScope>(() => {
    const index = mapScopeToPaneIndex(activeScope, lastNonInputScope);
    return index >= 0 ? PRIMARY_PANE_ORDER[index] : 'file_list';
  });

  const actionContext = $derived<ActionRuntimeContext>({
    focusScope: activeScope,
    isTextInputFocused,
    hasRepo,
    hasSelection,
    hasStagedChanges,
    hasUnstagedChanges,
    hasActiveOperation,
    hasUpstream,
    isBusy,
  });

  const actionCapabilities = $derived<ActionCapabilityContext>({
    allowedActions,
    operationKind,
    conflictCount,
    headKind,
  });

  const copyTarget = $derived<CopyTarget>(
    resolveCopyTargetFromState({
      activeScope,
      isTextInputFocused,
      selectedText,
      selectedDiffLines,
      selectedCommitDetailsText,
    }),
  );

  const inFlightActions = $derived<readonly InFlightActionSnapshot[]>(
    inFlightEntries.map((entry) => ({
      actionId: entry.actionId,
      repoId: entry.repoId,
      paths: entry.paths,
      generation: entry.generation,
    })),
  );

  function syncLinkedActionsFocus(): void {
    linkedActions.setFocusState(activeScope, isTextInputFocused);
  }

  function clearRepoSelectionsAndInFlight(): void {
    selectedSidebarItem = null;
    selectedFilePaths = [];
    selectedDiffLines = [];
    selectedCommitDetailsText = '';
    selectedText = '';
    inFlightEntries = [];
  }

  /** 注册三栏真实 DOM 聚焦目标，返回幂等注销函数 */
  function registerPaneTarget(
    pane: PrimaryPaneScope,
    target: FocusablePaneTarget,
  ): () => void {
    paneTargets.set(pane, target);
    return () => {
      if (paneTargets.get(pane) === target) {
        paneTargets.delete(pane);
      }
    };
  }

  /** 注销指定主栏位的真实 DOM 聚焦目标 */
  function unregisterPaneTarget(
    pane: PrimaryPaneScope,
    target?: FocusablePaneTarget,
  ): void {
    if (target === undefined || paneTargets.get(pane) === target) {
      paneTargets.delete(pane);
    }
  }

  /** 查询指定主栏位已注册的聚焦目标 */
  function getPaneTarget(pane: PrimaryPaneScope): FocusablePaneTarget | null {
    return paneTargets.get(pane) ?? null;
  }

  function invokePaneDomFocus(pane: PrimaryPaneScope): boolean {
    const target = paneTargets.get(pane);
    if (!target) {
      return false;
    }
    target.focus();
    return true;
  }

  /** 设置当前焦点作用域，并同步文本输入态、actionsStore 及按需移动真实 DOM 焦点 */
  function setScope(
    scope: FocusScope,
    scopeOptions?: { isTextInputFocused?: boolean; focusDom?: boolean },
  ): void {
    activeScope = scope;
    if (scope !== 'text_input') {
      lastNonInputScope = scope;
    }

    if (scopeOptions?.isTextInputFocused !== undefined) {
      isTextInputFocused = scopeOptions.isTextInputFocused;
    } else if (scope === 'text_input') {
      isTextInputFocused = true;
    } else {
      isTextInputFocused = false;
    }

    syncLinkedActionsFocus();

    if (scopeOptions?.focusDom && !isTextInputFocused && isPrimaryPaneScope(scope)) {
      invokePaneDomFocus(scope);
    }
  }

  /** 显式激活指定主栏位并调用其真实 DOM `.focus()` */
  function focusPane(pane: PrimaryPaneScope): PrimaryPaneScope {
    setScope(pane, { isTextInputFocused: false, focusDom: true });
    return pane;
  }

  /** 切换文本输入框聚焦态，退出输入态时若当前为 text_input 自动恢复上一个非输入作用域 */
  function setTextInputFocused(
    focused: boolean,
    focusOptions?: { scope?: FocusScope; focusDom?: boolean },
  ): void {
    if (focusOptions?.scope !== undefined) {
      activeScope = focusOptions.scope;
      if (focusOptions.scope !== 'text_input') {
        lastNonInputScope = focusOptions.scope;
      }
    } else if (!focused && activeScope === 'text_input') {
      activeScope = lastNonInputScope;
    }

    isTextInputFocused = focused;
    syncLinkedActionsFocus();

    if (focusOptions?.focusDom && !isTextInputFocused && isPrimaryPaneScope(activeScope)) {
      invokePaneDomFocus(activeScope);
    }
  }

  /** 快捷进入文本输入态（默认进入 composer 提交输入框） */
  function enterTextInput(scope: FocusScope = 'composer'): void {
    setScope(scope, { isTextInputFocused: true });
  }

  /** 快捷退出文本输入态 */
  function leaveTextInput(
    restoreScope?: FocusScope,
    leaveOptions?: { focusDom?: boolean },
  ): void {
    setTextInputFocused(false, {
      ...(restoreScope !== undefined ? { scope: restoreScope } : {}),
      focusDom: leaveOptions?.focusDom,
    });
  }

  /** 按三栏循环顺序向前切换焦点并同步移动真实 DOM 焦点（sidebar → file_list → diff_viewer → sidebar） */
  function focusNextPane(): PrimaryPaneScope {
    const currentIndex = mapScopeToPaneIndex(activeScope, lastNonInputScope);
    const nextIndex =
      currentIndex < 0 ? 0 : (currentIndex + 1) % PRIMARY_PANE_ORDER.length;
    const nextScope = PRIMARY_PANE_ORDER[nextIndex];
    setScope(nextScope, { isTextInputFocused: false, focusDom: true });
    return nextScope;
  }

  /** 按三栏循环顺序向后切换焦点并同步移动真实 DOM 焦点（sidebar ← file_list ← diff_viewer ← sidebar） */
  function focusPrevPane(): PrimaryPaneScope {
    const currentIndex = mapScopeToPaneIndex(activeScope, lastNonInputScope);
    const prevIndex =
      currentIndex < 0
        ? PRIMARY_PANE_ORDER.length - 1
        : (currentIndex - 1 + PRIMARY_PANE_ORDER.length) % PRIMARY_PANE_ORDER.length;
    const prevScope = PRIMARY_PANE_ORDER[prevIndex];
    setScope(prevScope, { isTextInputFocused: false, focusDom: true });
    return prevScope;
  }

  function setSelectedSidebarItem(item: SidebarSelectionItem | null): void {
    selectedSidebarItem = item;
  }

  function setSelectedFilePaths(paths: readonly string[]): void {
    selectedFilePaths = [...paths];
  }

  function setSelectedDiffLines(lines: readonly string[]): void {
    selectedDiffLines = [...lines];
  }

  function setSelectedCommitDetailsText(text: string): void {
    selectedCommitDetailsText = text;
  }

  function setSelectedText(text: string): void {
    selectedText = text;
  }

  /** 切换当前活跃仓库（或关闭为 null）：递增选择代际并立即清空旧仓所有选区与在途动作 */
  function switchRepo(nextRepoId: string | null): number {
    if (nextRepoId === activeRepoId) {
      return selectionGeneration;
    }

    selectionGeneration += 1;
    activeRepoId = nextRepoId;
    clearRepoSelectionsAndInFlight();
    hasRepo = false;
    headKind = null;
    operationKind = 'None';
    operationStep = null;
    operationTotal = null;
    conflictCount = 0;
    allowedActions = { ...EMPTY_ALLOWED_ACTIONS };
    hasUpstream = false;
    isBusy = false;
    return selectionGeneration;
  }

  function setRepoState(patch: Partial<RepoFocusFlags>): void {
    if (patch.hasRepo === false) {
      hasRepo = false;
      headKind = null;
      operationKind = 'None';
      operationStep = null;
      operationTotal = null;
      conflictCount = 0;
      allowedActions = { ...EMPTY_ALLOWED_ACTIONS };
      hasUpstream = patch.hasUpstream ?? false;
      if (patch.isBusy !== undefined) {
        isBusy = patch.isBusy;
      }
      return;
    }

    if (patch.hasRepo === true) {
      hasRepo = true;
    }
    if (patch.headKind !== undefined) {
      headKind = patch.headKind;
    }
    if (patch.operationKind !== undefined) {
      operationKind = patch.operationKind;
    } else if (patch.hasActiveOperation === false) {
      operationKind = 'None';
    }
    if (patch.conflictCount !== undefined) {
      conflictCount = Math.max(0, patch.conflictCount);
    }

    const nextAllowed: AllowedActions = {
      ...allowedActions,
      ...(patch.allowedActions ?? {}),
    };
    if (
      patch.hasStagedChanges !== undefined &&
      patch.allowedActions?.hasStagedChanges === undefined
    ) {
      nextAllowed.hasStagedChanges = patch.hasStagedChanges;
      if (patch.allowedActions?.canUnstage === undefined) {
        nextAllowed.canUnstage = patch.hasStagedChanges;
      }
    }
    if (
      patch.hasUnstagedChanges !== undefined &&
      patch.allowedActions?.canStage === undefined
    ) {
      nextAllowed.canStage = patch.hasUnstagedChanges;
    }
    allowedActions = nextAllowed;

    if (patch.hasUpstream !== undefined) {
      hasUpstream = patch.hasUpstream;
    }
    if (patch.isBusy !== undefined) {
      isBusy = patch.isBusy;
    }
  }

  function setBusy(busy: boolean): void {
    isBusy = busy;
  }

  /**
   * 从 RepoSnapshot 同步仓库级上下文与逐动作能力：
   * - snapshot 为 null 或 repoId 切换时：递增 selectionGeneration 并立即清空旧仓选区、侧栏选中与 in-flight 状态；
   * - 同仓刷新（repoId 相同）时：按快照最新文件清单做存在性校正，保留仍然有效的选中项。
   */
  function syncFromRepoSnapshot(
    snapshot: RepoSnapshot | null,
    syncOptions: SyncRepoSnapshotOptions = {},
  ): void {
    if (snapshot === null) {
      if (activeRepoId !== null || hasRepo) {
        selectionGeneration += 1;
      }
      activeRepoId = null;
      hasRepo = false;
      headKind = null;
      operationKind = 'None';
      operationStep = null;
      operationTotal = null;
      conflictCount = 0;
      allowedActions = { ...EMPTY_ALLOWED_ACTIONS };
      hasUpstream = syncOptions.hasUpstream ?? false;
      isBusy = syncOptions.isBusy ?? false;
      clearRepoSelectionsAndInFlight();
      return;
    }

    const isRepoSwitch = activeRepoId !== snapshot.repoId;
    if (isRepoSwitch) {
      selectionGeneration += 1;
      activeRepoId = snapshot.repoId;
      clearRepoSelectionsAndInFlight();
      hasUpstream = syncOptions.hasUpstream ?? false;
      isBusy = syncOptions.isBusy ?? false;
    } else {
      if (syncOptions.hasUpstream !== undefined) {
        hasUpstream = syncOptions.hasUpstream;
      }
      if (syncOptions.isBusy !== undefined) {
        isBusy = syncOptions.isBusy;
      }
    }

    hasRepo = true;
    headKind = snapshot.headKind;
    operationKind = snapshot.operationKind;
    operationStep = snapshot.operationStep;
    operationTotal = snapshot.operationTotal;
    conflictCount = snapshot.conflictCount;
    allowedActions = { ...snapshot.allowedActions };

    if (!isRepoSwitch && (syncOptions.pruneSelection ?? true)) {
      const validPaths = new Set(snapshot.files.map((file) => file.repoPath));
      const nextSelectedPaths = selectedFilePaths.filter((filePath) =>
        validPaths.has(filePath),
      );
      selectedFilePaths = nextSelectedPaths;
      if (nextSelectedPaths.length === 0) {
        selectedDiffLines = [];
      }
    }
  }

  /** 构建当前或覆盖后的标准 ActionRuntimeContext */
  function buildActionContext(
    overrides?: Partial<ActionRuntimeContext>,
  ): ActionRuntimeContext {
    if (!overrides) {
      return { ...actionContext };
    }
    return {
      ...actionContext,
      ...overrides,
    };
  }

  /** 获取当前焦点对应的精确复制目标（严格遵循 edit.copy 作用域） */
  function resolveCopyTarget(): CopyTarget {
    return copyTarget;
  }

  /** 独立的当前选中文件路径复制读取方法（不劫持 edit.copy、不修改选中态） */
  function getExplicitCopyableFilePaths(): string | null {
    return resolveExplicitFilePathsCopy(selectedFilePaths);
  }

  /** 独立的侧边栏 Git 引用名复制读取方法（不劫持 edit.copy、不修改当前选中项） */
  function getExplicitCopyableSidebarRef(
    item: SidebarSelectionItem | null = selectedSidebarItem,
  ): string | null {
    return resolveExplicitSidebarRefCopy(item);
  }

  /** 委托 actionsStore 注册动作处理器（严禁在 focus store 内私建旁路处理器表） */
  function registerActionHandler(
    actionId: string,
    handler: LocalActionHandler,
  ): () => void {
    return linkedActions.registerHandler(actionId, handler);
  }

  function isActionInFlight(actionId: string, targetPath?: string): boolean {
    for (const entry of inFlightEntries) {
      if (entry.actionId !== actionId) {
        continue;
      }
      if (targetPath === undefined || entry.paths.includes(targetPath)) {
        return true;
      }
    }
    return false;
  }

  function isActionBlockedByInFlight(
    actionId: string,
    targetPaths: readonly string[],
  ): boolean {
    if (inFlightEntries.length === 0) {
      return false;
    }

    const isWriteAction = MUTUALLY_EXCLUSIVE_WRITE_ACTION_IDS.has(actionId);
    for (const entry of inFlightEntries) {
      if (entry.actionId === actionId) {
        return true;
      }
      if (isWriteAction && MUTUALLY_EXCLUSIVE_WRITE_ACTION_IDS.has(entry.actionId)) {
        return true;
      }
      if (
        targetPaths.length > 0 &&
        entry.paths.length > 0 &&
        entry.paths.some((inFlightPath) => targetPaths.includes(inFlightPath))
      ) {
        return true;
      }
    }
    return false;
  }

  function acquireInFlight(
    actionId: string,
    targetPaths: readonly string[],
  ): InternalInFlightEntry {
    const entry: InternalInFlightEntry = {
      actionId,
      repoId: activeRepoId,
      paths: [...targetPaths],
      generation: selectionGeneration,
      token: Symbol(actionId),
    };
    inFlightEntries = [...inFlightEntries, entry];
    return entry;
  }

  function releaseInFlight(token: symbol): void {
    if (!inFlightEntries.some((entry) => entry.token === token)) {
      return;
    }
    inFlightEntries = inFlightEntries.filter((entry) => entry.token !== token);
  }

  /** 基于当前焦点、仓库上下文与逐动作能力裁决快捷键动作 */
  function resolveKeyboardActionForStore(
    input: KeyboardInput,
    resolveOptions: StoreResolveKeyboardOptions = {},
  ): KeyboardActionResolution {
    const ctx = buildActionContext(resolveOptions.contextOverride);
    const capabilities =
      resolveOptions.capabilities ?? (ctx.hasRepo ? actionCapabilities : undefined);
    const resolution = resolveKeyboardAction(input, ctx, {
      platform: resolveOptions.platform ?? defaultPlatform,
      deliveredWaves: resolveOptions.deliveredWaves ?? storeDeliveredWaves,
      capabilities,
      mapWorkingCopyToFileList: resolveOptions.mapWorkingCopyToFileList,
    });
    lastKeyboardResolution = resolution;
    return resolution;
  }

  /**
   * 裁决并通过统一的 actionsStore 派发键盘动作：
   * - 忽略 defaultPrevented === true 与非幂等写动作的 repeat === true；
   * - 持有 in-flight 互斥守卫，在上一次 toggle/写操作完成前拒绝重入与并发重复派发；
   * - 仅当 actionsStore.canExecute 为 true 时才调用 preventDefault 并委托 actionsStore.dispatchAction。
   */
  async function dispatchKeyboardAction(
    input: KeyboardInput,
    dispatchOptions: StoreResolveKeyboardOptions = {},
  ): Promise<FocusKeyboardDispatchResult> {
    const ctx = buildActionContext(dispatchOptions.contextOverride);
    const resolution = resolveKeyboardActionForStore(input, dispatchOptions);

    if (resolution.outcome !== 'execute' || resolution.actionId === null || resolution.action === null) {
      return {
        resolution,
        executed: false,
        handlerInvoked: false,
      };
    }

    const effectiveCtx = resolveEffectiveScopeContext(
      resolution.action,
      ctx,
      dispatchOptions.mapWorkingCopyToFileList ?? false,
    );

    const targetPaths =
      resolution.actionId === 'working_copy.toggle_stage_selected'
        ? selectedFilePaths
        : [];

    if (isActionBlockedByInFlight(resolution.actionId, targetPaths)) {
      const blockedResolution: KeyboardActionResolution = {
        ...resolution,
        outcome: 'in_flight',
        shouldPreventDefault: false,
        reason: 'action_in_flight',
      };
      lastKeyboardResolution = blockedResolution;
      return {
        resolution: blockedResolution,
        executed: false,
        handlerInvoked: false,
      };
    }

    // 统一委托 actionsStore.canExecute 核验交付波次与已注册处理器，绝不私建旁路
    if (!linkedActions.canExecute(resolution.actionId, effectiveCtx)) {
      return {
        resolution,
        executed: false,
        handlerInvoked: false,
      };
    }

    const inFlightEntry = acquireInFlight(resolution.actionId, targetPaths);
    if (typeof input !== 'string') {
      input.preventDefault?.();
    }

    try {
      const dispatchResult = await linkedActions.dispatchAction(
        resolution.actionId,
        effectiveCtx,
      );
      return {
        resolution,
        executed: dispatchResult.executed,
        handlerInvoked:
          dispatchResult.executed || dispatchResult.reason === 'handler_error',
        dispatchResult,
      };
    } finally {
      releaseInFlight(inFlightEntry.token);
    }
  }

  /** 键盘事件入口包装 */
  async function handleKeyDown(
    event: KeyboardEventLike,
    dispatchOptions: StoreResolveKeyboardOptions = {},
  ): Promise<FocusKeyboardDispatchResult> {
    return await dispatchKeyboardAction(event, dispatchOptions);
  }

  function evaluateMenuItem(
    action: ActionDefinition,
    ctx: ActionRuntimeContext,
    capabilities: ActionCapabilityContext | undefined,
    allowedWaves: ReadonlySet<string> | null,
    isUsingCustomWaves: boolean,
    enforceFocusScope: boolean,
  ): MenuActionAvailability {
    const hasHandler = linkedActions.hasHandler(action.id);
    const baselineEnabled = linkedActions.canExecute(action.id, ctx);
    const eligibility = evaluateActionContextEligibility(action, ctx, capabilities);

    let contextReason: MenuActionDisableReason | undefined;
    if (
      enforceFocusScope &&
      ctx.isTextInputFocused &&
      action.textInputPriority === 'disabled_in_text_input'
    ) {
      contextReason = 'disabled_in_text_input';
    } else if (enforceFocusScope && !matchesFocusScopeForMenu(action, ctx)) {
      contextReason = 'scope_mismatch';
    } else if (!eligibility.eligible) {
      contextReason = eligibility.reason;
    }

    const contextEnabled = contextReason === undefined;

    let reason: MenuActionDisableReason | undefined = contextReason;
    let enabled = contextEnabled;

    const waveImplemented =
      allowedWaves === null || allowedWaves.has(action.implementedInWave);

    if (!waveImplemented) {
      enabled = false;
      reason = 'not_implemented';
    } else if (!hasHandler) {
      enabled = false;
      if (reason === undefined) {
        reason = 'no_handler';
      }
    } else if (!isUsingCustomWaves && !baselineEnabled) {
      // 生产默认态严格以 actionsStore.canExecute 为底线，杜绝 enabled=true 与 canExecute=false 分裂
      enabled = false;
      if (reason === undefined) {
        reason = !evaluateActionEnablement(action, ctx) ? 'not_implemented' : 'no_handler';
      }
    }

    return {
      id: action.id,
      title: action.title,
      category: action.category,
      enabled,
      contextEnabled,
      baselineEnabled,
      hasHandler,
      checked: linkedActions.isChecked(action.id),
      checkable: action.checkable,
      macosMenuPath: action.macosMenuPath,
      windowsMenuPath: action.windowsMenuPath,
      macosShortcut: action.macosShortcut,
      windowsShortcut: action.windowsShortcut,
      implementedInWave: action.implementedInWave,
      reason: enabled ? undefined : reason,
    };
  }

  /** 遍历 ACTION_CATALOG 输出全量菜单项的实时启用态、选中态与禁用原因 */
  function getMenuAvailability(
    menuOptions: MenuAvailabilityOptions = {},
  ): MenuActionAvailability[] {
    const ctx = buildActionContext(menuOptions.context);
    const capabilities =
      menuOptions.capabilities ?? (ctx.hasRepo ? actionCapabilities : undefined);
    const allowedWaves = toWaveSet(menuOptions.deliveredWaves, storeDeliveredWaves);
    const isUsingCustomWaves =
      hasExplicitStoreWaves ||
      (menuOptions.deliveredWaves !== undefined &&
        menuOptions.deliveredWaves !== 'current_baseline');
    const enforceFocusScope = menuOptions.enforceFocusScope ?? true;

    return ACTION_CATALOG.map((action) =>
      evaluateMenuItem(
        action,
        ctx,
        capabilities,
        allowedWaves,
        isUsingCustomWaves,
        enforceFocusScope,
      ),
    );
  }

  /** 查询单个动作的菜单可用性 */
  function getActionAvailability(
    actionId: string,
    menuOptions: MenuAvailabilityOptions = {},
  ): MenuActionAvailability | null {
    const action = getActionById(actionId);
    if (!action) {
      return null;
    }
    const ctx = buildActionContext(menuOptions.context);
    const capabilities =
      menuOptions.capabilities ?? (ctx.hasRepo ? actionCapabilities : undefined);
    const allowedWaves = toWaveSet(menuOptions.deliveredWaves, storeDeliveredWaves);
    const isUsingCustomWaves =
      hasExplicitStoreWaves ||
      (menuOptions.deliveredWaves !== undefined &&
        menuOptions.deliveredWaves !== 'current_baseline');
    const enforceFocusScope = menuOptions.enforceFocusScope ?? true;
    return evaluateMenuItem(
      action,
      ctx,
      capabilities,
      allowedWaves,
      isUsingCustomWaves,
      enforceFocusScope,
    );
  }

  /** 重置焦点、选择、仓库上下文与在途状态至初始状态 */
  function reset(): void {
    activeScope = initialScope;
    lastNonInputScope = initialLastNonInputScope;
    isTextInputFocused = initialIsTextInput;
    selectionGeneration += 1;
    activeRepoId = null;
    clearRepoSelectionsAndInFlight();
    hasRepo = false;
    headKind = null;
    operationKind = 'None';
    operationStep = null;
    operationTotal = null;
    conflictCount = 0;
    allowedActions = { ...EMPTY_ALLOWED_ACTIONS };
    hasUpstream = false;
    isBusy = false;
    lastKeyboardResolution = null;
    paneTargets.clear();
    syncLinkedActionsFocus();
  }

  return {
    get activeScope() {
      return activeScope;
    },
    get lastNonInputScope() {
      return lastNonInputScope;
    },
    get activePane() {
      return activePane;
    },
    get isTextInputFocused() {
      return isTextInputFocused;
    },
    get repoId() {
      return activeRepoId;
    },
    get selectionGeneration() {
      return selectionGeneration;
    },
    get headKind() {
      return headKind;
    },
    get operationKind() {
      return operationKind;
    },
    get operationStep() {
      return operationStep;
    },
    get operationTotal() {
      return operationTotal;
    },
    get conflictCount() {
      return conflictCount;
    },
    get allowedActions() {
      return allowedActions;
    },
    get selectedSidebarItem() {
      return selectedSidebarItem;
    },
    get selectedFilePaths() {
      return selectedFilePaths;
    },
    get selectedDiffLines() {
      return selectedDiffLines;
    },
    get selectedCommitDetailsText() {
      return selectedCommitDetailsText;
    },
    get selectedText() {
      return selectedText;
    },
    get hasRepo() {
      return hasRepo;
    },
    get hasSelection() {
      return hasSelection;
    },
    get hasStagedChanges() {
      return hasStagedChanges;
    },
    get hasUnstagedChanges() {
      return hasUnstagedChanges;
    },
    get hasActiveOperation() {
      return hasActiveOperation;
    },
    get hasUpstream() {
      return hasUpstream;
    },
    get isBusy() {
      return isBusy;
    },
    get deliveredWaves() {
      return storeDeliveredWaves;
    },
    get lastKeyboardResolution() {
      return lastKeyboardResolution;
    },
    get actionContext() {
      return actionContext;
    },
    get actionCapabilities() {
      return actionCapabilities;
    },
    get copyTarget() {
      return copyTarget;
    },
    get inFlightActions() {
      return inFlightActions;
    },
    registerPaneTarget,
    unregisterPaneTarget,
    getPaneTarget,
    focusPane,
    setScope,
    setTextInputFocused,
    enterTextInput,
    leaveTextInput,
    focusNextPane,
    focusPrevPane,
    setSelectedSidebarItem,
    setSelectedFilePaths,
    setSelectedDiffLines,
    setSelectedCommitDetailsText,
    setSelectedText,
    switchRepo,
    setRepoState,
    setBusy,
    syncFromRepoSnapshot,
    buildActionContext,
    resolveCopyTarget,
    getExplicitCopyableFilePaths,
    getExplicitCopyableSidebarRef,
    resolveKeyboardAction: resolveKeyboardActionForStore,
    registerActionHandler,
    isActionInFlight,
    dispatchKeyboardAction,
    handleKeyDown,
    getMenuAvailability,
    getActionAvailability,
    reset,
  };
}

export type FocusStore = ReturnType<typeof createFocusStore>;

/** 全局三栏焦点与动作裁决 Store 单例 */
export const focusStore: FocusStore = createFocusStore();
