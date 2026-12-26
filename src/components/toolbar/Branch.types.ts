import type { FocusScope } from '$lib/actions';
import type { HeadKind, RepoSnapshot } from '$lib/ipc';
import type { BranchOperationResponse, RefTreeSnapshot } from '$lib/ipc_m11';
import type { ActionsStore } from '$stores/actions.svelte';
import type { DeliveredWavesOption, KeyboardPlatform } from '$stores/focus.svelte';

/** Branch.svelte 消费的冻结动作 ID（严格对齐 src/lib/actions.ts） */
export const BRANCH_ACTION_IDS = {
  NEW: 'branch.new',
  CHECKOUT: 'branch.checkout',
} as const;

/** Branch.svelte 默认放行的交付波次集合 */
export const BRANCH_DEFAULT_DELIVERED_WAVES: ReadonlySet<string> = new Set([
  '10P',
  '11C.1',
  '11C.3',
]);

/** 自定义起点下拉哨兵值 */
export const CUSTOM_START_POINT_SENTINEL = '__custom__' as const;

/** 预填起点语义模式：区分普通引用、锁定提交 OID（F2a，跳过本地分支短名重映射）与远端跟踪引用（F1） */
export type BranchStartPointKind = 'auto' | 'commit_oid' | 'remote_tracking';

/** 客户端分支名合法性校验失败原因码 */
export type BranchNameValidationErrorCode =
  | 'empty'
  | 'control_char'
  | 'whitespace'
  | 'leading_dash'
  | 'colon'
  | 'refs_prefix'
  | 'reserved_name'
  | 'slash_boundary'
  | 'trailing_dot'
  | 'double_dot'
  | 'double_slash'
  | 'reflog_syntax'
  | 'forbidden_char'
  | 'invalid_segment'
  | 'lock_suffix'
  | 'already_exists';

/** 分支名称客户端校验结果 */
export interface BranchNameValidationResult {
  valid: boolean;
  error: string | null;
  code: BranchNameValidationErrorCode | null;
}

/** 可选起点校验结果 */
export interface BranchStartPointValidationResult {
  valid: boolean;
  normalized: string | null;
  error: string | null;
}

/** 新建分支对话框起点草稿初始值 */
export interface BranchStartPointDraft {
  startPointSelect: string;
  customStartPoint: string;
}

/** 工具栏下拉展示的本地分支条目视图模型 */
export interface BranchDropdownItem {
  shortName: string;
  fullName: string;
  targetOid: string;
  isHead: boolean;
  upstreamFullName: string | null;
  ahead: number;
  behind: number;
  diverged: boolean;
  hasAheadBehind: boolean;
  dirty: boolean;
}

/** 工具栏当前分支按钮摘要 */
export interface BranchCurrentSummary {
  hasRepo: boolean;
  headKind: HeadKind | null;
  branchName: string | null;
  displayLabel: string;
  dirty: boolean;
  ahead: number;
  behind: number;
  diverged: boolean;
}

/** 从下拉列表点击切换本地分支派发给父级的载荷（严格对齐 CheckoutRefRequest 意图语义） */
export interface BranchCheckoutTriggerPayload {
  repoId: string;
  targetRef: string;
  fullRefName: string;
  intent: 'Checkout';
  expectedStateVersion: number;
}

/** 新建分支对话框提交派发给父级的载荷（严格对齐 BranchCreateRequest 契约字段） */
export interface BranchCreateTriggerPayload {
  repoId: string;
  name: string;
  startPoint: string | null;
  checkoutAfterCreate: boolean;
  /** 是否建立到远端起点的 upstream 跟踪关系（普通建分支时省略以保持向后兼容） */
  trackUpstream?: boolean;
  expectedStateVersion: number;
}

/** 单个分支动作能力评估结果 */
export interface BranchActionCapability {
  actionId: string;
  enabled: boolean;
  reason: string | null;
  shortcutLabel: string | null;
  title: string;
}

/** 可恢复焦点的目标抽象 */
export interface BranchFocusableTarget {
  focus(): void;
  isAlive(): boolean;
}

/** Branch.svelte 对外公开的 Props 接口（供 Toolbar.svelte / App.svelte 直接接入） */
export interface BranchProps {
  /** 当前活动仓库快照 */
  snapshot?: RepoSnapshot | null;
  /** 当前仓库引用树快照 */
  refs?: RefTreeSnapshot | null;
  /** 关联的全局或隔离 ActionsStore */
  actions?: ActionsStore;
  /** 当前焦点作用域覆盖 */
  focusScope?: FocusScope;
  /** 文本输入聚焦态覆盖 */
  isTextInputFocused?: boolean;
  /** 是否强制按 actionsStore.canExecute 控制能力 */
  syncActionEnablementWithStore?: boolean;
  /** 可选交付波次覆盖 */
  deliveredWaves?: DeliveredWavesOption;
  /** 可选额外放行动作 ID 白名单 */
  deliveredActionIds?: ReadonlySet<string> | readonly string[];
  /** 仓库全局忙碌状态 */
  isBusy?: boolean;
  /** 外部受控控制 New Branch 对话框显隐（用于快捷键 Cmd+B / 侧边栏 New Branch from… 直接打开） */
  createDialogOpen?: boolean;
  /** 受控模式下每次打开对话框分配的唯一令牌（用于拦截切仓/重开后的过期异步关闭回调，P1-05） */
  createDialogOpenToken?: number;
  /** 当前仓库选择代次（用于切仓后拦截过期提交回调，P1-05） */
  selectionGeneration?: number;
  /** 打开 New Branch 对话框时的预填起点（例如右键某分支选 New Branch from…） */
  defaultStartPoint?: string | null;
  /** 预填起点的语义模式（commit_oid 表示 F2a 提交 OID，强制跳过本地分支短名重映射，P1-01） */
  defaultStartPointKind?: BranchStartPointKind;
  /** 打开 New Branch 对话框时的预填建议本地分支名（例如从远端分支创建跟踪分支） */
  defaultBranchName?: string | null;
  /** 打开 New Branch 对话框时是否启用远端上游跟踪模式 */
  defaultTrackUpstream?: boolean;
  /** 远端上游跟踪模式下的展示名（例如 origin/feature/login） */
  defaultUpstreamLabel?: string | null;
  /** 快捷键展示平台 */
  platform?: KeyboardPlatform;
  /** 是否在触发按钮中隐藏重复的同步差值徽标（主工具栏已有独立 SyncTrackingSummary 时设为 true，完整数值仍保留在 title/aria-label） */
  hideTriggerDelta?: boolean;
  /** 点击本地分支执行 Checkout 回调 */
  onCheckoutBranch?: (
    payload: BranchCheckoutTriggerPayload,
  ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
  /** 提交 New Branch 对话框回调 */
  onCreateBranch?: (
    payload: BranchCreateTriggerPayload,
  ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
  /** New Branch 对话框开关变化通知（受控模式下供父级同步 createDialogOpen；关闭时回传对应打开令牌） */
  onCreateDialogOpenChange?: (open: boolean, expectedToken?: number) => void;
}
