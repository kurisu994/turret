import type { FocusScope } from '$lib/actions';
import type { CommandError, HeadKind, RepoSnapshot } from '$lib/ipc';
import type { RefTreeSnapshot, SyncAuthMode, SyncOperationResponse } from '$lib/ipc_m11';
import type { ActionsStore } from '$stores/actions.svelte';
import type { DeliveredWavesOption, KeyboardPlatform } from '$stores/focus.svelte';
import type { NonFastForwardRefreshStatus } from '../../app/repo-operation-state.svelte';
import type { PushLocalFeedbackState } from './Push.viewState';
import type { SyncFeedbackDismissContext } from './Sync.types';

/** Push.svelte 消费的冻结动作 ID（严格对齐 src/lib/actions.ts） */
export const PUSH_ACTION_IDS = {
  PUSH: 'remote.push',
} as const;

/** Push.svelte 默认放行的交付波次集合 */
export const PUSH_DEFAULT_DELIVERED_WAVES: ReadonlySet<string> = new Set([
  '10P',
  '11C.1',
  '11C.3',
]);

/**
 * 上游跟踪状态明确三态（修复 11B 残余 R2-P1-01）：
 * - `'configured'`：已明确确认配置了上游跟踪分支 -> 普通 Push；
 * - `'none'`：已明确确认无上游跟踪分支 -> 正常分支下显示「Publish」，仅用户显式点击后触发 `publish: true, setUpstream: true`；
 * - `'unknown'`：上游状态尚未加载或无法确认 -> 绝不自动升级为 Publish，保持普通 Push 且绝不隐式传 `publish: true` / `setUpstream: true`。
 */
export type PushUpstreamStatus = 'unknown' | 'configured' | 'none';

/** 推送操作运行态快照（与 App.svelte SyncActivityState 字段完全兼容） */
export interface PushProgressState {
  active: boolean;
  operationId: string | null;
  lastOperationId?: string | null;
  repoId: string | null;
  selectionGeneration?: number | null;
  kind: 'fetch' | 'pull' | 'push' | null;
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

/** 派生后的 Push 上游状态与待推送提交数摘要 */
export interface PushUpstreamInfo {
  hasRepo: boolean;
  repoId: string | null;
  headKind: HeadKind | null;
  branchName: string | null;
  upstreamStatus: PushUpstreamStatus;
  upstreamFullName: string | null;
  remoteName: string | null;
  ahead: number;
  behind: number;
  diverged: boolean;
  /** 仅当 upstreamStatus === 'none' && headKind === 'Normal' && branchName !== null 时为 true */
  isPublishMode: boolean;
}

/** 点击 Push / Publish 按钮派发给父级的结构化载荷（严格对齐 PushRequest 契约，绝无强推字段） */
export interface PushTriggerPayload {
  repoId: string;
  remoteName: string | null;
  branchName: string | null;
  setUpstream: boolean;
  publish: boolean;
  authMode: SyncAuthMode;
  expectedStateVersion: number;
}

/** Push 按钮能力评估结果 */
export interface PushActionCapability {
  actionId: string;
  enabled: boolean;
  reason: string | null;
  shortcutLabel: string | null;
  title: string;
}

/** Push.svelte 对外公开的 Props 接口（供 Toolbar.svelte / App.svelte 直接接入） */
export interface PushProps {
  /** 当前活动仓库快照 */
  snapshot?: RepoSnapshot | null;
  /** 当前仓库选择代次（用于跨仓与 A→B→A 同名仓回切时隔离异步反馈回写） */
  selectionGeneration?: number;
  /** 当前仓库引用树快照（用于精确推导上游三态与 ahead 提交数） */
  refs?: RefTreeSnapshot | null;
  /** 显式上游三态（优先于 refs 自动推导，严格区分 'unknown' | 'configured' | 'none'） */
  upstreamStatus?: PushUpstreamStatus;
  /** 外部同步/推送活动状态（可直接透传 App.svelte 的 syncActivity） */
  pushState?: PushProgressState | null;
  /** 最近一次推送是否被远端非快进拒绝（也可直接由 onPush 返回的 SyncOperationResponse 驱动） */
  rejectedNonFastForward?: boolean;
  /** 非快进拒推时的补充诊断文案（可选） */
  nonFastForwardDetail?: string | null;
  /** 非快进拒推同时伴随写后状态刷新失败时为 true（P2-08） */
  nonFastForwardRefreshFailed?: boolean;
  /** 非快进拒推伴随刷新失败时的脱敏原因说明（P2-08） */
  nonFastForwardRefreshError?: string | null;
  /** 非快进拒推伴随写后刷新失败时的补偿刷新状态（idle / retrying / failed，P2-06） */
  nonFastForwardRefreshStatus?: NonFastForwardRefreshStatus;
  /** 关联的全局或隔离 ActionsStore */
  actions?: ActionsStore;
  /** 当前焦点作用域覆盖 */
  focusScope?: FocusScope;
  /** 文本输入聚焦态覆盖 */
  isTextInputFocused?: boolean;
  /** 是否强制按 actionsStore.canExecute 控制能力 */
  syncActionEnablementWithStore?: boolean;
  /** 可选已交付波次覆盖 */
  deliveredWaves?: DeliveredWavesOption;
  /** 可选额外放行动作 ID 白名单 */
  deliveredActionIds?: ReadonlySet<string> | readonly string[];
  /** 仓库全局忙碌状态 */
  isBusy?: boolean;
  /** 可选外层附加禁用开关：覆盖 Push 能力 */
  canPush?: boolean;
  /** 可选外层附加禁用开关：恢复锁/确认模态期间同步禁用行内拒推提示的「先 Pull 整合」按钮（R3-P1-05） */
  pullAfterNffDisabled?: boolean;
  /** 禁用行内「先 Pull 整合」按钮时的中文原因提示 */
  pullAfterNffDisabledReason?: string | null;
  /** 可选外层附加取消能力开关（默认 true） */
  canCancel?: boolean;
  /** 是否在控件行内渲染进度、非快进拒推与错误反馈条（默认 true；主工具栏传 false 将反馈移至独立反馈区防单行挤压） */
  inlineFeedback?: boolean;
  /** 外置反馈模式下向父级同步本地推送反馈状态变化 */
  onLocalFeedbackChange?: (state: PushLocalFeedbackState) => void;
  /** 快捷键展示平台 */
  platform?: KeyboardPlatform;
  /** 点击 Push 或显式 Publish 时触发的回调 */
  onPush?: (
    payload: PushTriggerPayload,
  ) => void | SyncOperationResponse | null | Promise<void | SyncOperationResponse | null>;
  /** 点击取消推送时的回调 */
  onCancel?: (operationId: string | null) => void | boolean | Promise<void | boolean>;
  /** 非快进拒推提示中点击「先 Pull 整合」指引按钮的可选回调 */
  onRequestPull?: () => void | Promise<void>;
  /** 关闭错误或非快进提示时的回调（携带当前反馈条归属上下文以防误清其他仓库或非同源错误） */
  onDismissError?: (context?: SyncFeedbackDismissContext) => void;
  /** 可选打开独立「安全强制推送（Force-Push with Lease）」高危确认对话框入口（12C.3） */
  onOpenForcePushDialog?: () => void;
  /** 是否允许打开安全强制推送入口（受恢复锁/忙碌/分离头状态约束） */
  canForcePushWithLease?: boolean;
  /** 禁用安全强制推送入口时的中文说明 */
  forcePushDisabledReason?: string | null;
}
