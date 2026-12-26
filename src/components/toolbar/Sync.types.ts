import type { FocusScope } from '$lib/actions';
import type { CommandError, HeadKind, RepoSnapshot } from '$lib/ipc';
import {
  PULL_STRATEGIES,
  type PullStrategy,
  type RefTreeSnapshot,
  type SyncAuthMode,
  type SyncOperationResponse,
} from '$lib/ipc_m11';
import type { ActionsStore } from '$stores/actions.svelte';
import type { DeliveredWavesOption, KeyboardPlatform } from '$stores/focus.svelte';

/** Sync.svelte 消费的冻结动作 ID（严格对齐 src/lib/actions.ts） */
export const SYNC_ACTION_IDS = {
  FETCH: 'remote.fetch',
  PULL: 'remote.pull',
} as const;

/** 普通 Fetch 默认 prune 参数（修复 11B 残余 R2-P0-01：严禁默认强制 prune: true，遵循用户 Git 配置） */
export const DEFAULT_FETCH_PRUNE = false as const;

/** Sync.svelte 默认放行的交付波次集合 */
export const SYNC_DEFAULT_DELIVERED_WAVES: ReadonlySet<string> = new Set([
  '10P',
  '11C.1',
  '11C.3',
]);

/** Pull 策略元数据定义（严格对应 ipc_m11.ts 冻结 PullStrategy 枚举） */
export interface PullStrategyOption {
  value: PullStrategy;
  label: string;
  shortLabel: string;
  description: string;
}

/** Pull 可选整合策略列表 */
export const PULL_STRATEGY_OPTIONS: readonly PullStrategyOption[] = [
  {
    value: PULL_STRATEGIES[0],
    label: 'Pull (Merge)',
    shortLabel: 'Merge',
    description: '拉取远端变更并与当前分支合并',
  },
  {
    value: PULL_STRATEGIES[1],
    label: 'Pull (Rebase)',
    shortLabel: 'Rebase',
    description: '拉取远端变更并将本地提交变基至上游顶端',
  },
] as const;

/** 当前分支上游跟踪关系的明确三态 */
export type SyncUpstreamStatus = 'unknown' | 'configured' | 'none';

/** 同步操作类别（与 App.svelte SyncOperationKind 同源） */
export type SyncOperationKind = 'fetch' | 'pull' | 'push';

/** 同步跟踪摘要展示模式：full 展示完整本地分支/上游/差值；compact 仅在存在 ahead/behind/分叉时展示紧凑计数徽标 */
export type SyncTrackingSummaryMode = 'full' | 'compact';

/** 同步进行态与错误状态快照（与 App.svelte SyncActivityState 字段完全兼容） */
export interface SyncProgressState {
  active: boolean;
  operationId: string | null;
  lastOperationId?: string | null;
  repoId: string | null;
  selectionGeneration?: number | null;
  kind: SyncOperationKind | null;
  phase: string | null;
  percent: number | null;
  message: string | null;
  authWaiting: boolean;
  authPromptHint: string | null;
  cancelling: boolean;
  refreshFailed?: boolean;
  refreshError?: string | null;
  lastError: CommandError | null;
  lastErrorToken?: string | null;
  lastNotice?: string | null;
}

/** 当前分支与上游跟踪状态派生摘要 */
export interface SyncBranchTrackingInfo {
  hasRepo: boolean;
  repoId: string | null;
  headKind: HeadKind | null;
  branchName: string | null;
  headDisplayLabel: string;
  upstreamStatus: SyncUpstreamStatus;
  upstreamFullName: string | null;
  upstreamDisplayName: string | null;
  remoteName: string | null;
  ahead: number;
  behind: number;
  diverged: boolean;
  hasAheadBehind: boolean;
  lastFetchTimestampMs: number | null;
}

/** 点击 Fetch 按钮派发给父级的结构化载荷 */
export interface SyncFetchTriggerPayload {
  repoId: string;
  remoteName: string | null;
  /** 严格默认 false（R2-P0-01）：遵循用户 Git 配置，绝不默认强制 --prune */
  prune: boolean;
  authMode: SyncAuthMode;
  expectedStateVersion: number;
}

/** 点击 Pull 按钮派发给父级的结构化载荷 */
export interface SyncPullTriggerPayload {
  repoId: string;
  remoteName: string | null;
  branchName: string | null;
  strategy: PullStrategy;
  authMode: SyncAuthMode;
  expectedStateVersion: number;
}

/** 单个同步按钮能力评估结果 */
export interface SyncActionCapability {
  actionId: string;
  enabled: boolean;
  reason: string | null;
  shortcutLabel: string | null;
  title: string;
}

/** Sync 控件本地交互产生的反馈状态切片（绑定仓库、选择代次与操作标识，供 Toolbar 外置反馈区严格校验消费） */
export interface SyncLocalFeedbackState {
  repoId: string | null;
  selectionGeneration: number;
  operationToken: string | null;
  pendingKind: 'fetch' | 'pull' | null;
  localCancelling: boolean;
  localError: CommandError | null;
  /** 本地错误关联的前端操作 ID（来自同步控制器或空值） */
  localErrorOperationId?: string | null;
  /** 本地错误关联的前端唯一错误实例令牌（区分同 code+message 且无后端 operationId 的错误） */
  localErrorToken?: string | null;
}

/** 关闭同步/推送错误或非快进反馈条时的归属上下文，用于拒绝旧仓库、旧代次或不归属该反馈条的误清 */
export interface SyncFeedbackDismissContext {
  repoId: string | null;
  selectionGeneration: number;
  channel: 'sync' | 'push' | 'push_nff';
  operationId?: string | null;
  operationToken?: string | null;
  /** 前端唯一错误实例令牌，用于精确区分同 code+message 且无后端 operationId 的不同同步错误 */
  errorToken?: string | null;
  /** 被关闭的错误来源（本地按钮错误或外部同步状态错误） */
  errorSource?: 'local' | 'external' | null;
  error?: CommandError | null;
}

/** Sync.svelte 对外公开的 Props 接口（供 Toolbar.svelte / App.svelte 直接接入） */
export interface SyncProps {
  /** 当前活动仓库快照（无仓库时为 null） */
  snapshot?: RepoSnapshot | null;
  /** 当前仓库选择代次（用于跨仓与 A→B→A 同名仓回切时隔离异步反馈回写） */
  selectionGeneration?: number;
  /** 当前仓库引用树快照（用于推导上游与 ahead/behind 差值） */
  refs?: RefTreeSnapshot | null;
  /** 可选显式覆盖当前上游三态（缺省由 snapshot + refs 自动推导） */
  upstreamStatus?: SyncUpstreamStatus;
  /** 外部同步活动进度状态（可直接透传 App.svelte 的 syncActivity） */
  syncState?: SyncProgressState | null;
  /** 当前选中的 Pull 策略（支持受控或默认 'merge'） */
  pullStrategy?: PullStrategy;
  /** 关联的全局或隔离 ActionsStore（缺省使用全局 actionsStore） */
  actions?: ActionsStore;
  /** 当前焦点作用域覆盖（缺省读取 actions.activeFocusScope） */
  focusScope?: FocusScope;
  /** 文本输入聚焦态覆盖（缺省读取 actions.isTextInputFocused） */
  isTextInputFocused?: boolean;
  /** 是否强制要求 actionsStore.canExecute 返回 true 才启用按钮（自定义 actions 实例未传 deliveredWaves 时自动启用） */
  syncActionEnablementWithStore?: boolean;
  /** 可选已交付波次集合覆盖 */
  deliveredWaves?: DeliveredWavesOption;
  /** 可选额外放行的动作 ID 白名单 */
  deliveredActionIds?: ReadonlySet<string> | readonly string[];
  /** 仓库全局忙碌状态 */
  isBusy?: boolean;
  /** 可选外层附加禁用开关：覆盖 Fetch 能力 */
  canFetch?: boolean;
  /** 可选外层附加禁用开关：覆盖 Pull 能力 */
  canPull?: boolean;
  /** 可选外层附加取消能力开关（默认 true） */
  canCancel?: boolean;
  /** 是否展示当前分支/上游/差值摘要条（默认 true） */
  showBranchSummary?: boolean;
  /** 是否在控件行内渲染进度与错误反馈条（默认 true；主工具栏传 false 将反馈移至独立反馈区防单行挤压） */
  inlineFeedback?: boolean;
  /** 外置反馈模式下向父级同步本地 pendingKind / localError / localCancelling 变化 */
  onLocalFeedbackChange?: (state: SyncLocalFeedbackState) => void;
  /** 同步跟踪摘要展示模式：默认 'full'（兼容独立挂载）；主工具栏传 'compact' 以消除重复的本地分支名 */
  trackingSummaryMode?: SyncTrackingSummaryMode;
  /** 快捷键展示平台（默认按宿主自动检测） */
  platform?: KeyboardPlatform;
  /** Fetch 触发回调（普通 Fetch 保证 payload.prune === false） */
  onFetch?: (
    payload: SyncFetchTriggerPayload,
  ) => void | SyncOperationResponse | null | Promise<void | SyncOperationResponse | null>;
  /** Pull 触发回调（携带用户选中的 PullStrategy：'merge' | 'rebase'） */
  onPull?: (
    payload: SyncPullTriggerPayload,
  ) => void | SyncOperationResponse | null | Promise<void | SyncOperationResponse | null>;
  /** 用户切换 Pull 策略（merge / rebase）时的通知回调 */
  onPullStrategyChange?: (strategy: PullStrategy) => void;
  /** 点击取消同步按钮时的回调（交由父级触发真实后端取消） */
  onCancel?: (operationId: string | null) => void | boolean | Promise<void | boolean>;
  /** 用户手动关闭错误提示时的回调（携带当前反馈条归属上下文以防误清其他仓库或非同源错误） */
  onDismissError?: (context?: SyncFeedbackDismissContext) => void;
}
