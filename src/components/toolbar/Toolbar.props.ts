import type { Snippet } from 'svelte';
import type { FocusScope } from '$lib/actions';
import type { CommandError, RepoSnapshot, WindowFocusResponse } from '$lib/ipc';
import type {
  BranchOperationResponse,
  PullStrategy,
  RefTreeSnapshot,
  SyncOperationResponse,
} from '$lib/ipc_m11';
import type { ActionsStore } from '$stores/actions.svelte';
import type { DeliveredWavesOption, KeyboardPlatform } from '$stores/focus.svelte';
import type { UndoStateLoadStatus } from '$stores/undo.svelte';
import type { NonFastForwardRefreshStatus } from '../../app/repo-operation-state.svelte';
import type {
  BranchCheckoutTriggerPayload,
  BranchCreateTriggerPayload,
  BranchStartPointKind,
} from './Branch.types';
import type { PushTriggerPayload, PushUpstreamStatus } from './Push.types';
import type {
  SyncFeedbackDismissContext,
  SyncFetchTriggerPayload,
  SyncProgressState,
  SyncPullTriggerPayload,
  SyncUpstreamStatus,
} from './Sync.types';
import {
  TOOLBAR_ACTION_IDS,
  type ToolbarActivitySummary,
  type ToolbarController,
} from './Toolbar.types';

/** 11C 组合控件替代掉的旧版基础按钮动作 ID 集合 */
export const TOOLBAR_M11C_REPLACED_ACTION_IDS: ReadonlySet<string> = new Set([
  TOOLBAR_ACTION_IDS.FETCH,
  TOOLBAR_ACTION_IDS.PULL,
  TOOLBAR_ACTION_IDS.PUSH,
  TOOLBAR_ACTION_IDS.NEW_BRANCH,
]);

/** Toolbar.svelte 对外公开 Props 接口（保持与既有调用方 100% 兼容） */
export interface ToolbarProps {
  /** 可注入外部同源动作控制器实例；缺省时由工具栏内部自建并管理生命周期 */
  controller?: ToolbarController;
  /** 当前活跃仓库快照，用于驱动仓库/分支摘要与 hasRepo / hasStagedChanges 等上下文 */
  snapshot?: RepoSnapshot | null;
  /** 当前窗口标签（用于原生菜单信封 windowLabel 定向校验，默认 main） */
  windowLabel?: string | null;
  /** 外部选择代次 selectionEpoch（与 repoGeneration 对齐，用于丢弃过期原生菜单事件） */
  selectionEpoch?: number;
  /** 外部仓库切换代数（可选；缺省由工具栏依据 snapshot.repoId 切换自动递增维护） */
  repoGeneration?: number;
  /** 当前窗口是否为活动窗口（可选；缺省自动追踪浏览器窗口 focus/blur，非活动时忽略原生菜单事件） */
  isWindowActive?: boolean;
  /** 关联的动作 Store（缺省使用全局 actionsStore） */
  actions?: ActionsStore;
  /** 当前界面焦点作用域（缺省读取 actions.activeFocusScope） */
  focusScope?: FocusScope;
  /** 当前是否聚焦于文本输入框（缺省读取 actions.isTextInputFocused） */
  isTextInputFocused?: boolean;
  /** 当前焦点区域是否存在非空选中项 */
  hasSelection?: boolean;
  /** 当前分支是否已配置上游跟踪分支 */
  hasUpstream?: boolean;
  /** 是否处于已就绪且允许仅修改提交说明的 Amend 模式（与 App 侧菜单启用判定保持 100% 一致） */
  allowMessageOnlyAmend?: boolean;
  /** 外部全局忙碌态（控制 disabledDuringBusy 动作启用/禁用） */
  isBusy?: boolean;
  /** 快捷键展示与识别平台 */
  platform?: KeyboardPlatform;
  /** 可选交付波次覆盖（默认 PRODUCTION_DELIVERED_WAVES + 10E.3） */
  deliveredWaves?: DeliveredWavesOption;
  /** 可选额外放行的单个动作 ID 白名单（如 11B/11C 视图/Amend/分支/同步动作） */
  deliveredActionIds?: ReadonlySet<string> | readonly string[];
  /** 已知已打开仓库 ID 到窗口标签的映射（普通打开入口降级路径用于防跨窗错配） */
  openWindowsByRepoId?: Readonly<Record<string, string>>;
  /** 是否在工具栏中启用 11C Sync / Branch / Push 组合控件（缺省 false 以 100% 兼容既有 10E.3 单测） */
  enableM11cControls?: boolean;
  /** 当前仓库引用树快照（透传给 Sync / Branch / Push） */
  refs?: RefTreeSnapshot | null;
  /** 当前分支上游跟踪明确三态（'unknown' | 'configured' | 'none'，修复 R2-P1-01） */
  upstreamStatus?: SyncUpstreamStatus & PushUpstreamStatus;
  /** 实时同步活动状态快照（透传给 Sync 与 Push） */
  syncState?: SyncProgressState | null;
  /** 当前受控 Pull 策略（'merge' | 'rebase'） */
  pullStrategy?: PullStrategy;
  /** 最近一次推送是否被远端非快进拒绝 */
  rejectedNonFastForward?: boolean;
  /** 非快进拒推补充诊断信息 */
  nonFastForwardDetail?: string | null;
  /** 非快进拒推同时伴随写后状态刷新失败时为 true（P2-08） */
  nonFastForwardRefreshFailed?: boolean;
  /** 非快进拒推同时伴随写后状态刷新失败的脱敏说明（P2-08） */
  nonFastForwardRefreshError?: string | null;
  /** 非快进拒推伴随写后刷新失败时的补偿刷新状态（idle / retrying / failed，P2-06） */
  nonFastForwardRefreshStatus?: NonFastForwardRefreshStatus;
  /** 受控新建分支对话框显隐（供 Cmd/Ctrl+B、原生菜单或侧边栏 New Branch from… 触发） */
  branchCreateDialogOpen?: boolean;
  /** 新建分支对话框打开会话令牌（用于拦截切仓或重开后迟到的关闭回调，P1-05） */
  branchCreateOpenToken?: number;
  /** 新建分支对话框预填起点 */
  branchDefaultStartPoint?: string | null;
  /** 新建分支对话框预填起点语义模式（P1-01） */
  branchDefaultStartPointKind?: BranchStartPointKind;
  /** 新建分支对话框预填建议分支名（如从远端分支创建本地跟踪分支） */
  branchDefaultName?: string | null;
  /** 新建分支对话框是否以远端跟踪模式打开 */
  branchDefaultTrackUpstream?: boolean;
  /** 新建分支对话框远端跟踪模式展示的上游分支名（如 origin/feature/login） */
  branchDefaultUpstreamLabel?: string | null;
  /** 外层附加同步与分支能力覆盖（确保与原生菜单启用态 100% 同源） */
  canFetch?: boolean;
  canPull?: boolean;
  canPush?: boolean;
  canNewBranch?: boolean;
  canCheckoutBranch?: boolean;
  /** 20C.3 仓库级撤销能力与按钮展示信息（由主壳按当前活跃仓库派生传入） */
  canUndo?: boolean;
  undoDepth?: number;
  undoSummary?: string | null;
  undoStateLoading?: boolean;
  undoStateError?: CommandError | null;
  undoStateStatus?: UndoStateLoadStatus;
  undoTooltip?: string | null;
  /** 撤销预览对话框是否正处于打开态（打开期间禁止 file.open_repo 等切换上下文动作，W1B-R1-P0-01） */
  isUndoPreviewOpen?: boolean;
  /** 外部模态对话框是否处于打开态（打开期间通过宿主能力守卫拒绝背景写操作，R2-P1-07） */
  isModalOpen?: boolean;
  /** 当前活跃仓库是否处于前端或后端恢复锁（恢复期间阻断写动作并保留 Refresh 可用，R2-P1-07） */
  needsRecovery?: boolean;
  /** 恢复锁期间是否仅允许只读 Fetch 核验远端实际状态（强推远端不确定态专用，绝不放行 Pull/Push/本地写入，W3B-R1-P1-05） */
  allowFetchDuringRecovery?: boolean;
  /** 统一工作区写能力阻断标记（与原生菜单同步及动作注册保持 100% 同源，R2-P1-07） */
  isWorkingCopyWriteBlocked?: boolean;
  /** 精准远端同步阻断标记（仅受忙碌、恢复锁与工作副本危险确认模态约束，避免分支重命名弹窗误伤 Fetch，R3-P1-05） */
  isSyncWriteBlocked?: boolean;
  /** 活动输出面板当前展开状态 */
  activityOpen?: boolean;
  /** 活动输出面板 DOM ID（供 aria-controls 绑定） */
  activityControlsId?: string;
  /** 活动面板实时任务摘要（运行中计数、失败提示与当前任务标题） */
  activitySummary?: ToolbarActivitySummary | null;
  /** 默认待打开仓库路径（可选，供无系统文件对话框环境使用） */
  defaultRepoPath?: string;
  /** 是否在挂载时自动绑定原生菜单 IPC 事件（默认 true） */
  bindNativeMenu?: boolean;
  /** 绑定原生菜单监听的动作 ID 列表（缺省为 open_repo + refresh） */
  nativeMenuActionIds?: readonly string[];
  /** 自定义快速打开仓库入口处理器（绑定至 repo.open_quickly，11A P1-24） */
  onOpenQuickly?: () => void | Promise<void>;
  /** 自定义打开本地仓库处理器 */
  onOpenRepo?: (path?: string) => void | RepoSnapshot | Promise<void | RepoSnapshot>;
  /** 自定义手动刷新处理器 */
  onRefreshRepo?: (repoId: string) => void | RepoSnapshot | Promise<void | RepoSnapshot>;
  /** 自定义远端 Fetch 处理器（绑定至 remote.fetch，11B/11C 统一动作管线） */
  onFetchRepo?: () => void | Promise<void>;
  /** 自定义远端 Pull 处理器（绑定至 remote.pull，11B/11C 统一动作管线） */
  onPullRepo?: () => void | Promise<void>;
  /** 自定义远端 Push 处理器（绑定至 remote.push，11B/11C 统一动作管线） */
  onPushRepo?: () => void | Promise<void>;
  /** 原生菜单/快捷键触发 branch.new 动作处理器 */
  onNewBranchAction?: () => void | Promise<void>;
  /** 原生菜单/快捷键触发 branch.checkout 动作处理器 */
  onCheckoutBranchAction?: () => void | Promise<void>;
  /** 工具栏/原生菜单/快捷键触发 repo.stash_save 打开 Save Stash 对话框处理器（12B.4） */
  onStashSaveAction?: () => void | Promise<void>;
  /** 工具栏/原生菜单/快捷键触发 edit.undo 打开仓库撤销预览处理器（20C.3） */
  onUndoAction?: () => void | Promise<void>;
  /** 撤销摘要查询失败态下重新查询撤销栈状态的回调（W1B-R1-P2-06） */
  onRetryUndoState?: () => void | Promise<void>;
  /** 12C.3 工具栏 Push 下拉「安全强制推送（Force-Push with Lease）」打开对话框回调 */
  onOpenForcePushDialog?: () => void;
  /** 12C.3 外层能力覆盖：是否允许打开安全强制推送对话框 */
  canForcePushWithLease?: boolean;
  /** 12C.3 禁用安全强制推送入口时的中文说明 */
  forcePushDisabledReason?: string | null;
  /** 11C Sync 控件 Fetch 回调（普通 Fetch 恒传 prune: false） */
  onSyncFetch?: (
    payload: SyncFetchTriggerPayload,
  ) => void | SyncOperationResponse | null | Promise<void | SyncOperationResponse | null>;
  /** 11C Sync 控件 Pull 回调（透传 PullStrategy） */
  onSyncPull?: (
    payload: SyncPullTriggerPayload,
  ) => void | SyncOperationResponse | null | Promise<void | SyncOperationResponse | null>;
  /** 11C Sync 控件 Pull 策略切换回调 */
  onPullStrategyChange?: (strategy: PullStrategy) => void;
  /** 11C Push 控件 Push / 显式 Publish 回调 */
  onSyncPush?: (
    payload: PushTriggerPayload,
  ) => void | SyncOperationResponse | null | Promise<void | SyncOperationResponse | null>;
  /** 11C 同步/推送取消回调 */
  onCancelSync?: (operationId: string | null) => void | boolean | Promise<void | boolean>;
  /** 11C 同步/推送错误或非快进提示关闭回调（携带归属上下文以防误清其他仓库或非同源错误） */
  onDismissSyncError?: (context?: SyncFeedbackDismissContext) => void;
  /** 11C 非快进拒推提示内「先 Pull 整合」快捷回调 */
  onRequestPullAfterNff?: () => void | Promise<void>;
  /** 11C Branch 下拉 Checkout 回调 */
  onCheckoutBranch?: (
    payload: BranchCheckoutTriggerPayload,
  ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
  /** 11C Branch 新建分支对话框提交回调 */
  onCreateBranch?: (
    payload: BranchCreateTriggerPayload,
  ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
  /** 11C Branch 新建分支对话框开关同步回调（关闭时可选携带打开令牌以过滤过期回调） */
  onBranchCreateDialogOpenChange?: (open: boolean, expectedToken?: number) => void;
  /** 暴露当前活动 ToolbarController 引用（供父壳快捷键与原生菜单共享同一防双触发管线） */
  onControllerReady?: (controller: ToolbarController | null) => void;
  /** 通过默认 windowFocusOrOpenRepo 完成聚焦/开窗时的结构化回调 */
  onWindowFocusRepoResult?: (response: WindowFocusResponse) => void;
  /** 通过默认 IPC 打开或刷新成功后回传最新快照 */
  onSnapshotUpdated?: (snapshot: RepoSnapshot) => void;
  /** 切换活动输出面板展开/收起回调 */
  onToggleActivity?: (nextOpen: boolean) => void;
  /** 可选当前主视图标识（Bookmarks 视图下适度放宽工具栏仓库名上限，不改变 Working Copy / History 收缩预算） */
  activeView?: 'working_copy' | 'history' | 'stashes' | 'bookmarks';
  /** 可选嵌入单条主工具栏的主视图切换导航插槽（收拢原独立 ShellViewBar，保持单层主工具栏结构） */
  viewNavigation?: Snippet;
}
