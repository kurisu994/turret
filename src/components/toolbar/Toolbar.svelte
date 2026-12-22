<script module lang="ts">
  // 顶部工具栏纯控制器、同源动作分发路由（工具栏按钮 / 快捷键 / 原生菜单统一入口）与防双触发模块
  import {
    ACTION_CATALOG,
    PRODUCTION_EXTRA_DELIVERED_ACTION_IDS,
    TAURI_ACTION_EVENT_NAME,
    evaluateTextInputFocusGuard,
    getActionById,
    isActionStagedChangesSatisfied,
    normalizeShortcut,
    type ActionDefinition,
    type ActionRuntimeContext,
  } from '$lib/actions';
  import {
    IPC_COMMANDS,
    invokeCommand,
    listenCurrentWindowIpcEvent,
    normalizeCommandError,
    windowFocusOrOpenRepo,
    type CommandError,
    type HeadKind,
    type IpcEventEnvelope,
    type RepoOperationKind,
    type RepoSnapshot,
    type UnlistenFn,
    type WindowFocusRequest,
    type WindowFocusResponse,
  } from '$lib/ipc';
  import {
    CURRENT_DELIVERED_WAVES,
    PRODUCTION_DELIVERED_WAVES,
    actionsStore,
    shouldInterceptShortcut,
    type ActionsStore,
    type LocalActionHandler,
  } from '$stores/actions.svelte';
  import {
    detectKeyboardPlatform,
    formatKeyboardInputShortcut,
    type DeliveredWavesOption,
    type KeyboardEventLike,
    type KeyboardPlatform,
  } from '$stores/focus.svelte';
  import {
    redactActivityText,
    redactCommandError,
  } from './Activity.svelte';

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
    failedCount: number;
    completedCount?: number;
    cancelledCount?: number;
    totalCount?: number;
    activeTitle: string | null;
    hasRunning: boolean;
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
    isActionInFlight(actionId: string): boolean;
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
    bindNativeMenuEvents(actionIds?: readonly string[]): Promise<() => void>;
    clearError(): void;
    dispose(): void;
  }

  const MAX_INVOCATION_TOKENS = 256;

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

  const TOOLBAR_SHORT_LABELS: Readonly<Record<string, string>> = {
    [TOOLBAR_ACTION_IDS.OPEN_REPO]: 'Open Repo',
    [TOOLBAR_ACTION_IDS.REFRESH]: 'Refresh',
    [TOOLBAR_ACTION_IDS.FETCH]: 'Fetch',
    [TOOLBAR_ACTION_IDS.PULL]: 'Pull',
    [TOOLBAR_ACTION_IDS.PUSH]: 'Push',
    [TOOLBAR_ACTION_IDS.NEW_BRANCH]: 'Branch',
    [TOOLBAR_ACTION_IDS.STASH_SAVE]: 'Stash',
  };

  const TOOLBAR_TEST_IDS: Readonly<Record<string, string>> = {
    [TOOLBAR_ACTION_IDS.OPEN_REPO]: 'toolbar-btn-open-repo',
    [TOOLBAR_ACTION_IDS.REFRESH]: 'toolbar-btn-refresh',
    [TOOLBAR_ACTION_IDS.FETCH]: 'toolbar-btn-fetch',
    [TOOLBAR_ACTION_IDS.PULL]: 'toolbar-btn-pull',
    [TOOLBAR_ACTION_IDS.PUSH]: 'toolbar-btn-push',
    [TOOLBAR_ACTION_IDS.NEW_BRANCH]: 'toolbar-btn-branch',
    [TOOLBAR_ACTION_IDS.STASH_SAVE]: 'toolbar-btn-stash',
  };

  const EVENT_ID_TO_ACTION_ID = new Map<string, string>(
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

  function resolveWaveSet(option: DeliveredWavesOption | undefined): ReadonlySet<string> | null {
    if (option === 'all') {
      return null;
    }
    if (option === 'current_baseline') {
      return CURRENT_DELIVERED_WAVES;
    }
    if (option === undefined) {
      return TOOLBAR_DELIVERED_WAVES;
    }
    return new Set<string>(option);
  }

  /** 解析与波次选项配套的精准已交付动作 ID 白名单（仅在默认或生产波次下自动放行 repo.open_quickly，绝不污染 10P 基线或误开 11B.1 其他动作） */
  function resolveExtraDeliveredActionIds(
    option: DeliveredWavesOption | undefined,
    explicitIds?: ReadonlySet<string> | readonly string[],
  ): ReadonlySet<string> | null {
    if (explicitIds !== undefined) {
      return explicitIds instanceof Set ? explicitIds : new Set<string>(explicitIds);
    }
    if (
      option === undefined ||
      option === PRODUCTION_DELIVERED_WAVES ||
      option === TOOLBAR_DELIVERED_WAVES
    ) {
      return PRODUCTION_EXTRA_DELIVERED_ACTION_IDS;
    }
    return null;
  }

  function matchesActionFocusScope(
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
   * 评估指定动作在当前焦点、仓库状态、忙碌状态与交付波次下的启用/禁用结论：
   * 严格复用 ACTION_CATALOG 的 enabledWhen / focusScopes / textInputPriority，
   * 并经 evaluateTextInputFocusGuard 统一 keyboard 与 native_menu 文本输入焦点保护规则（10F P0-07）。
   */
  export function evaluateToolbarActionEnablement(
    actionId: string,
    ctx: ActionRuntimeContext,
    options?: {
      deliveredWaves?: DeliveredWavesOption;
      deliveredActionIds?: ReadonlySet<string> | readonly string[];
      inFlightActionIds?: ReadonlySet<string>;
      hasHandler?: boolean;
      enforceFocusScope?: boolean;
      isShortcut?: boolean;
      source?: ToolbarActionSource;
    },
  ): ToolbarActionEnablement {
    const action = getActionById(actionId);
    if (!action) {
      return { enabled: false, implemented: false, reason: 'not_found' };
    }

    const allowedWaves = resolveWaveSet(options?.deliveredWaves);
    const extraActionIds = resolveExtraDeliveredActionIds(
      options?.deliveredWaves,
      options?.deliveredActionIds,
    );
    const implemented =
      allowedWaves === null ||
      allowedWaves.has(action.implementedInWave) ||
      (extraActionIds !== null && extraActionIds.has(action.id));

    const effectiveSource: ToolbarActionSource =
      options?.source ?? (options?.isShortcut ? 'keyboard' : 'toolbar_button');
    const focusGuard = evaluateTextInputFocusGuard(
      action,
      ctx.isTextInputFocused,
      effectiveSource,
    );
    if (focusGuard !== 'allow') {
      return { enabled: false, implemented, reason: focusGuard };
    }

    if (
      (options?.enforceFocusScope ?? true) &&
      !matchesActionFocusScope(action, ctx)
    ) {
      return { enabled: false, implemented, reason: 'scope_mismatch' };
    }

    if (!implemented) {
      return { enabled: false, implemented: false, reason: 'not_implemented' };
    }

    if (options?.inFlightActionIds?.has(action.id)) {
      return { enabled: false, implemented: true, reason: 'in_flight' };
    }

    const rule = action.enabledWhen;
    if (rule.disabledDuringBusy && ctx.isBusy) {
      return { enabled: false, implemented: true, reason: 'busy' };
    }
    if (rule.requiresRepo && !ctx.hasRepo) {
      return { enabled: false, implemented: true, reason: 'no_repo' };
    }
    if (rule.requiresNonEmptySelection && !ctx.hasSelection) {
      return { enabled: false, implemented: true, reason: 'no_selection' };
    }
    if (!isActionStagedChangesSatisfied(action, ctx)) {
      return { enabled: false, implemented: true, reason: 'no_staged_changes' };
    }
    if (rule.requiresUnstagedChanges && !ctx.hasUnstagedChanges) {
      return { enabled: false, implemented: true, reason: 'no_unstaged_changes' };
    }
    if (rule.requiresActiveOperation && !ctx.hasActiveOperation) {
      return { enabled: false, implemented: true, reason: 'no_active_operation' };
    }
    if (rule.requiresUpstream && !ctx.hasUpstream) {
      return { enabled: false, implemented: true, reason: 'no_upstream' };
    }

    if (options?.hasHandler === false) {
      return { enabled: false, implemented: true, reason: 'no_handler' };
    }

    return { enabled: true, implemented: true, reason: null };
  }

  /** 将禁用原因转为面向用户与辅助技术的中文提示文案 */
  export function describeToolbarDisableReason(
    action: ActionDefinition,
    reason: ToolbarActionSkipReason | null,
  ): string | null {
    switch (reason) {
      case null:
        return null;
      case 'not_implemented':
        return `未接入（计划波次 ${action.implementedInWave}）`;
      case 'no_handler':
        return '当前未绑定动作处理器';
      case 'no_repo':
        return '请先打开本地仓库';
      case 'busy':
        return '仓库正在执行其他操作，请稍候';
      case 'in_flight':
        return '当前操作正在执行中，请勿重复触发';
      case 'no_selection':
        return '请先选择目标条目';
      case 'no_staged_changes':
        return '当前没有已暂存变更';
      case 'no_unstaged_changes':
        return '当前没有未暂存变更';
      case 'no_active_operation':
        return '当前没有进行中的合并或变基流程';
      case 'no_upstream':
        return '当前分支尚未配置上游远端跟踪分支';
      case 'scope_mismatch':
        return '当前焦点区域不支持此操作';
      case 'disabled_in_text_input':
      case 'yielded_to_text_input':
        return '文本输入聚焦期间不可触发此快捷键';
      case 'deduplicated':
        return '重复触发已忽略';
      case 'inactive_window':
        return '当前窗口非活动状态，菜单事件已忽略';
      case 'window_mismatch':
        return '目标窗口与当前窗口不匹配，菜单事件已丢弃';
      case 'repo_mismatch':
        return '目标仓库与当前活动仓库不一致，事件已丢弃';
      case 'stale_generation':
        return '仓库上下文已切换，过期事件已丢弃';
      case 'capability_disabled':
        return '当前仓库状态下不可执行此操作';
      case 'not_found':
        return '未注册的动作';
      case 'handler_error':
        return '操作执行失败';
      case 'disposed':
        return '控制器已销毁';
    }
  }

  /** 构建顶部工具栏全部按钮的可渲染状态列表 */
  export function buildToolbarButtonDescriptors(
    ctx: ActionRuntimeContext,
    options?: {
      deliveredWaves?: DeliveredWavesOption;
      deliveredActionIds?: ReadonlySet<string> | readonly string[];
      inFlightActionIds?: ReadonlySet<string>;
      hasHandler?: (actionId: string) => boolean;
      platform?: KeyboardPlatform;
      actionIds?: readonly string[];
    },
  ): ToolbarButtonDescriptor[] {
    const platform = options?.platform ?? detectKeyboardPlatform();
    const actionIds = options?.actionIds ?? TOOLBAR_DISPLAY_ACTION_ORDER;
    const descriptors: ToolbarButtonDescriptor[] = [];

    for (const actionId of actionIds) {
      const action = getActionById(actionId);
      if (!action) {
        continue;
      }
      const evalResult = evaluateToolbarActionEnablement(actionId, ctx, {
        deliveredWaves: options?.deliveredWaves,
        deliveredActionIds: options?.deliveredActionIds,
        inFlightActionIds: options?.inFlightActionIds,
        hasHandler: options?.hasHandler ? options.hasHandler(actionId) : undefined,
        enforceFocusScope: true,
        isShortcut: false,
      });
      const shortcutLabel = formatToolbarShortcutLabel(action, platform);
      const disabledHint = describeToolbarDisableReason(action, evalResult.reason);
      const baseTitle = shortcutLabel
        ? `${action.title} (${shortcutLabel})`
        : action.title;

      descriptors.push({
        actionId: action.id,
        label: TOOLBAR_SHORT_LABELS[action.id] ?? action.title,
        title: disabledHint ? `${baseTitle} — ${disabledHint}` : baseTitle,
        shortcutLabel,
        enabled: evalResult.enabled,
        disabledReason: evalResult.reason,
        disabledHint,
        inFlight: options?.inFlightActionIds?.has(action.id) ?? false,
        implemented: evalResult.implemented,
        plannedWave: action.implementedInWave,
        cancellable: action.cancellable,
        testId: TOOLBAR_TEST_IDS[action.id] ?? `toolbar-btn-${action.id}`,
      });
    }

    return descriptors;
  }

  /**
   * 从 Tauri 原生菜单事件信封中解析标准 actionId、repoId、invocationId、windowLabel 与 selectionEpoch：
   * 同时支持全局 `turret:action`（载荷为 `{ actionId, repoId, invocationId, windowLabel?, selectionEpoch? }` 或纯字符串）
   * 与动作专属 `action.eventId`。
   */
  export function parseNativeMenuActionPayload(
    eventName: string,
    payload: unknown,
  ): {
    actionId: string;
    repoId: string | null;
    invocationId: string | null;
    windowLabel: string | null;
    selectionEpoch: number | null;
  } | null {
    let actionId: string | null = null;
    let repoId: string | null = null;
    let invocationId: string | null = null;
    let windowLabel: string | null = null;
    let selectionEpoch: number | null = null;

    if (typeof payload === 'string' && payload.trim().length > 0) {
      actionId = payload.trim();
    } else if (payload !== null && typeof payload === 'object') {
      const rawActionId = Reflect.get(payload, 'actionId');
      if (typeof rawActionId === 'string' && rawActionId.trim().length > 0) {
        actionId = rawActionId.trim();
      }
      const rawRepoId = Reflect.get(payload, 'repoId');
      if (typeof rawRepoId === 'string' && rawRepoId.trim().length > 0) {
        repoId = rawRepoId.trim();
      }
      const rawInvocationId = Reflect.get(payload, 'invocationId');
      if (typeof rawInvocationId === 'string' && rawInvocationId.trim().length > 0) {
        invocationId = rawInvocationId.trim();
      }
      const rawWindowLabel = Reflect.get(payload, 'windowLabel');
      if (typeof rawWindowLabel === 'string' && rawWindowLabel.trim().length > 0) {
        windowLabel = rawWindowLabel.trim();
      }
      const rawSelectionEpoch = Reflect.get(payload, 'selectionEpoch');
      if (typeof rawSelectionEpoch === 'number' && Number.isSafeInteger(rawSelectionEpoch)) {
        selectionEpoch = rawSelectionEpoch;
      }
    }

    if (actionId === null && eventName !== TAURI_ACTION_EVENT_NAME) {
      const mapped = EVENT_ID_TO_ACTION_ID.get(eventName);
      if (mapped) {
        actionId = mapped;
      }
    }

    if (actionId === null || !getActionById(actionId)) {
      return null;
    }

    return {
      actionId,
      repoId,
      invocationId,
      windowLabel,
      selectionEpoch,
    };
  }

  function extractPayloadRepoGeneration(payload: unknown): number | null {
    if (payload === null || typeof payload !== 'object') {
      return null;
    }
    const rawSelectionEpoch = Reflect.get(payload, 'selectionEpoch');
    if (typeof rawSelectionEpoch === 'number' && Number.isSafeInteger(rawSelectionEpoch)) {
      return rawSelectionEpoch;
    }
    const rawRepoGen = Reflect.get(payload, 'repoGeneration');
    if (typeof rawRepoGen === 'number' && Number.isSafeInteger(rawRepoGen)) {
      return rawRepoGen;
    }
    const rawGen = Reflect.get(payload, 'generation');
    if (typeof rawGen === 'number' && Number.isSafeInteger(rawGen)) {
      return rawGen;
    }
    return null;
  }

  /**
   * 创建工具栏同源动作控制器：
   * - 工具栏按钮、快捷键与原生菜单事件全部收口至同一分发器与同一套 actionsStore 处理器；
   * - 结合显式 invocationId 幂等、短窗跨入口防重与在途 in-flight 互斥三重保护，确保单次交互绝不双触发；
   * - 严格按 ACTION_CATALOG 校验焦点作用域、文本输入优先级、是否有仓库与忙碌状态。
   */
  export function createToolbarController(
    options: ToolbarControllerOptions = {},
  ): ToolbarController {
    let linkedActions: ActionsStore = options.actions ?? actionsStore;
    const getEffectiveDeliveredWaves = (): DeliveredWavesOption | undefined =>
      options.getDeliveredWaves ? options.getDeliveredWaves() : options.deliveredWaves;
    const getEffectiveDeliveredActionIds = ():
      | ReadonlySet<string>
      | readonly string[]
      | undefined =>
      options.getDeliveredActionIds
        ? options.getDeliveredActionIds()
        : options.deliveredActionIds;
    const dedupWindowMs = Math.max(0, options.dedupWindowMs ?? DEFAULT_DEDUP_WINDOW_MS);
    const now = options.now ?? (() => Date.now());
    const defaultPlatform = options.platform;
    const subscribeEventFn = options.subscribeEvent ?? listenCurrentWindowIpcEvent;
    let storeBindingActive = options.bindStoreImmediately ?? true;

    const coreHandlers = new Map<string, LocalActionHandler>();
    const wrappedHandlers = new Map<string, LocalActionHandler>();
    const actionsStoreUnregisters = new Map<string, () => void>();
    const inFlightActions = new Set<string>();
    // 一次性同步交接令牌：仅允许 dispatch -> linkedActions.dispatchAction 同步入口消费一次，
    // 绝不覆盖异步 await 周期，防止异步期间外部 dispatchAction 绕过 in-flight 互斥锁。
    const pendingControllerHandoff = new Map<string, symbol>();
    const recentExecutions = new Map<
      string,
      { atMs: number; source: ToolbarActionSource }
    >();
    const seenInvocationTokens = new Set<string>();
    const invocationTokenQueue: string[] = [];
    const dispatchCountByAction = new Map<string, number>();
    const listeners = new Set<(state: ToolbarControllerState) => void>();

    let nativeMenuUnlistens: UnlistenFn[] = [];
    let nativeMenuBound = false;
    let nativeMenuBindingGeneration = 0;
    let lastDispatch: ToolbarDispatchOutcome | null = null;
    let lastError: CommandError | null = null;
    let disposed = false;

    function getContext(override?: Partial<ActionRuntimeContext>): ActionRuntimeContext {
      const base: ActionRuntimeContext = options.getContext
        ? options.getContext()
        : {
            focusScope: linkedActions.activeFocusScope,
            isTextInputFocused: linkedActions.isTextInputFocused,
            hasRepo: false,
            hasSelection: false,
            hasStagedChanges: false,
            hasUnstagedChanges: false,
            hasActiveOperation: false,
            hasUpstream: false,
            isBusy: false,
          };
      return override ? { ...base, ...override } : base;
    }

    function buildState(): ToolbarControllerState {
      const counts: Record<string, number> = {};
      for (const [id, count] of dispatchCountByAction.entries()) {
        counts[id] = count;
      }
      return {
        inFlightActionIds: [...inFlightActions],
        lastDispatch,
        lastError,
        dispatchCountByAction: counts,
        nativeMenuBound,
        disposed,
      };
    }

    function notify(): void {
      const snapshot = buildState();
      for (const listener of [...listeners]) {
        listener(snapshot);
      }
    }

    function recordInvocationToken(token: string): void {
      if (seenInvocationTokens.has(token)) {
        return;
      }
      seenInvocationTokens.add(token);
      invocationTokenQueue.push(token);
      while (invocationTokenQueue.length > MAX_INVOCATION_TOKENS) {
        const evicted = invocationTokenQueue.shift();
        if (evicted !== undefined) {
          seenInvocationTokens.delete(evicted);
        }
      }
    }

    function isDuplicateTrigger(
      actionId: string,
      invocationToken: string | null,
      timestampMs: number,
    ): 'in_flight' | 'deduplicated' | null {
      if (inFlightActions.has(actionId)) {
        return 'in_flight';
      }
      if (invocationToken !== null && seenInvocationTokens.has(invocationToken)) {
        return 'deduplicated';
      }
      if (dedupWindowMs > 0) {
        const recent = recentExecutions.get(actionId);
        if (recent !== undefined && timestampMs - recent.atMs >= 0 && timestampMs - recent.atMs <= dedupWindowMs) {
          return 'deduplicated';
        }
      }
      return null;
    }

    function registerActionHandler(
      actionId: string,
      handler: LocalActionHandler,
    ): () => void {
      if (disposed) {
        return () => {};
      }

      // 替换旧处理器前先注销 actionsStore 中对应条目，避免多份并存
      actionsStoreUnregisters.get(actionId)?.();
      actionsStoreUnregisters.delete(actionId);
      coreHandlers.set(actionId, handler);

      // 注册到 actionsStore 的同源包装器：无论从外部 actionsStore.dispatchAction 直接进入，
      // 还是经本控制器 dispatch 进入，均共用同一去重与 in-flight 保护且仅执行核心业务一次。
      const wrappedForActionsStore: LocalActionHandler = async (ctx) => {
        if (disposed) {
          return;
        }
        const activeHandoff = pendingControllerHandoff.get(actionId);
        if (activeHandoff !== undefined) {
          // 同步入口立刻消费一次性豁免令牌，不再覆盖整个 await 周期
          pendingControllerHandoff.delete(actionId);
          await handler(ctx);
          return;
        }

        const currentMs = now();
        const dup = isDuplicateTrigger(actionId, null, currentMs);
        if (dup !== null) {
          return;
        }

        inFlightActions.add(actionId);
        recentExecutions.set(actionId, { atMs: currentMs, source: 'programmatic' });
        lastError = null;
        notify();

        try {
          await handler(ctx);
          dispatchCountByAction.set(
            actionId,
            (dispatchCountByAction.get(actionId) ?? 0) + 1,
          );
          lastDispatch = {
            actionId,
            source: 'programmatic',
            executed: true,
            deduplicated: false,
          };
        } catch (err) {
          lastError = sanitizeToolbarError(normalizeCommandError(err));
          lastDispatch = {
            actionId,
            source: 'programmatic',
            executed: false,
            deduplicated: false,
            reason: 'handler_error',
            error: lastError,
          };
          throw err;
        } finally {
          inFlightActions.delete(actionId);
          notify();
        }
      };

      wrappedHandlers.set(actionId, wrappedForActionsStore);
      if (storeBindingActive) {
        const unregisterStore = linkedActions.registerHandler(
          actionId,
          wrappedForActionsStore,
        );
        actionsStoreUnregisters.set(actionId, unregisterStore);
      }

      return () => {
        if (coreHandlers.get(actionId) === handler) {
          coreHandlers.delete(actionId);
          wrappedHandlers.delete(actionId);
          actionsStoreUnregisters.get(actionId)?.();
          actionsStoreUnregisters.delete(actionId);
        }
      };
    }

    /** 将本控制器全部已注册处理器绑定到指定 actionsStore，返回幂等解绑函数（供组件挂载/卸载使用） */
    function bindActionsStore(store: ActionsStore): () => void {
      if (disposed) {
        return () => {};
      }
      for (const unregister of actionsStoreUnregisters.values()) {
        unregister();
      }
      actionsStoreUnregisters.clear();

      linkedActions = store;
      storeBindingActive = true;

      const localUnregisters: Array<() => void> = [];
      for (const [actionId, wrapped] of wrappedHandlers.entries()) {
        const unreg = store.registerHandler(actionId, wrapped);
        actionsStoreUnregisters.set(actionId, unreg);
        localUnregisters.push(unreg);
      }

      let released = false;
      return () => {
        if (released) {
          return;
        }
        released = true;
        for (const unreg of localUnregisters) {
          unreg();
        }
        if (linkedActions === store) {
          actionsStoreUnregisters.clear();
          storeBindingActive = false;
        }
      };
    }

    if (options.onOpenQuickly) {
      registerActionHandler(TOOLBAR_ACTION_IDS.OPEN_QUICKLY, options.onOpenQuickly);
    }
    if (options.onOpenRepo) {
      registerActionHandler(TOOLBAR_ACTION_IDS.OPEN_REPO, options.onOpenRepo);
    }
    if (options.onRefreshRepo) {
      registerActionHandler(TOOLBAR_ACTION_IDS.REFRESH, options.onRefreshRepo);
    }
    if (options.onFetchRepo) {
      registerActionHandler(TOOLBAR_ACTION_IDS.FETCH, options.onFetchRepo);
    }
    if (options.onPullRepo) {
      registerActionHandler(TOOLBAR_ACTION_IDS.PULL, options.onPullRepo);
    }
    if (options.onPushRepo) {
      registerActionHandler(TOOLBAR_ACTION_IDS.PUSH, options.onPushRepo);
    }
    if (options.onNewBranch) {
      registerActionHandler(TOOLBAR_ACTION_IDS.NEW_BRANCH, options.onNewBranch);
    }
    if (options.onCheckoutBranch) {
      registerActionHandler(
        TOOLBAR_ACTION_IDS.CHECKOUT_BRANCH,
        options.onCheckoutBranch,
      );
    }

    function hasHandler(actionId: string): boolean {
      return coreHandlers.has(actionId) || linkedActions.hasHandler(actionId);
    }

    function applyHostCapabilityGuard(
      actionId: string,
      base: ToolbarActionEnablement,
    ): ToolbarActionEnablement {
      if (
        base.enabled &&
        options.isActionAllowedByHost !== undefined &&
        !options.isActionAllowedByHost(actionId)
      ) {
        return {
          enabled: false,
          implemented: base.implemented,
          reason: 'capability_disabled',
        };
      }
      return base;
    }

    function evaluateAction(
      actionId: string,
      evalOpts?: {
        contextOverride?: Partial<ActionRuntimeContext>;
        enforceFocusScope?: boolean;
        isShortcut?: boolean;
        source?: ToolbarActionSource;
      },
    ): ToolbarActionEnablement {
      const ctx = getContext(evalOpts?.contextOverride);
      return applyHostCapabilityGuard(
        actionId,
        evaluateToolbarActionEnablement(actionId, ctx, {
          deliveredWaves: getEffectiveDeliveredWaves(),
          deliveredActionIds: getEffectiveDeliveredActionIds(),
          inFlightActionIds: inFlightActions,
          hasHandler: hasHandler(actionId),
          enforceFocusScope: evalOpts?.enforceFocusScope ?? true,
          isShortcut: evalOpts?.isShortcut ?? false,
          source: evalOpts?.source,
        }),
      );
    }

    function getButtonDescriptors(
      descOpts?: {
        contextOverride?: Partial<ActionRuntimeContext>;
        platform?: KeyboardPlatform;
      },
    ): ToolbarButtonDescriptor[] {
      const ctx = getContext(descOpts?.contextOverride);
      return buildToolbarButtonDescriptors(ctx, {
        deliveredWaves: getEffectiveDeliveredWaves(),
        deliveredActionIds: getEffectiveDeliveredActionIds(),
        inFlightActionIds: inFlightActions,
        hasHandler,
        platform: descOpts?.platform ?? defaultPlatform,
      });
    }

    async function dispatch(
      actionId: string,
      source: ToolbarActionSource,
      meta?: ToolbarDispatchMeta,
    ): Promise<ToolbarDispatchOutcome> {
      if (disposed) {
        return {
          actionId,
          source,
          executed: false,
          deduplicated: false,
          reason: 'disposed',
        };
      }

      const currentMs = now();
      const invocationToken =
        meta?.invocationId && meta.invocationId.trim().length > 0
          ? `inv:${actionId}:${meta.invocationId.trim()}`
          : meta?.eventKey && meta.eventKey.trim().length > 0
            ? `evt:${actionId}:${meta.eventKey.trim()}`
            : null;

      // 原生菜单定向窗口标签、活动窗口、跨仓与选择代次前置守卫（10F P0-07）
      if (source === 'native_menu') {
        const targetWindowLabel =
          typeof meta?.targetWindowLabel === 'string' &&
          meta.targetWindowLabel.trim().length > 0
            ? meta.targetWindowLabel.trim()
            : null;
        if (targetWindowLabel !== null) {
          const currentWindowLabel =
            meta?.currentWindowLabel !== undefined
              ? meta.currentWindowLabel
              : options.getWindowLabel
                ? options.getWindowLabel()
                : null;
          if (
            typeof currentWindowLabel === 'string' &&
            currentWindowLabel.trim().length > 0 &&
            currentWindowLabel.trim() !== targetWindowLabel
          ) {
            const windowMismatchOutcome: ToolbarDispatchOutcome = {
              actionId,
              source,
              executed: false,
              deduplicated: false,
              reason: 'window_mismatch',
            };
            lastDispatch = windowMismatchOutcome;
            notify();
            return windowMismatchOutcome;
          }
        }

        const windowActive =
          meta?.isWindowActive ?? (options.isWindowActive ? options.isWindowActive() : true);
        if (!windowActive) {
          const inactiveOutcome: ToolbarDispatchOutcome = {
            actionId,
            source,
            executed: false,
            deduplicated: false,
            reason: 'inactive_window',
          };
          lastDispatch = inactiveOutcome;
          notify();
          return inactiveOutcome;
        }
        if (
          options.getActiveRepoId &&
          meta?.targetRepoId !== undefined &&
          meta.targetRepoId !== null
        ) {
          const currentRepoId = options.getActiveRepoId();
          if (currentRepoId !== meta.targetRepoId) {
            const mismatchOutcome: ToolbarDispatchOutcome = {
              actionId,
              source,
              executed: false,
              deduplicated: false,
              reason: 'repo_mismatch',
            };
            lastDispatch = mismatchOutcome;
            notify();
            return mismatchOutcome;
          }
        }
        const expectedEpoch =
          meta?.expectedSelectionEpoch ?? meta?.expectedGeneration ?? null;
        const currentEpochGetter =
          options.getSelectionEpoch ?? options.getRepoGeneration;
        if (currentEpochGetter !== undefined && expectedEpoch !== null) {
          const currentGen = currentEpochGetter();
          if (currentGen !== expectedEpoch) {
            const staleOutcome: ToolbarDispatchOutcome = {
              actionId,
              source,
              executed: false,
              deduplicated: false,
              reason: 'stale_generation',
            };
            lastDispatch = staleOutcome;
            notify();
            return staleOutcome;
          }
        }
      }

      // 优先执行幂等与短窗防双触发守卫（即使因时间窗或 in-flight 被拦截，也必须立即登记 invocationToken，
      // 彻底杜绝 0ms 键盘 + 10ms 全局菜单(被短窗拦截) + 100ms 专属菜单(同 invocationId) 二次执行）
      const duplicateReason = isDuplicateTrigger(actionId, invocationToken, currentMs);
      if (duplicateReason !== null) {
        if (invocationToken !== null) {
          recordInvocationToken(invocationToken);
        }
        const dedupOutcome: ToolbarDispatchOutcome = {
          actionId,
          source,
          executed: false,
          deduplicated: true,
          reason: duplicateReason,
        };
        lastDispatch = dedupOutcome;
        notify();
        return dedupOutcome;
      }

      const ctx = getContext(meta?.contextOverride);
      const actionDef = getActionById(actionId);
      // 原生菜单栏点击不依赖单面板焦点（非选区动作与 menu.sync 启用规则严格同源），文本输入保护仍由 evaluateTextInputFocusGuard 无条件执行
      const enforceFocusScope =
        source === 'native_menu' &&
        actionDef !== undefined &&
        actionDef.enabledWhen.requiresNonEmptySelection !== true
          ? false
          : true;
      const enablement = applyHostCapabilityGuard(
        actionId,
        evaluateToolbarActionEnablement(actionId, ctx, {
          deliveredWaves: getEffectiveDeliveredWaves(),
          deliveredActionIds: getEffectiveDeliveredActionIds(),
          inFlightActionIds: inFlightActions,
          hasHandler: hasHandler(actionId),
          enforceFocusScope,
          source,
          isShortcut: source === 'keyboard',
        }),
      );

      if (!enablement.enabled) {
        const skippedOutcome: ToolbarDispatchOutcome = {
          actionId,
          source,
          executed: false,
          deduplicated: false,
          reason: enablement.reason ?? 'not_implemented',
        };
        lastDispatch = skippedOutcome;
        notify();
        return skippedOutcome;
      }

      if (invocationToken !== null) {
        recordInvocationToken(invocationToken);
      }
      inFlightActions.add(actionId);
      recentExecutions.set(actionId, { atMs: currentMs, source });
      lastError = null;
      notify();

      try {
        // 当底层 actionsStore 已放行该动作波次且有处理器时，严格委托 actionsStore.dispatchAction 同源分发；
        // 使用一次性同步交接令牌，绝不在 await 期间豁免外部并发分发。
        if (linkedActions.canExecute(actionId, ctx)) {
          const handoffToken = Symbol(`toolbar-handoff:${actionId}`);
          pendingControllerHandoff.set(actionId, handoffToken);
          try {
            const storeResult = await linkedActions.dispatchAction(actionId, ctx);
            if (!storeResult.executed) {
              const failedError = storeResult.error
                ? sanitizeToolbarError(storeResult.error)
                : undefined;
              if (failedError) {
                lastError = failedError;
              }
              const failedOutcome: ToolbarDispatchOutcome = {
                actionId,
                source,
                executed: false,
                deduplicated: false,
                reason:
                  storeResult.reason === 'handler_error'
                    ? 'handler_error'
                    : storeResult.reason === 'no_handler'
                      ? 'no_handler'
                      : 'not_implemented',
                error: failedError,
              };
              lastDispatch = failedOutcome;
              return failedOutcome;
            }
          } finally {
            if (pendingControllerHandoff.get(actionId) === handoffToken) {
              pendingControllerHandoff.delete(actionId);
            }
          }
        } else {
          // 11B 扩展动作（如 view.history / window.bookmarks / repo.amend_toggle / remote.*）及仅改说明 Amend 下的 repo.commit / composer.ai_generate
          // 已通过上方 evaluateToolbarActionEnablement 完整门禁；优先执行控制器核心处理器，否则回退调用 actionsStore 已注册处理器保持同源。
          const coreHandler = coreHandlers.get(actionId);
          if (coreHandler) {
            await coreHandler(ctx);
          } else {
            const storeHandler = linkedActions.getHandler(actionId);
            if (!storeHandler) {
              const noHandlerOutcome: ToolbarDispatchOutcome = {
                actionId,
                source,
                executed: false,
                deduplicated: false,
                reason: 'no_handler',
              };
              lastDispatch = noHandlerOutcome;
              return noHandlerOutcome;
            }
            const handoffToken = Symbol(`toolbar-handoff:${actionId}`);
            pendingControllerHandoff.set(actionId, handoffToken);
            try {
              await storeHandler(ctx);
            } finally {
              if (pendingControllerHandoff.get(actionId) === handoffToken) {
                pendingControllerHandoff.delete(actionId);
              }
            }
          }
        }

        dispatchCountByAction.set(
          actionId,
          (dispatchCountByAction.get(actionId) ?? 0) + 1,
        );
        const okOutcome: ToolbarDispatchOutcome = {
          actionId,
          source,
          executed: true,
          deduplicated: false,
        };
        lastDispatch = okOutcome;
        return okOutcome;
      } catch (err) {
        const normalized = sanitizeToolbarError(normalizeCommandError(err));
        lastError = normalized;
        const errOutcome: ToolbarDispatchOutcome = {
          actionId,
          source,
          executed: false,
          deduplicated: false,
          reason: 'handler_error',
          error: normalized,
        };
        lastDispatch = errOutcome;
        return errOutcome;
      } finally {
        inFlightActions.delete(actionId);
        notify();
      }
    }

    async function triggerFromButton(
      actionId: string,
      meta?: ToolbarDispatchMeta,
    ): Promise<ToolbarDispatchOutcome> {
      return await dispatch(actionId, 'toolbar_button', meta);
    }

    async function handleKeyDown(
      event: KeyboardEventLike,
      keyOpts?: {
        platform?: KeyboardPlatform;
        contextOverride?: Partial<ActionRuntimeContext>;
      },
    ): Promise<ToolbarDispatchOutcome | null> {
      if (disposed || event.defaultPrevented === true || event.repeat === true) {
        return null;
      }

      const platform = keyOpts?.platform ?? defaultPlatform ?? detectKeyboardPlatform();
      const pressedShortcut = formatKeyboardInputShortcut(event, platform);
      if (!pressedShortcut) {
        return null;
      }

      const ctx = getContext(keyOpts?.contextOverride);
      const matchedActions = ACTION_CATALOG.filter((action) => {
        const raw =
          platform === 'macos' ? action.macosShortcut : action.windowsShortcut;
        return raw !== null && normalizeShortcut(raw) === pressedShortcut;
      });

      if (matchedActions.length === 0) {
        return null;
      }

      const action =
        matchedActions.find((candidate) => shouldInterceptShortcut(candidate, ctx)) ??
        matchedActions[0];

      // 文本输入焦点下，native_first 与 disabled_in_text_input 均不调用 preventDefault
      if (ctx.isTextInputFocused) {
        if (action.textInputPriority === 'native_first') {
          return {
            actionId: action.id,
            source: 'keyboard',
            executed: false,
            deduplicated: false,
            reason: 'yielded_to_text_input',
          };
        }
        if (action.textInputPriority === 'disabled_in_text_input') {
          return {
            actionId: action.id,
            source: 'keyboard',
            executed: false,
            deduplicated: false,
            reason: 'disabled_in_text_input',
          };
        }
      }

      // 若短窗内刚通过原生菜单或按钮执行过同一动作，阻止 WebView 默认重载/快捷键副作用并记为去重
      const preDup = isDuplicateTrigger(action.id, null, now());
      if (preDup !== null && hasHandler(action.id)) {
        event.preventDefault?.();
        const dedupOutcome: ToolbarDispatchOutcome = {
          actionId: action.id,
          source: 'keyboard',
          executed: false,
          deduplicated: true,
          reason: preDup,
        };
        lastDispatch = dedupOutcome;
        notify();
        return dedupOutcome;
      }

      const enablement = applyHostCapabilityGuard(
        action.id,
        evaluateToolbarActionEnablement(action.id, ctx, {
          deliveredWaves: getEffectiveDeliveredWaves(),
          deliveredActionIds: getEffectiveDeliveredActionIds(),
          inFlightActionIds: inFlightActions,
          hasHandler: hasHandler(action.id),
          enforceFocusScope: true,
          isShortcut: true,
        }),
      );

      // 不可执行或无处理器时绝不拦截浏览器/系统默认行为
      if (!enablement.enabled) {
        return {
          actionId: action.id,
          source: 'keyboard',
          executed: false,
          deduplicated: false,
          reason: enablement.reason ?? 'not_implemented',
        };
      }

      event.preventDefault?.();
      return await dispatch(action.id, 'keyboard', {
        contextOverride: keyOpts?.contextOverride,
        platform,
      });
    }

    async function handleNativeMenuEvent(
      envelope: IpcEventEnvelope<unknown>,
      menuOpts?: ToolbarNativeMenuEventOptions,
    ): Promise<ToolbarDispatchOutcome | null> {
      if (disposed) {
        return null;
      }
      const parsed = parseNativeMenuActionPayload(envelope.eventName, envelope.payload);
      if (!parsed) {
        return null;
      }

      // 1. 窗口标签定向校验：若载荷携带 windowLabel 且与当前窗口标签不符则直接丢弃（10F P0-07）
      const currentWindowLabel =
        menuOpts?.currentWindowLabel !== undefined
          ? menuOpts.currentWindowLabel
          : options.getWindowLabel
            ? options.getWindowLabel()
            : null;
      if (
        parsed.windowLabel !== null &&
        typeof currentWindowLabel === 'string' &&
        currentWindowLabel.trim().length > 0 &&
        parsed.windowLabel !== currentWindowLabel.trim()
      ) {
        const windowMismatchOutcome: ToolbarDispatchOutcome = {
          actionId: parsed.actionId,
          source: 'native_menu',
          executed: false,
          deduplicated: false,
          reason: 'window_mismatch',
        };
        lastDispatch = windowMismatchOutcome;
        notify();
        return windowMismatchOutcome;
      }

      // 2. 活动窗口校验：非活动窗口收到原生菜单事件直接丢弃不串窗
      const windowActive =
        menuOpts?.isWindowActive ??
        (options.isWindowActive ? options.isWindowActive() : true);
      if (!windowActive) {
        const inactiveOutcome: ToolbarDispatchOutcome = {
          actionId: parsed.actionId,
          source: 'native_menu',
          executed: false,
          deduplicated: false,
          reason: 'inactive_window',
        };
        lastDispatch = inactiveOutcome;
        notify();
        return inactiveOutcome;
      }

      // 3. 目标 repoId 校验：优先采用载荷 repoId，其次信封 repoId；不匹配当前活动仓库直接丢弃不串仓
      const targetRepoId =
        parsed.repoId ??
        (typeof envelope.repoId === 'string' && envelope.repoId.trim().length > 0
          ? envelope.repoId.trim()
          : null);
      const hasActiveRepoChecker =
        menuOpts?.activeRepoId !== undefined || options.getActiveRepoId !== undefined;
      if (hasActiveRepoChecker && targetRepoId !== null) {
        const currentRepoId =
          menuOpts?.activeRepoId !== undefined
            ? menuOpts.activeRepoId
            : options.getActiveRepoId
              ? options.getActiveRepoId()
              : null;
        if (currentRepoId !== targetRepoId) {
          const mismatchOutcome: ToolbarDispatchOutcome = {
            actionId: parsed.actionId,
            source: 'native_menu',
            executed: false,
            deduplicated: false,
            reason: 'repo_mismatch',
          };
          lastDispatch = mismatchOutcome;
          notify();
          return mismatchOutcome;
        }
      }

      // 4. 选择代次 selectionEpoch / repoGeneration 校验：事件携带代次与当前代次不符时直接丢弃
      const payloadEpoch =
        parsed.selectionEpoch ??
        extractPayloadRepoGeneration(envelope.payload) ??
        menuOpts?.expectedSelectionEpoch ??
        menuOpts?.expectedGeneration ??
        null;
      const currentEpochGetter =
        options.getSelectionEpoch ?? options.getRepoGeneration;
      if (payloadEpoch !== null && currentEpochGetter !== undefined) {
        const currentGeneration = currentEpochGetter();
        if (currentGeneration !== payloadEpoch) {
          const staleOutcome: ToolbarDispatchOutcome = {
            actionId: parsed.actionId,
            source: 'native_menu',
            executed: false,
            deduplicated: false,
            reason: 'stale_generation',
          };
          lastDispatch = staleOutcome;
          notify();
          return staleOutcome;
        }
      }

      const eventKey =
        parsed.invocationId === null && Number.isFinite(envelope.seq) && envelope.seq > 0
          ? `${envelope.eventName}#${envelope.seq}`
          : null;

      return await dispatch(parsed.actionId, 'native_menu', {
        invocationId: parsed.invocationId,
        eventKey,
        targetWindowLabel: parsed.windowLabel,
        currentWindowLabel,
        targetRepoId,
        expectedSelectionEpoch: payloadEpoch,
        expectedGeneration: payloadEpoch,
        isWindowActive: windowActive,
        contextOverride: menuOpts?.contextOverride,
      });
    }

    function unbindNativeMenuListeners(): void {
      nativeMenuBindingGeneration += 1;
      const toRelease = nativeMenuUnlistens;
      nativeMenuUnlistens = [];
      nativeMenuBound = false;
      for (const unlisten of toRelease) {
        try {
          unlisten();
        } catch {
          // 忽略单项解绑异常
        }
      }
    }

    /**
     * 幂等绑定原生菜单 IPC 监听（全局 `turret:action` 与指定动作的 `action.eventId`）：
     * - 即使后端同时派发全局事件与专属事件，也会经同一控制器去重保证仅触发一次；
     * - 任一监听注册失败时立即回滚并释放已取得的全部 unlisten，杜绝监听泄漏。
     */
    async function bindNativeMenuEvents(
      actionIds: readonly string[] = [
        TOOLBAR_ACTION_IDS.OPEN_QUICKLY,
        TOOLBAR_ACTION_IDS.OPEN_REPO,
        TOOLBAR_ACTION_IDS.REFRESH,
      ],
    ): Promise<() => void> {
      unbindNativeMenuListeners();
      if (disposed) {
        return () => {};
      }

      const generation = nativeMenuBindingGeneration;
      const eventNames = new Set<string>([TAURI_ACTION_EVENT_NAME]);
      for (const id of actionIds) {
        const def = getActionById(id);
        if (def) {
          eventNames.add(def.eventId);
        }
      }

      const acquired: UnlistenFn[] = [];
      const rollbackAcquired = (): void => {
        for (const prev of acquired) {
          try {
            prev();
          } catch {
            // 忽略单次解绑异常，确保后续句柄全部释放
          }
        }
        acquired.length = 0;
      };

      try {
        for (const eventName of eventNames) {
          const unlisten = await subscribeEventFn<unknown>(eventName, (envelope) => {
            if (disposed || generation !== nativeMenuBindingGeneration) {
              return;
            }
            void handleNativeMenuEvent(envelope);
          });

          if (disposed || generation !== nativeMenuBindingGeneration) {
            try {
              unlisten();
            } catch {
              // 忽略单次解绑异常
            }
            rollbackAcquired();
            return () => {};
          }
          acquired.push(unlisten);
        }
      } catch (err) {
        rollbackAcquired();
        if (generation === nativeMenuBindingGeneration) {
          nativeMenuBound = false;
          lastError = sanitizeToolbarError(normalizeCommandError(err));
          notify();
        }
        throw err;
      }

      nativeMenuUnlistens = acquired;
      nativeMenuBound = true;
      notify();

      return () => {
        if (generation === nativeMenuBindingGeneration) {
          unbindNativeMenuListeners();
          notify();
        }
      };
    }

    function clearError(): void {
      if (lastError === null) {
        return;
      }
      lastError = null;
      notify();
    }

    function dispose(): void {
      if (disposed) {
        return;
      }
      disposed = true;
      unbindNativeMenuListeners();
      for (const unregister of actionsStoreUnregisters.values()) {
        unregister();
      }
      actionsStoreUnregisters.clear();
      coreHandlers.clear();
      wrappedHandlers.clear();
      inFlightActions.clear();
      pendingControllerHandoff.clear();
      notify();
      listeners.clear();
    }

    return {
      getState: buildState,
      getContext,
      getDispatchCount(actionId: string): number {
        return dispatchCountByAction.get(actionId) ?? 0;
      },
      isActionInFlight(actionId: string): boolean {
        return inFlightActions.has(actionId);
      },
      hasHandler,
      subscribe(listener: (state: ToolbarControllerState) => void): () => void {
        listeners.add(listener);
        return () => {
          listeners.delete(listener);
        };
      },
      registerActionHandler,
      bindActionsStore,
      evaluateAction,
      getButtonDescriptors,
      dispatch,
      triggerFromButton,
      handleKeyDown,
      handleNativeMenuEvent,
      bindNativeMenuEvents,
      clearError,
      dispose,
    };
  }

  /** 通过冻结 IPC 调用后端打开本地仓库（兼容 M1.0 单测与历史测试桩） */
  export function invokeOpenRepo(path: string): Promise<RepoSnapshot> {
    return invokeCommand(IPC_COMMANDS.REPO_OPEN, { path });
  }

  /** 通过冻结 M1.1 IPC 执行带窗口归属判定的聚焦/开窗命令（5.3 节防跨窗错配权威路径） */
  export function invokeFocusOrOpenRepo(
    request: WindowFocusRequest,
  ): Promise<WindowFocusResponse> {
    return windowFocusOrOpenRepo(request);
  }

  /**
   * 判定 `window_focus_or_open_repo` 异常是否仅来自未实现该命令的 M1.0 历史测试桩：
   * 真实后端的业务错误（InvalidInput / NotGitRepo / IoError / RepoLocked 等）一律不降级，直接上抛。
   */
  export function isWindowFocusFallbackError(error: CommandError): boolean {
    if (error.code === 'NotImplemented') {
      return true;
    }
    return (
      error.code === 'Internal' &&
      error.message.includes('Unexpected IPC command') &&
      error.message.includes(IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO)
    );
  }

  /**
   * 判断普通打开返回的 `WindowFocusResponse` 是否应更新当前窗口的仓库快照（5.3 节防跨窗状态错配）：
   * 仅当结果非 `ReservedConcurrent`、归属窗口标签与当前窗口精确一致且携带非空快照时允许消费；
   * 若已归属其他窗口（`FocusedExisting` / `OpenedNew` 于他窗）或并发占位（`ReservedConcurrent`），绝不切换当前窗口状态。
   */
  export function shouldConsumeWindowFocusSnapshot(
    response: WindowFocusResponse,
    currentWindowLabel: string | null,
  ): boolean {
    if (response.outcome === 'ReservedConcurrent' || response.snapshot === null) {
      return false;
    }
    const normalizedCurrent =
      typeof currentWindowLabel === 'string' && currentWindowLabel.trim().length > 0
        ? currentWindowLabel.trim()
        : 'main';
    return response.windowLabel.trim() === normalizedCurrent;
  }

  /** 通过冻结 IPC 调用后端重新读取指定仓库最新快照 */
  export function invokeRefreshRepoSnapshot(repoId: string): Promise<RepoSnapshot> {
    return invokeCommand(IPC_COMMANDS.REPO_GET_SNAPSHOT, { repoId });
  }
</script>

<script lang="ts">
  // 顶部工具栏：本地打开仓库、手动刷新、11C 分支/同步/推送控件、与原生菜单/快捷键同源且防双触发的动作按钮、仓库分支摘要与活动面板开关徽章
  import { onDestroy, untrack } from 'svelte';
  import type { FocusScope } from '$lib/actions';
  import type {
    BranchOperationResponse,
    PullStrategy,
    RefTreeSnapshot,
    SyncOperationResponse,
  } from '$lib/ipc_m11';
  import Sync from './Sync.svelte';
  import type {
    SyncFetchTriggerPayload,
    SyncProgressState,
    SyncPullTriggerPayload,
    SyncUpstreamStatus,
  } from './Sync.svelte';
  import Branch from './Branch.svelte';
  import type {
    BranchCheckoutTriggerPayload,
    BranchCreateTriggerPayload,
  } from './Branch.svelte';
  import Push from './Push.svelte';
  import type {
    PushTriggerPayload,
    PushUpstreamStatus,
  } from './Push.svelte';

  interface ToolbarProps {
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
    /** 受控新建分支对话框显隐（供 Cmd/Ctrl+B、原生菜单或侧边栏 New Branch from… 触发） */
    branchCreateDialogOpen?: boolean;
    /** 新建分支对话框预填起点 */
    branchDefaultStartPoint?: string | null;
    /** 外层附加同步与分支能力覆盖（确保与原生菜单启用态 100% 同源） */
    canFetch?: boolean;
    canPull?: boolean;
    canPush?: boolean;
    canNewBranch?: boolean;
    canCheckoutBranch?: boolean;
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
    /** 11C 同步/推送错误或非快进提示关闭回调 */
    onDismissSyncError?: () => void;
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
    /** 11C Branch 新建分支对话框开关同步回调 */
    onBranchCreateDialogOpenChange?: (open: boolean) => void;
    /** 暴露当前活动 ToolbarController 引用（供父壳快捷键与原生菜单共享同一防双触发管线） */
    onControllerReady?: (controller: ToolbarController | null) => void;
    /** 通过默认 windowFocusOrOpenRepo 完成聚焦/开窗时的结构化回调 */
    onWindowFocusRepoResult?: (response: WindowFocusResponse) => void;
    /** 通过默认 IPC 打开或刷新成功后回传最新快照 */
    onSnapshotUpdated?: (snapshot: RepoSnapshot) => void;
    /** 切换活动输出面板展开/收起回调 */
    onToggleActivity?: (nextOpen: boolean) => void;
  }

  let {
    controller,
    snapshot = null,
    windowLabel = 'main',
    selectionEpoch = undefined,
    repoGeneration = undefined,
    isWindowActive = undefined,
    actions = actionsStore,
    focusScope = undefined,
    isTextInputFocused = undefined,
    hasSelection = false,
    hasUpstream = false,
    allowMessageOnlyAmend = false,
    isBusy = false,
    platform = detectKeyboardPlatform(),
    deliveredWaves = undefined,
    deliveredActionIds = undefined,
    openWindowsByRepoId = undefined,
    enableM11cControls = false,
    refs = undefined,
    upstreamStatus = undefined,
    syncState = undefined,
    pullStrategy = undefined,
    rejectedNonFastForward = false,
    nonFastForwardDetail = null,
    branchCreateDialogOpen = undefined,
    branchDefaultStartPoint = null,
    canFetch = undefined,
    canPull = undefined,
    canPush = undefined,
    canNewBranch = undefined,
    canCheckoutBranch = undefined,
    activityOpen = false,
    activityControlsId = 'turret-activity-panel',
    activitySummary = null,
    defaultRepoPath = '',
    bindNativeMenu = true,
    nativeMenuActionIds = undefined,
    onOpenQuickly,
    onOpenRepo,
    onRefreshRepo,
    onFetchRepo,
    onPullRepo,
    onPushRepo,
    onNewBranchAction,
    onCheckoutBranchAction,
    onSyncFetch,
    onSyncPull,
    onPullStrategyChange,
    onSyncPush,
    onCancelSync,
    onDismissSyncError,
    onRequestPullAfterNff,
    onCheckoutBranch,
    onCreateBranch,
    onBranchCreateDialogOpenChange,
    onControllerReady,
    onWindowFocusRepoResult,
    onSnapshotUpdated,
    onToggleActivity,
  }: ToolbarProps = $props();

  let stateTick = $state<number>(0);
  let repoPathPromptOpen = $state<boolean>(false);
  let repoPathDraft = $state<string>('');
  let internalRepoGeneration = $state<number>(1);
  let lastObservedRepoId: string | null | undefined = undefined;
  let windowFocused = $state<boolean>(
    typeof document !== 'undefined' && typeof document.hasFocus === 'function'
      ? document.hasFocus()
      : true,
  );
  let componentDisposed = false;

  // 每次活动仓库 repoId 切换（含 A->B、A->null、null->A）递增内部切换代数，作废旧仓在途刷新与迟到菜单事件
  $effect(() => {
    const nextRepoId = snapshot?.repoId ?? null;
    if (lastObservedRepoId === undefined) {
      lastObservedRepoId = nextRepoId;
      return;
    }
    if (nextRepoId !== lastObservedRepoId) {
      lastObservedRepoId = nextRepoId;
      untrack(() => {
        internalRepoGeneration += 1;
      });
    }
  });

  // 追踪宿主窗口活动状态（仅客户端挂载有效，卸载立即解绑）
  $effect(() => {
    if (typeof window === 'undefined') {
      return;
    }
    const handleFocus = (): void => {
      windowFocused = true;
    };
    const handleBlur = (): void => {
      windowFocused = false;
    };
    window.addEventListener('focus', handleFocus);
    window.addEventListener('blur', handleBlur);
    return () => {
      window.removeEventListener('focus', handleFocus);
      window.removeEventListener('blur', handleBlur);
    };
  });

  const effectiveRepoGeneration = $derived<number>(
    selectionEpoch !== undefined
      ? selectionEpoch
      : repoGeneration !== undefined
        ? repoGeneration
        : internalRepoGeneration,
  );

  const effectiveWindowActive = $derived<boolean>(
    isWindowActive !== undefined ? isWindowActive : windowFocused,
  );

  const effectiveHasUpstream = $derived<boolean>(
    upstreamStatus !== undefined ? upstreamStatus === 'configured' : hasUpstream,
  );

  const useM11cControls = $derived<boolean>(
    enableM11cControls === true ||
      refs !== undefined ||
      upstreamStatus !== undefined ||
      syncState !== undefined ||
      onSyncFetch !== undefined ||
      onSyncPull !== undefined ||
      onSyncPush !== undefined ||
      onCheckoutBranch !== undefined ||
      onCreateBranch !== undefined,
  );

  const effectiveDeliveredWaves = $derived<DeliveredWavesOption | undefined>(
    deliveredWaves !== undefined
      ? deliveredWaves
      : useM11cControls
        ? TOOLBAR_M11C_DELIVERED_WAVES
        : undefined,
  );

  // 一次性 payload 交接槽：让 Sync / Push 工具栏按钮同样经 ToolbarController.triggerFromButton 执行，
  // 与原生菜单和快捷键共享 80ms 防双触发窗口与 in-flight 互斥锁
  let pendingSyncFetchPayload: SyncFetchTriggerPayload | null = null;
  let lastSyncFetchResult: SyncOperationResponse | null | void = undefined;
  let pendingSyncPullPayload: SyncPullTriggerPayload | null = null;
  let lastSyncPullResult: SyncOperationResponse | null | void = undefined;
  let pendingSyncPushPayload: PushTriggerPayload | null = null;
  let lastSyncPushResult: SyncOperationResponse | null | void = undefined;

  function isActionAllowedByToolbarHost(actionId: string): boolean {
    if (actionId === TOOLBAR_ACTION_IDS.FETCH) {
      return canFetch !== false;
    }
    if (actionId === TOOLBAR_ACTION_IDS.PULL) {
      if (canPull === false) {
        return false;
      }
      if (
        snapshot !== null &&
        (snapshot.operationKind !== 'None' ||
          snapshot.conflictCount > 0 ||
          snapshot.headKind === 'Detached')
      ) {
        return false;
      }
      return true;
    }
    if (actionId === TOOLBAR_ACTION_IDS.PUSH) {
      if (canPush === false) {
        return false;
      }
      if (
        snapshot !== null &&
        (snapshot.headKind === 'Unborn' ||
          snapshot.headKind === 'Detached' ||
          snapshot.headOid === null)
      ) {
        return false;
      }
      return true;
    }
    if (actionId === TOOLBAR_ACTION_IDS.NEW_BRANCH) {
      if (canNewBranch === false) {
        return false;
      }
      if (
        snapshot !== null &&
        snapshot.headKind === 'Unborn' &&
        !snapshot.allowedActions.canCreateBranchAtHead
      ) {
        return false;
      }
      return true;
    }
    if (actionId === TOOLBAR_ACTION_IDS.CHECKOUT_BRANCH) {
      if (canCheckoutBranch === false) {
        return false;
      }
      return true;
    }
    return true;
  }

  const runtimeContext = $derived.by<ActionRuntimeContext>(() => {
    const currentSnapshot = snapshot;
    const hasRepo = currentSnapshot !== null;
    return {
      focusScope: focusScope ?? actions.activeFocusScope,
      isTextInputFocused: isTextInputFocused ?? actions.isTextInputFocused,
      hasRepo,
      hasSelection,
      hasStagedChanges:
        currentSnapshot !== null && currentSnapshot.allowedActions.hasStagedChanges,
      hasUnstagedChanges:
        currentSnapshot !== null && currentSnapshot.allowedActions.canStage,
      hasActiveOperation:
        currentSnapshot !== null && currentSnapshot.operationKind !== 'None',
      hasUpstream: effectiveHasUpstream,
      isBusy,
      allowMessageOnlyAmend,
    };
  });

  const repoSummary = $derived<ToolbarRepoSummary>(buildToolbarRepoSummary(snapshot));
  let openRepoRequestSeq = 0;

  function isRepoOwnedByOtherWindow(repoId: string): boolean {
    if (!openWindowsByRepoId) {
      return false;
    }
    const owner = openWindowsByRepoId[repoId];
    if (typeof owner !== 'string' || owner.trim().length === 0) {
      return false;
    }
    const normalizedCurrent =
      typeof windowLabel === 'string' && windowLabel.trim().length > 0
        ? windowLabel.trim()
        : 'main';
    return owner.trim() !== normalizedCurrent;
  }

  async function executeOpenRepoAction(): Promise<void> {
    const capturedGeneration = effectiveRepoGeneration;
    const hasDraftInput = repoPathDraft.trim().length > 0;
    const hasDefaultInput = defaultRepoPath.trim().length > 0;
    // 保留合法前导/尾随空格路径原文（11A P1-10），仅用 trim 判空
    const candidatePath = hasDraftInput
      ? repoPathDraft
      : hasDefaultInput
        ? defaultRepoPath
        : '';

    if (onOpenRepo) {
      const result = await onOpenRepo(hasDraftInput ? repoPathDraft : undefined);
      if (
        !componentDisposed &&
        result &&
        effectiveRepoGeneration === capturedGeneration &&
        !isRepoOwnedByOtherWindow(result.repoId)
      ) {
        onSnapshotUpdated?.(result);
      }
      if (!componentDisposed) {
        repoPathPromptOpen = false;
        if (hasDraftInput) {
          repoPathDraft = '';
        }
      }
      return;
    }

    if (candidatePath.length === 0) {
      repoPathPromptOpen = true;
      return;
    }

    const normalizedWindowLabel =
      typeof windowLabel === 'string' && windowLabel.trim().length > 0
        ? windowLabel.trim()
        : 'main';
    openRepoRequestSeq += 1;
    const requestId = `toolbar-open-${Date.now()}-${openRepoRequestSeq}`;

    // 5.3 节修复：普通打开入口优先经 windowFocusOrOpenRepo 检查目标窗口归属，已归属他窗时仅聚焦原窗绝不串仓
    try {
      const response = await invokeFocusOrOpenRepo({
        path: candidatePath,
        preferredWindowLabel: snapshot === null ? normalizedWindowLabel : null,
        requestId,
      });
      if (componentDisposed) {
        return;
      }
      repoPathPromptOpen = false;
      repoPathDraft = '';
      if (onWindowFocusRepoResult) {
        // 当上层显式接管 WindowFocusResponse 时，由上层统一完成归属判定、提示与快照消费，避免重复触发 onSnapshotUpdated
        onWindowFocusRepoResult(response);
      } else if (
        effectiveRepoGeneration === capturedGeneration &&
        shouldConsumeWindowFocusSnapshot(response, normalizedWindowLabel) &&
        response.snapshot !== null
      ) {
        onSnapshotUpdated?.(response.snapshot);
      }
      return;
    } catch (focusErr) {
      const normalizedErr = normalizeCommandError(focusErr);
      if (!isWindowFocusFallbackError(normalizedErr)) {
        throw normalizedErr;
      }
    }

    // 仅在未实现 window_focus_or_open_repo 的 M1.0 历史测试桩环境回退至 repo_open，并仍校验外部窗口归属防串仓
    const opened = await invokeOpenRepo(candidatePath);
    if (componentDisposed || effectiveRepoGeneration !== capturedGeneration) {
      return;
    }
    repoPathPromptOpen = false;
    repoPathDraft = '';
    if (!isRepoOwnedByOtherWindow(opened.repoId)) {
      onSnapshotUpdated?.(opened);
    }
  }

  async function executeRefreshRepoAction(): Promise<void> {
    const targetRepoId = snapshot?.repoId ?? null;
    if (targetRepoId === null) {
      return;
    }
    const capturedGeneration = effectiveRepoGeneration;
    const capturedStateVersion = snapshot?.stateVersion ?? 0;

    const refreshed = onRefreshRepo
      ? await onRefreshRepo(targetRepoId)
      : await invokeRefreshRepoSnapshot(targetRepoId);
    if (!refreshed) {
      return;
    }

    // 异步刷新回调完成时再次严格核对当前 repoId 与切换代数，杜绝 A 仓迟到快照污染 B 仓
    if (
      !shouldAcceptAsyncRepoSnapshot({
        requestedRepoId: targetRepoId,
        currentRepoId: snapshot?.repoId ?? null,
        capturedGeneration,
        currentGeneration: effectiveRepoGeneration,
        capturedStateVersion,
        receivedSnapshot: refreshed,
        disposed: componentDisposed,
      })
    ) {
      return;
    }

    onSnapshotUpdated?.(refreshed);
  }

  // 自建默认控制器（仅在未外部传入 controller 时消费；延迟至客户端挂载 $effect 再绑定 actionsStore 以确保 SSR 零全局副作用）
  const fallbackController = createToolbarController({
    getContext: () => runtimeContext,
    getWindowLabel: () => windowLabel ?? null,
    getActiveRepoId: () => snapshot?.repoId ?? null,
    getSelectionEpoch: () => effectiveRepoGeneration,
    getRepoGeneration: () => effectiveRepoGeneration,
    getDeliveredWaves: () => effectiveDeliveredWaves,
    getDeliveredActionIds: () => deliveredActionIds,
    isWindowActive: () => effectiveWindowActive,
    isActionAllowedByHost: isActionAllowedByToolbarHost,
    bindStoreImmediately: false,
    onOpenRepo: executeOpenRepoAction,
    onRefreshRepo: executeRefreshRepoAction,
  });

  const activeController = $derived<ToolbarController>(controller ?? fallbackController);

  // 订阅控制器状态并在挂载期间绑定 actionsStore、可选 onOpenQuickly / 分支 / 同步动作与原生菜单 IPC 事件，切换 props 或卸载时立即解绑
  $effect(() => {
    const target = activeController;
    const targetActions = actions;
    const isOwnedFallback = controller === undefined;
    const menuActionIds = nativeMenuActionIds;
    const openQuicklyHandler = onOpenQuickly;
    const fetchHandler = onFetchRepo;
    const pullHandler = onPullRepo;
    const pushHandler = onPushRepo;
    const syncFetchHandler = onSyncFetch;
    const syncPullHandler = onSyncPull;
    const syncPushHandler = onSyncPush;
    const newBranchHandler = onNewBranchAction;
    const checkoutBranchHandler = onCheckoutBranchAction;
    const readyCallback = onControllerReady;

    const unsubscribe = target.subscribe(() => {
      untrack(() => {
        stateTick += 1;
      });
    });
    const unregOpenQuickly =
      isOwnedFallback && openQuicklyHandler !== undefined
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.OPEN_QUICKLY, async () => {
            await openQuicklyHandler();
          })
        : null;
    const unregFetch =
      isOwnedFallback && (fetchHandler !== undefined || syncFetchHandler !== undefined)
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.FETCH, async () => {
            const payload = pendingSyncFetchPayload;
            pendingSyncFetchPayload = null;
            if (payload !== null && syncFetchHandler !== undefined) {
              lastSyncFetchResult = await syncFetchHandler(payload);
              return;
            }
            if (fetchHandler !== undefined) {
              await fetchHandler();
              return;
            }
            if (syncFetchHandler !== undefined && snapshot !== null) {
              lastSyncFetchResult = await syncFetchHandler({
                repoId: snapshot.repoId,
                remoteName: null,
                prune: false,
                authMode: 'foregroundInteractive',
                expectedStateVersion: snapshot.stateVersion,
              });
            }
          })
        : null;
    const unregPull =
      isOwnedFallback && (pullHandler !== undefined || syncPullHandler !== undefined)
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.PULL, async () => {
            const payload = pendingSyncPullPayload;
            pendingSyncPullPayload = null;
            if (payload !== null && syncPullHandler !== undefined) {
              lastSyncPullResult = await syncPullHandler(payload);
              return;
            }
            if (pullHandler !== undefined) {
              await pullHandler();
              return;
            }
            if (syncPullHandler !== undefined && snapshot !== null) {
              lastSyncPullResult = await syncPullHandler({
                repoId: snapshot.repoId,
                remoteName: null,
                // C-R1-P1-01：普通 Pull 绝不把本地分支短名拼入 branchName，保留无参上游解析以尊重异名跟踪分支
                branchName: null,
                strategy: pullStrategy ?? 'merge',
                authMode: 'foregroundInteractive',
                expectedStateVersion: snapshot.stateVersion,
              });
            }
          })
        : null;
    const unregPush =
      isOwnedFallback && (pushHandler !== undefined || syncPushHandler !== undefined)
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.PUSH, async () => {
            const payload = pendingSyncPushPayload;
            pendingSyncPushPayload = null;
            if (payload !== null && syncPushHandler !== undefined) {
              // C-R1-P0-03：普通 Push 未经用户显式选定远端时必须传递 remoteName: null，统一交由后端解析 pushRemote/pushDefault/remote
              lastSyncPushResult = await syncPushHandler({
                ...payload,
                remoteName: null,
              });
              return;
            }
            if (pushHandler !== undefined) {
              await pushHandler();
              return;
            }
            if (syncPushHandler !== undefined && snapshot !== null) {
              lastSyncPushResult = await syncPushHandler({
                repoId: snapshot.repoId,
                remoteName: null,
                branchName: null,
                setUpstream: false,
                publish: false,
                authMode: 'foregroundInteractive',
                expectedStateVersion: snapshot.stateVersion,
              });
            }
          })
        : null;
    const unregNewBranch =
      isOwnedFallback && newBranchHandler !== undefined
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.NEW_BRANCH, async () => {
            await newBranchHandler();
          })
        : null;
    const unregCheckoutBranch =
      isOwnedFallback && checkoutBranchHandler !== undefined
        ? target.registerActionHandler(TOOLBAR_ACTION_IDS.CHECKOUT_BRANCH, async () => {
            await checkoutBranchHandler();
          })
        : null;
    const unbindStore = isOwnedFallback
      ? target.bindActionsStore(targetActions)
      : null;

    untrack(() => {
      readyCallback?.(target);
    });

    let active = true;
    let unbindMenu: (() => void) | null = null;
    if (bindNativeMenu && !target.getState().nativeMenuBound) {
      void target
        .bindNativeMenuEvents(menuActionIds)
        .then((release) => {
          if (!active) {
            release();
            return;
          }
          unbindMenu = release;
        })
        .catch(() => {
          // 监听注册失败已由 bindNativeMenuEvents 回滚并记录脱敏错误，此处显式消化拒绝防未捕获异常
        });
    }

    return () => {
      active = false;
      untrack(() => {
        readyCallback?.(null);
      });
      unsubscribe();
      unbindMenu?.();
      unbindMenu = null;
      unbindStore?.();
      unregOpenQuickly?.();
      unregFetch?.();
      unregPull?.();
      unregPush?.();
      unregNewBranch?.();
      unregCheckoutBranch?.();
    };
  });

  // 仅在组件真正卸载时销毁内部自建控制器，避免 props 更新时提前 dispose
  onDestroy(() => {
    componentDisposed = true;
    fallbackController.dispose();
  });

  const controllerState = $derived.by<ToolbarControllerState>(() => {
    void stateTick;
    return activeController.getState();
  });

  const buttonDescriptors = $derived.by<ToolbarButtonDescriptor[]>(() => {
    void stateTick;
    return buildToolbarButtonDescriptors(runtimeContext, {
      deliveredWaves: effectiveDeliveredWaves,
      deliveredActionIds,
      inFlightActionIds: new Set(controllerState.inFlightActionIds),
      hasHandler: (actionId) => activeController.hasHandler(actionId),
      platform,
    });
  });

  const effectiveActivity = $derived<ToolbarActivitySummary>(
    activitySummary ?? {
      runningCount: isBusy ? 1 : 0,
      failedCount: controllerState.lastError ? 1 : 0,
      activeTitle: isBusy ? 'Working...' : null,
      hasRunning: isBusy,
      hasFailure: controllerState.lastError !== null,
    },
  );

  const M11C_REPLACED_ACTION_IDS: ReadonlySet<string> = new Set([
    TOOLBAR_ACTION_IDS.FETCH,
    TOOLBAR_ACTION_IDS.PULL,
    TOOLBAR_ACTION_IDS.PUSH,
    TOOLBAR_ACTION_IDS.NEW_BRANCH,
  ]);

  const leadingButtonDescriptors = $derived<ToolbarButtonDescriptor[]>(
    buttonDescriptors.filter(
      (btn) =>
        btn.actionId === TOOLBAR_ACTION_IDS.OPEN_REPO ||
        btn.actionId === TOOLBAR_ACTION_IDS.REFRESH,
    ),
  );

  const trailingButtonDescriptors = $derived<ToolbarButtonDescriptor[]>(
    buttonDescriptors.filter(
      (btn) =>
        btn.actionId !== TOOLBAR_ACTION_IDS.OPEN_REPO &&
        btn.actionId !== TOOLBAR_ACTION_IDS.REFRESH &&
        !M11C_REPLACED_ACTION_IDS.has(btn.actionId),
    ),
  );

  async function handleM11cSyncFetch(
    payload: SyncFetchTriggerPayload,
  ): Promise<SyncOperationResponse | null | void> {
    if (controller !== undefined && onSyncFetch !== undefined) {
      return await onSyncFetch(payload);
    }
    pendingSyncFetchPayload = payload;
    lastSyncFetchResult = undefined;
    try {
      const outcome = await activeController.triggerFromButton(
        TOOLBAR_ACTION_IDS.FETCH,
        {
          contextOverride: runtimeContext,
          platform,
        },
      );
      if (!outcome.executed && outcome.error !== undefined) {
        // 错误交由 Sync.svelte 专属脱敏横幅展示，避免工具栏底部重复渲染双条错误
        activeController.clearError();
        throw outcome.error;
      }
      return lastSyncFetchResult;
    } finally {
      pendingSyncFetchPayload = null;
      lastSyncFetchResult = undefined;
    }
  }

  async function handleM11cSyncPull(
    payload: SyncPullTriggerPayload,
  ): Promise<SyncOperationResponse | null | void> {
    if (controller !== undefined && onSyncPull !== undefined) {
      return await onSyncPull(payload);
    }
    pendingSyncPullPayload = payload;
    lastSyncPullResult = undefined;
    try {
      const outcome = await activeController.triggerFromButton(
        TOOLBAR_ACTION_IDS.PULL,
        {
          contextOverride: runtimeContext,
          platform,
        },
      );
      if (!outcome.executed && outcome.error !== undefined) {
        activeController.clearError();
        throw outcome.error;
      }
      return lastSyncPullResult;
    } finally {
      pendingSyncPullPayload = null;
      lastSyncPullResult = undefined;
    }
  }

  // Unborn / Detached HEAD 时交由 Push.svelte 自身输出明确原因文案，避免被笼统的 canPush=false 提前覆盖（P2-04）
  const pushCanOverrideForChild = $derived<boolean | undefined>(
    canPush === false &&
      snapshot !== null &&
      (snapshot.headKind === 'Unborn' ||
        snapshot.headKind === 'Detached' ||
        snapshot.headOid === null)
      ? undefined
      : canPush,
  );

  async function handleM11cSyncPush(
    payload: PushTriggerPayload,
  ): Promise<SyncOperationResponse | null | void> {
    // C-R1-P0-03：工具栏普通 Push 未经用户明确选定远端时统一传递 remoteName: null，与菜单 Push 行为 100% 一致
    const normalizedPayload: PushTriggerPayload = {
      ...payload,
      remoteName: null,
    };
    if (controller !== undefined && onSyncPush !== undefined) {
      return await onSyncPush(normalizedPayload);
    }
    pendingSyncPushPayload = normalizedPayload;
    lastSyncPushResult = undefined;
    try {
      const outcome = await activeController.triggerFromButton(
        TOOLBAR_ACTION_IDS.PUSH,
        {
          contextOverride: runtimeContext,
          platform,
        },
      );
      if (!outcome.executed && outcome.error !== undefined) {
        activeController.clearError();
        throw outcome.error;
      }
      return lastSyncPushResult;
    } finally {
      pendingSyncPushPayload = null;
      lastSyncPushResult = undefined;
    }
  }

  function handleButtonClick(actionId: string): void {
    void activeController.triggerFromButton(actionId, {
      contextOverride: runtimeContext,
      platform,
    });
  }

  function handleActivityToggleClick(): void {
    onToggleActivity?.(!activityOpen);
  }

  function handlePathPromptSubmit(event: SubmitEvent): void {
    event.preventDefault();
    if (repoPathDraft.trim().length === 0) {
      return;
    }
    void activeController.triggerFromButton(TOOLBAR_ACTION_IDS.OPEN_REPO, {
      contextOverride: runtimeContext,
      platform,
    });
  }
</script>

<header
  class="turret-toolbar-root"
  data-testid="toolbar-root"
  data-has-repo={repoSummary.hasRepo ? 'true' : 'false'}
  data-busy={isBusy ? 'true' : 'false'}
  data-focus-scope={runtimeContext.focusScope}
>
  <!-- 左侧：应用标识与当前仓库/分支摘要 -->
  <div class="toolbar-repo-summary" data-testid="toolbar-repo-summary">
    <span class="toolbar-brand">Turret</span>
    <span
      class="repo-name"
      data-testid="toolbar-repo-name"
      title={repoSummary.worktreePath ?? '未打开本地仓库'}
    >
      {repoSummary.repoName}
    </span>

    {#if repoSummary.headLabel}
      <span
        class={[
          'repo-head-badge',
          repoSummary.headKind === 'Detached' && 'repo-head-badge-warning',
        ]}
        data-testid="toolbar-head-badge"
      >
        {repoSummary.headLabel}
      </span>
    {/if}

    {#if repoSummary.operationLabel}
      <span class="repo-op-badge" data-testid="toolbar-operation-badge">
        {repoSummary.operationLabel}
      </span>
    {/if}

    {#if repoSummary.conflictCount > 0}
      <span class="repo-conflict-badge" data-testid="toolbar-conflict-badge">
        冲突 {repoSummary.conflictCount}
      </span>
    {/if}
  </div>

  <!-- 中间：同源动作工具栏按钮组（11C 模式下挂接 Branch / Sync / Push 组合控件，保持 10E.3 按钮兼容） -->
  <div class="toolbar-action-group" role="toolbar" aria-label="仓库操作工具栏">
    {#if useM11cControls}
      {#each leadingButtonDescriptors as btn (btn.actionId)}
        <button
          type="button"
          class={[
            'toolbar-btn',
            btn.actionId === TOOLBAR_ACTION_IDS.OPEN_REPO && 'toolbar-btn-primary',
          ]}
          data-testid={btn.testId}
          data-action-id={btn.actionId}
          data-disabled-reason={btn.disabledReason ?? ''}
          disabled={!btn.enabled}
          aria-disabled={!btn.enabled ? 'true' : undefined}
          aria-busy={btn.inFlight ? 'true' : undefined}
          title={btn.title}
          onclick={() => handleButtonClick(btn.actionId)}
        >
          <span>{btn.label}</span>
          {#if btn.inFlight}
            <span class="btn-busy-dot" aria-hidden="true">…</span>
          {/if}
        </button>
      {/each}

      {#key snapshot?.repoId ?? '__no_repo__'}
        <div class="toolbar-m11c-controls" data-testid="toolbar-m11c-controls">
          <Branch
            {snapshot}
            refs={refs ?? null}
            {actions}
            focusScope={runtimeContext.focusScope}
            isTextInputFocused={runtimeContext.isTextInputFocused}
            deliveredWaves={effectiveDeliveredWaves}
            {deliveredActionIds}
            {isBusy}
            createDialogOpen={branchCreateDialogOpen}
            defaultStartPoint={branchDefaultStartPoint}
            {platform}
            {onCheckoutBranch}
            {onCreateBranch}
            onCreateDialogOpenChange={onBranchCreateDialogOpenChange}
          />

          <Sync
            {snapshot}
            refs={refs ?? null}
            {upstreamStatus}
            syncState={syncState ?? null}
            {pullStrategy}
            {actions}
            focusScope={runtimeContext.focusScope}
            isTextInputFocused={runtimeContext.isTextInputFocused}
            deliveredWaves={effectiveDeliveredWaves}
            {deliveredActionIds}
            {isBusy}
            {canFetch}
            {canPull}
            {platform}
            onFetch={handleM11cSyncFetch}
            onPull={handleM11cSyncPull}
            {onPullStrategyChange}
            onCancel={onCancelSync}
            onDismissError={onDismissSyncError}
          />

          <Push
            {snapshot}
            refs={refs ?? null}
            {upstreamStatus}
            pushState={syncState ?? null}
            {rejectedNonFastForward}
            {nonFastForwardDetail}
            {actions}
            focusScope={runtimeContext.focusScope}
            isTextInputFocused={runtimeContext.isTextInputFocused}
            deliveredWaves={effectiveDeliveredWaves}
            {deliveredActionIds}
            {isBusy}
            canPush={pushCanOverrideForChild}
            {platform}
            onPush={handleM11cSyncPush}
            onCancel={onCancelSync}
            onRequestPull={onRequestPullAfterNff}
            onDismissError={onDismissSyncError}
          />
        </div>
      {/key}

      {#each trailingButtonDescriptors as btn (btn.actionId)}
        <button
          type="button"
          class="toolbar-btn"
          data-testid={btn.testId}
          data-action-id={btn.actionId}
          data-disabled-reason={btn.disabledReason ?? ''}
          disabled={!btn.enabled}
          aria-disabled={!btn.enabled ? 'true' : undefined}
          aria-busy={btn.inFlight ? 'true' : undefined}
          title={btn.title}
          onclick={() => handleButtonClick(btn.actionId)}
        >
          <span>{btn.label}</span>
          {#if btn.inFlight}
            <span class="btn-busy-dot" aria-hidden="true">…</span>
          {/if}
        </button>
      {/each}
    {:else}
      {#each buttonDescriptors as btn (btn.actionId)}
        <button
          type="button"
          class={[
            'toolbar-btn',
            btn.actionId === TOOLBAR_ACTION_IDS.OPEN_REPO && 'toolbar-btn-primary',
          ]}
          data-testid={btn.testId}
          data-action-id={btn.actionId}
          data-disabled-reason={btn.disabledReason ?? ''}
          disabled={!btn.enabled}
          aria-disabled={!btn.enabled ? 'true' : undefined}
          aria-busy={btn.inFlight ? 'true' : undefined}
          title={btn.title}
          onclick={() => handleButtonClick(btn.actionId)}
        >
          <span>{btn.label}</span>
          {#if btn.inFlight}
            <span class="btn-busy-dot" aria-hidden="true">…</span>
          {/if}
        </button>
      {/each}
    {/if}
  </div>

  <!-- 右侧：非阻塞活动输出面板开关与运行状态徽章 -->
  <div class="toolbar-activity-area">
    <button
      type="button"
      class={[
        'activity-toggle-btn',
        activityOpen && 'activity-toggle-btn-open',
        effectiveActivity.hasRunning && 'activity-toggle-btn-running',
        !effectiveActivity.hasRunning &&
          effectiveActivity.hasFailure &&
          'activity-toggle-btn-failed',
      ]}
      data-testid="toolbar-activity-toggle"
      aria-expanded={activityOpen}
      aria-pressed={activityOpen}
      aria-controls={activityControlsId}
      title={activityOpen ? '收起活动输出面板' : '展开活动输出面板'}
      onclick={handleActivityToggleClick}
    >
      <span class="activity-toggle-label">Activity</span>
      {#if effectiveActivity.hasRunning}
        <span
          class="activity-count-badge activity-count-running"
          data-testid="toolbar-activity-running-badge"
          aria-live="polite"
        >
          运行中 {effectiveActivity.runningCount}
        </span>
      {:else if effectiveActivity.hasFailure}
        <span
          class="activity-count-badge activity-count-failed"
          data-testid="toolbar-activity-failed-badge"
          aria-live="polite"
        >
          失败 {effectiveActivity.failedCount}
        </span>
      {:else}
        <span class="activity-idle-label" data-testid="toolbar-activity-idle">
          Idle
        </span>
      {/if}
    </button>
  </div>
</header>

{#if repoPathPromptOpen}
  <form
    class="toolbar-path-prompt"
    data-testid="toolbar-open-repo-prompt"
    onsubmit={handlePathPromptSubmit}
  >
    <input
      type="text"
      class="toolbar-path-input"
      data-testid="toolbar-open-repo-input"
      aria-label="本地仓库目录路径"
      placeholder="输入本地 Git 仓库路径，例如 /path/to/repo"
      value={repoPathDraft}
      oninput={(e) => { repoPathDraft = e.currentTarget.value; }}
    />
    <button
      type="submit"
      class="toolbar-btn toolbar-btn-primary"
      data-testid="toolbar-open-repo-confirm"
      disabled={repoPathDraft.trim().length === 0}
    >
      打开
    </button>
    <button
      type="button"
      class="toolbar-btn"
      data-testid="toolbar-open-repo-cancel"
      onclick={() => {
        repoPathPromptOpen = false;
      }}
    >
      取消
    </button>
  </form>
{/if}

{#if controllerState.lastError}
  <div
    class="toolbar-error-strip"
    role="alert"
    data-testid="toolbar-error-banner"
    data-error-code={controllerState.lastError.code}
  >
    <span>[{controllerState.lastError.code}] {controllerState.lastError.message}</span>
    <button
      type="button"
      class="toolbar-btn"
      data-testid="toolbar-error-dismiss"
      onclick={() => activeController.clearError()}
    >
      关闭
    </button>
  </div>
{/if}

<style>
  .turret-toolbar-root {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--space-3);
    min-height: var(--toolbar-height);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    color: var(--text-primary);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    flex-shrink: 0;
  }

  .toolbar-repo-summary {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    flex: 1;
  }

  .toolbar-brand {
    font-size: var(--font-size-md);
    font-weight: 600;
    white-space: nowrap;
  }

  .repo-name {
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .repo-head-badge,
  .repo-op-badge,
  .repo-conflict-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .repo-head-badge {
    background: var(--bg-surface);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .repo-head-badge-warning,
  .repo-op-badge {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .repo-conflict-badge {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .toolbar-action-group {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .toolbar-m11c-controls {
    display: inline-flex;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-2);
    min-width: 0;
  }

  .toolbar-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .toolbar-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .toolbar-btn:focus-visible,
  .activity-toggle-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .toolbar-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .toolbar-btn-primary {
    border-color: var(--accent-primary);
  }

  .btn-busy-dot {
    font-family: var(--font-mono);
  }

  .toolbar-activity-area {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .activity-toggle-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .activity-toggle-btn:hover {
    background: var(--bg-surface-hover);
  }

  .activity-toggle-btn-open {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .activity-toggle-btn-running {
    border-color: var(--status-warning-text);
  }

  .activity-toggle-btn-failed {
    border-color: var(--status-error-text);
  }

  .activity-toggle-label {
    font-weight: 600;
  }

  .activity-count-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .activity-count-running {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .activity-count-failed {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .activity-idle-label {
    color: var(--text-muted);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .toolbar-path-prompt {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .toolbar-path-input {
    flex: 1;
    min-width: 0;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    user-select: text;
    -webkit-user-select: text;
  }

  .toolbar-path-input:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .toolbar-error-strip {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-3);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
  }
</style>
