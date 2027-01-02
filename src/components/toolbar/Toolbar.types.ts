import {
  ACTION_CATALOG,
  normalizeShortcut,
  type ActionDefinition,
  type ActionRuntimeContext,
} from '$lib/actions';
import {
  listenCurrentWindowIpcEvent,
  type CommandError,
  type HeadKind,
  type IpcEventEnvelope,
  type RepoOperationKind,
  type RepoSnapshot,
} from '$lib/ipc';
import {
  CURRENT_DELIVERED_WAVES,
  PRODUCTION_DELIVERED_WAVES,
  type ActionsStore,
  type LocalActionHandler,
} from '$stores/actions.svelte';
import {
  detectKeyboardPlatform,
  type DeliveredWavesOption,
  type KeyboardEventLike,
  type KeyboardPlatform,
} from '$stores/focus.svelte';
import { redactActivityText, redactCommandError } from './Activity.redact';

/** 工具栏动作 ID 常量（严格对齐 src/lib/actions.ts 的 ACTION_CATALOG） */
export const TOOLBAR_ACTION_IDS = {
  OPEN_QUICKLY: 'repo.open_quickly',
  OPEN_REPO: 'file.open_repo',
  REFRESH: 'repo.refresh',
  FETCH: 'remote.fetch',
  PULL: 'remote.pull',
  PUSH: 'remote.push',
  NEW_BRANCH: 'branch.new',
  CHECKOUT_BRANCH: 'branch.checkout',
  STASH_SAVE: 'repo.stash_save',
  UNDO: 'edit.undo',
} as const;

/** 工具栏固定展示的动作顺序（含 10E.3 已交付动作与后续波次禁用占位项） */
export const TOOLBAR_DISPLAY_ACTION_ORDER: readonly string[] = [
  TOOLBAR_ACTION_IDS.OPEN_REPO,
  TOOLBAR_ACTION_IDS.REFRESH,
  TOOLBAR_ACTION_IDS.FETCH,
  TOOLBAR_ACTION_IDS.PULL,
  TOOLBAR_ACTION_IDS.PUSH,
  TOOLBAR_ACTION_IDS.NEW_BRANCH,
  TOOLBAR_ACTION_IDS.STASH_SAVE,
] as const;

/** 10E.3 工具栏默认开放波次集合（兼容 10P 冻结基线与 10E 全部已交付生产动作） */
export const TOOLBAR_DELIVERED_WAVES: ReadonlySet<string> = new Set<string>([
  ...CURRENT_DELIVERED_WAVES,
  ...PRODUCTION_DELIVERED_WAVES,
  '10E.3',
]);

/** 11C 组合控件模式默认开放波次集合（在 10E.3 基线上补齐 11C.1 / 11C.2 / 11C.3） */
export const TOOLBAR_M11C_DELIVERED_WAVES: ReadonlySet<string> = new Set<string>([
  ...TOOLBAR_DELIVERED_WAVES,
  '11C.1',
  '11C.2',
  '11C.3',
]);

/** 同源跨入口默认防双触发时间窗口（毫秒），用于拦截菜单快捷键与 WebView keydown 同帧双发 */
export const DEFAULT_DEDUP_WINDOW_MS = 80;

/** 动作触发来源标识 */
export type ToolbarActionSource =
  | 'toolbar_button'
  | 'keyboard'
  | 'native_menu'
  | 'programmatic';

/** 工具栏动作禁用或跳过原因 */
export type ToolbarActionSkipReason =
  | 'not_found'
  | 'not_implemented'
  | 'no_handler'
  | 'no_repo'
  | 'no_selection'
  | 'no_staged_changes'
  | 'no_unstaged_changes'
  | 'no_active_operation'
  | 'no_upstream'
  | 'busy'
  | 'in_flight'
  | 'scope_mismatch'
  | 'disabled_in_text_input'
  | 'yielded_to_text_input'
  | 'deduplicated'
  | 'inactive_window'
  | 'window_mismatch'
  | 'repo_mismatch'
  | 'stale_generation'
  | 'capability_disabled'
  | 'handler_error'
  | 'disposed';

/** 原生菜单 IPC 事件可能携带的载荷形态（与后端 turret:action 信封契约 100% 对齐） */
export type ToolbarNativeMenuPayload =
  | string
  | {
      actionId: string;
      repoId?: string | null;
      invocationId?: string | null;
      windowLabel?: string | null;
      selectionEpoch?: number | null;
      repoGeneration?: number | null;
      generation?: number | null;
    };

/** 工具栏左侧展示的当前仓库与分支摘要 */
export interface ToolbarRepoSummary {
  hasRepo: boolean;
  repoId: string | null;
  repoName: string;
  worktreePath: string | null;
  headLabel: string | null;
  headKind: HeadKind | null;
  operationKind: RepoOperationKind;
  operationLabel: string | null;
  conflictCount: number;
}

/** 与 Activity.svelte 摘要结构对齐的工具栏活动指示器数据 */
export interface ToolbarActivitySummary {
  runningCount: number;
  conflictCount?: number;
  pendingContinueCount?: number;
  failedCount: number;
  completedCount?: number;
  cancelledCount?: number;
  totalCount?: number;
  activeTitle: string | null;
  hasRunning: boolean;
  hasConflict?: boolean;
  hasPendingContinue?: boolean;
  hasFailure: boolean;
}

/** 单个工具栏按钮的可渲染与可访问描述 */
export interface ToolbarButtonDescriptor {
  actionId: string;
  label: string;
  title: string;
  shortcutLabel: string | null;
  enabled: boolean;
  disabledReason: ToolbarActionSkipReason | null;
  disabledHint: string | null;
  inFlight: boolean;
  implemented: boolean;
  plannedWave: string;
  cancellable: boolean;
  testId: string;
}

/** 工具栏动作启用态评估结果 */
export interface ToolbarActionEnablement {
  enabled: boolean;
  implemented: boolean;
  reason: ToolbarActionSkipReason | null;
}

/** 单次同源动作分发附加元数据 */
export interface ToolbarDispatchMeta {
  invocationId?: string | null;
  eventKey?: string | null;
  targetWindowLabel?: string | null;
  currentWindowLabel?: string | null;
  targetRepoId?: string | null;
  expectedSelectionEpoch?: number | null;
  expectedGeneration?: number | null;
  isWindowActive?: boolean;
  contextOverride?: Partial<ActionRuntimeContext>;
  platform?: KeyboardPlatform;
}

/** 单次动作分发结构化结果 */
export interface ToolbarDispatchOutcome {
  actionId: string;
  source: ToolbarActionSource;
  executed: boolean;
  deduplicated: boolean;
  reason?: ToolbarActionSkipReason;
  error?: CommandError;
}

/** 工具栏控制器对外暴露的只读状态快照 */
export interface ToolbarControllerState {
  inFlightActionIds: readonly string[];
  lastDispatch: ToolbarDispatchOutcome | null;
  lastError: CommandError | null;
  dispatchCountByAction: Readonly<Record<string, number>>;
  nativeMenuBound: boolean;
  disposed: boolean;
}

/** 工具栏控制器创建选项 */
export interface ToolbarControllerOptions {
  /** 关联的全局或隔离 ActionsStore（缺省使用全局 actionsStore） */
  actions?: ActionsStore;
  /** 获取当前运行时焦点与仓库上下文（未传入时读取 actionsStore 焦点并回退默认无仓上下文） */
  getContext?: () => ActionRuntimeContext;
  /** 获取当前窗口活动仓库 ID（配置后原生菜单事件在分发前严格校验目标 repoId 防止跨仓串单） */
  getActiveRepoId?: () => string | null;
  /** 获取当前窗口标签（配置后原生菜单事件在分发前严格校验目标 windowLabel 防止跨窗误触发） */
  getWindowLabel?: () => string | null;
  /** 获取当前选择代次 selectionEpoch（与仓库切换代数等价，用于丢弃过期原生菜单事件） */
  getSelectionEpoch?: () => number;
  /** 获取当前仓库切换代数（跨仓或关仓递增，用于丢弃过期原生菜单事件） */
  getRepoGeneration?: () => number;
  /** 判断当前窗口是否为活动窗口（非活动窗口收到原生菜单事件直接丢弃） */
  isWindowActive?: () => boolean;
  /** 可注入事件订阅器（缺省使用 ipc.ts 的 listenCurrentWindowIpcEvent，在 Tauri 运行时优先走当前窗口限定监听，10I P0-11） */
  subscribeEvent?: typeof listenCurrentWindowIpcEvent;
  /** 允许执行的交付波次集合（默认包含 PRODUCTION_DELIVERED_WAVES 与 10E.3） */
  deliveredWaves?: DeliveredWavesOption;
  /** 动态读取交付波次集合（组件 props 变更时实时生效） */
  getDeliveredWaves?: () => DeliveredWavesOption | undefined;
  /** 允许额外执行的单个动作 ID 白名单（未传时在默认/生产波次下自动包含 PRODUCTION_EXTRA_DELIVERED_ACTION_IDS） */
  deliveredActionIds?: ReadonlySet<string> | readonly string[];
  /** 动态读取额外放行的单个动作 ID 白名单 */
  getDeliveredActionIds?: () => ReadonlySet<string> | readonly string[] | undefined;
  /** 同源防双触发时间窗（毫秒，默认 80ms；传入 0 仅保留 in-flight 与 invocationId 幂等） */
  dedupWindowMs?: number;
  /** 可注入时钟函数，供单元测试确定性验证防双触发窗口 */
  now?: () => number;
  /** 快捷键平台覆盖（默认按宿主自动检测） */
  platform?: KeyboardPlatform;
  /** 是否在构造时立即向 actionsStore 注册处理器（默认 true；组件内部可延迟至挂载 $effect 绑定以避免 SSR 污染全局单例） */
  bindStoreImmediately?: boolean;
  /** 打开快速切换仓库入口处理器（绑定至 repo.open_quickly，11A P1-24） */
  onOpenQuickly?: LocalActionHandler;
  /** 打开本地仓库处理器（绑定至 file.open_repo） */
  onOpenRepo?: LocalActionHandler;
  /** 手动刷新仓库处理器（绑定至 repo.refresh） */
  onRefreshRepo?: LocalActionHandler;
  /** 远端 Fetch 处理器（绑定至 remote.fetch，11B R1-P1-03） */
  onFetchRepo?: LocalActionHandler;
  /** 远端 Pull 处理器（绑定至 remote.pull，11B R1-P1-03） */
  onPullRepo?: LocalActionHandler;
  /** 远端 Push 处理器（绑定至 remote.push，11B R1-P1-03） */
  onPushRepo?: LocalActionHandler;
  /** 新建分支处理器（绑定至 branch.new，11C 统一动作管线） */
  onNewBranch?: LocalActionHandler;
  /** 检出分支处理器（绑定至 branch.checkout，11C 统一动作管线） */
  onCheckoutBranch?: LocalActionHandler;
  /** 可选宿主补充能力守卫（用于将 Pull 冲突/Detached、Push/NewBranch Unborn 等额外禁用态同步至菜单与快捷键） */
  isActionAllowedByHost?: (actionId: string) => boolean;
  /** 可选错误操作 ID 有效性校验（返回 false 时拒绝将过期的异步错误写入通用工具栏错误条） */
  isErrorOperationIdValid?: (actionId: string, operationId: string) => boolean;
}

/** 原生菜单事件处理附加校验选项 */
export interface ToolbarNativeMenuEventOptions {
  contextOverride?: Partial<ActionRuntimeContext>;
  currentWindowLabel?: string | null;
  activeRepoId?: string | null;
  expectedSelectionEpoch?: number | null;
  expectedGeneration?: number | null;
  isWindowActive?: boolean;
}

/** 工具栏同源动作控制器接口 */
export interface ToolbarController {
  getState(): ToolbarControllerState;
  getContext(override?: Partial<ActionRuntimeContext>): ActionRuntimeContext;
  getDispatchCount(actionId: string): number;
  isActionInFlight(actionId: string, repoId?: string | null): boolean;
  hasHandler(actionId: string): boolean;
  subscribe(listener: (state: ToolbarControllerState) => void): () => void;
  registerActionHandler(actionId: string, handler: LocalActionHandler): () => void;
  bindActionsStore(store: ActionsStore): () => void;
  evaluateAction(
    actionId: string,
    options?: {
      contextOverride?: Partial<ActionRuntimeContext>;
      enforceFocusScope?: boolean;
      isShortcut?: boolean;
      source?: ToolbarActionSource;
    },
  ): ToolbarActionEnablement;
  getButtonDescriptors(
    options?: {
      contextOverride?: Partial<ActionRuntimeContext>;
      platform?: KeyboardPlatform;
    },
  ): ToolbarButtonDescriptor[];
  dispatch(
    actionId: string,
    source: ToolbarActionSource,
    meta?: ToolbarDispatchMeta,
  ): Promise<ToolbarDispatchOutcome>;
  triggerFromButton(
    actionId: string,
    meta?: ToolbarDispatchMeta,
  ): Promise<ToolbarDispatchOutcome>;
  handleKeyDown(
    event: KeyboardEventLike,
    options?: {
      platform?: KeyboardPlatform;
      contextOverride?: Partial<ActionRuntimeContext>;
    },
  ): Promise<ToolbarDispatchOutcome | null>;
  handleNativeMenuEvent(
    envelope: IpcEventEnvelope<unknown>,
    options?: ToolbarNativeMenuEventOptions,
  ): Promise<ToolbarDispatchOutcome | null>;
  /** 独立的非响应式原生菜单绑定状态查询，避免在 Svelte $effect 中调用 getState() 意外追踪仓库快照（R3-P2-08） */
  isNativeMenuBound?(): boolean;
  bindNativeMenuEvents(actionIds?: readonly string[]): Promise<() => void>;
  /** 清除指定动作在当前仓库作用域的短窗去重记录（W1B-R1-P2-01） */
  clearActionDedup?(actionId: string): void;
  clearError(): void;
  dispose(): void;
}

export const MAX_INVOCATION_TOKENS = 256;

/** 对工具栏错误消息与嵌套错误详情执行统一凭据脱敏（与 Activity.svelte 共享同一脱敏规则） */
export function sanitizeToolbarError(error: CommandError): CommandError {
  return redactCommandError(error);
}

/** 对工具栏任意文本执行统一敏感凭据脱敏（复用 Activity.svelte 同源规则） */
export function redactToolbarText(raw: string): string {
  return redactActivityText(raw);
}

/**
 * 校验异步刷新/重读返回的快照是否仍归属当前活动仓库且未被切仓代数淘汰，
 * 彻底防止 A 仓迟到刷新结果在切到 B 仓后污染 onSnapshotUpdated。
 */
export function shouldAcceptAsyncRepoSnapshot(params: {
  requestedRepoId: string;
  currentRepoId: string | null;
  capturedGeneration: number;
  currentGeneration: number;
  capturedStateVersion?: number;
  receivedSnapshot: RepoSnapshot | null | undefined;
  disposed?: boolean;
}): boolean {
  if (params.disposed === true || !params.receivedSnapshot) {
    return false;
  }
  if (params.currentRepoId !== params.requestedRepoId) {
    return false;
  }
  if (params.currentGeneration !== params.capturedGeneration) {
    return false;
  }
  if (params.receivedSnapshot.repoId !== params.requestedRepoId) {
    return false;
  }
  if (
    params.capturedStateVersion !== undefined &&
    params.receivedSnapshot.stateVersion < params.capturedStateVersion
  ) {
    return false;
  }
  return true;
}

export const TOOLBAR_SHORT_LABELS: Readonly<Record<string, string>> = {
  [TOOLBAR_ACTION_IDS.OPEN_REPO]: 'Open Repo',
  [TOOLBAR_ACTION_IDS.REFRESH]: 'Refresh',
  [TOOLBAR_ACTION_IDS.FETCH]: 'Fetch',
  [TOOLBAR_ACTION_IDS.PULL]: 'Pull',
  [TOOLBAR_ACTION_IDS.PUSH]: 'Push',
  [TOOLBAR_ACTION_IDS.NEW_BRANCH]: 'Branch',
  [TOOLBAR_ACTION_IDS.STASH_SAVE]: 'Stash',
  [TOOLBAR_ACTION_IDS.UNDO]: '撤销',
};

export const TOOLBAR_TEST_IDS: Readonly<Record<string, string>> = {
  [TOOLBAR_ACTION_IDS.OPEN_REPO]: 'toolbar-btn-open-repo',
  [TOOLBAR_ACTION_IDS.REFRESH]: 'toolbar-btn-refresh',
  [TOOLBAR_ACTION_IDS.FETCH]: 'toolbar-btn-fetch',
  [TOOLBAR_ACTION_IDS.PULL]: 'toolbar-btn-pull',
  [TOOLBAR_ACTION_IDS.PUSH]: 'toolbar-btn-push',
  [TOOLBAR_ACTION_IDS.NEW_BRANCH]: 'toolbar-btn-branch',
  [TOOLBAR_ACTION_IDS.STASH_SAVE]: 'toolbar-btn-stash',
  [TOOLBAR_ACTION_IDS.UNDO]: 'toolbar-btn-undo',
};

export const EVENT_ID_TO_ACTION_ID = new Map<string, string>(
  ACTION_CATALOG.map((action) => [action.eventId, action.id]),
);

/** 从仓库工作区路径提取末尾目录名（兼容 POSIX `/` 与 Windows `\` 分隔符） */
export function extractRepoNameFromPath(worktreePath: string): string {
  const trimmed = worktreePath.trim().replace(/[\\/]+$/, '');
  if (trimmed.length === 0) {
    return worktreePath.trim() || 'Repository';
  }
  const segments = trimmed.split(/[\\/]/).filter((part) => part.length > 0);
  return segments[segments.length - 1] ?? trimmed;
}

/** 将仓库快照汇总为工具栏左侧展示的分支/状态摘要 */
export function buildToolbarRepoSummary(
  snapshot: RepoSnapshot | null,
): ToolbarRepoSummary {
  if (snapshot === null) {
    return {
      hasRepo: false,
      repoId: null,
      repoName: 'No Repository Open',
      worktreePath: null,
      headLabel: null,
      headKind: null,
      operationKind: 'None',
      operationLabel: null,
      conflictCount: 0,
    };
  }

  const shortOid =
    snapshot.headOid && snapshot.headOid.trim().length > 0
      ? snapshot.headOid.trim().slice(0, 7)
      : null;

  let headLabel: string;
  switch (snapshot.headKind) {
    case 'Normal':
      headLabel = snapshot.headBranch ?? shortOid ?? 'HEAD';
      break;
    case 'Unborn':
      headLabel = `Unborn (${snapshot.headBranch ?? 'main'})`;
      break;
    case 'Detached':
      headLabel = shortOid ? `Detached @ ${shortOid}` : 'Detached HEAD';
      break;
  }

  let operationLabel: string | null = null;
  switch (snapshot.operationKind) {
    case 'Merging':
      operationLabel = 'Merging';
      break;
    case 'Rebasing':
      operationLabel = 'Rebasing';
      break;
    case 'CherryPicking':
      operationLabel = 'Cherry-picking';
      break;
    case 'Reverting':
      operationLabel = 'Reverting';
      break;
    case 'None':
      operationLabel = null;
      break;
  }

  return {
    hasRepo: true,
    repoId: snapshot.repoId,
    repoName: extractRepoNameFromPath(snapshot.worktreePath),
    worktreePath: snapshot.worktreePath,
    headLabel,
    headKind: snapshot.headKind,
    operationKind: snapshot.operationKind,
    operationLabel,
    conflictCount: Math.max(0, snapshot.conflictCount),
  };
}

/**
 * 将含斜杠的分支或引用名按最后一个 `/` 拆分为前缀与末段（末段保留前导 `/`）：
 * 在顶栏宽度受限时优先压缩前缀并尽量保留末段（如 feature/login、feature/browse）清晰可辨。
 */
export function splitSlashedBranchDisplay(
  raw: string,
): { prefix: string; leaf: string } | null {
  const lastSlash = raw.lastIndexOf('/');
  if (lastSlash <= 0 || lastSlash >= raw.length - 1) {
    return null;
  }
  return {
    prefix: raw.slice(0, lastSlash),
    leaf: raw.slice(lastSlash),
  };
}

/** 读取动作在当前平台下的归一化快捷键展示文案 */
export function formatToolbarShortcutLabel(
  action: ActionDefinition,
  platform: KeyboardPlatform = detectKeyboardPlatform(),
): string | null {
  const raw = platform === 'macos' ? action.macosShortcut : action.windowsShortcut;
  if (!raw) {
    return null;
  }
  const normalized = normalizeShortcut(raw);
  return normalized.length > 0 ? normalized : null;
}
