<script module lang="ts">
  // 顶部工具栏远端同步控件（Fetch / Pull 策略下拉 / 分支与上游差值 / 进度与前台认证提示 / 取消与错误恢复）
  import {
    getActionById,
    normalizeShortcut,
    type ActionRuntimeContext,
    type FocusScope,
  } from '$lib/actions';
  import {
    normalizeCommandError,
    type CommandError,
    type HeadKind,
    type RepoSnapshot,
  } from '$lib/ipc';
  import {
    PULL_STRATEGIES,
    type PullStrategy,
    type RefEntry,
    type RefTreeSnapshot,
    type SyncAuthMode,
    type SyncOperationResponse,
    type SyncStreamFrame,
  } from '$lib/ipc_m11';
  import {
    actionsStore,
    evaluateActionEnablement,
    type ActionsStore,
  } from '$stores/actions.svelte';
  import {
    detectKeyboardPlatform,
    type DeliveredWavesOption,
    type KeyboardPlatform,
  } from '$stores/focus.svelte';
  import {
    redactActivityText,
    redactCommandError,
  } from './Activity.svelte';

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

  /** 同步进行态与错误状态快照（与 App.svelte SyncActivityState 字段完全兼容） */
  export interface SyncProgressState {
    active: boolean;
    operationId: string | null;
    repoId: string | null;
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

  /** Sync.svelte 对外公开的 Props 接口（供 Toolbar.svelte / App.svelte 直接接入） */
  export interface SyncProps {
    /** 当前活动仓库快照（无仓库时为 null） */
    snapshot?: RepoSnapshot | null;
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
    /** 用户手动关闭错误提示时的回调 */
    onDismissError?: () => void;
  }

  /** 创建初始空闲同步状态快照 */
  export function createIdleSyncProgressState(): SyncProgressState {
    return {
      active: false,
      operationId: null,
      repoId: null,
      kind: null,
      phase: null,
      percent: null,
      message: null,
      authWaiting: false,
      authPromptHint: null,
      cancelling: false,
      refreshFailed: false,
      refreshError: null,
      lastError: null,
      lastNotice: null,
    };
  }

  /** 判断阶段名称是否表示前台系统认证等待（兼容 AuthWaiting / authWaiting / auth_waiting） */
  export function isSyncAuthWaitingPhase(phase: string | null | undefined): boolean {
    if (typeof phase !== 'string') {
      return false;
    }
    const normalized = phase.trim().toLowerCase().replace(/[\s_-]+/g, '');
    return normalized === 'authwaiting';
  }

  /** 将后端 SyncStreamFrame 归约到 SyncProgressState（含敏感信息脱敏） */
  export function applySyncStreamFrame(
    current: SyncProgressState,
    frame: SyncStreamFrame,
  ): SyncProgressState {
    if (
      current.operationId !== null &&
      frame.operationId !== current.operationId
    ) {
      return current;
    }
    switch (frame.kind) {
      case 'progress': {
        const waiting = isSyncAuthWaitingPhase(frame.phase);
        const safeMessage =
          frame.message !== null ? redactActivityText(frame.message) : null;
        return {
          ...current,
          active: true,
          operationId: frame.operationId,
          phase: frame.phase,
          percent: frame.percent,
          message: safeMessage,
          authWaiting: waiting,
          authPromptHint: waiting
            ? (safeMessage ?? '正在等待系统凭据助手或 SSH 交互认证完成…')
            : null,
          lastError: null,
        };
      }
      case 'authWaiting': {
        const safeHint = redactActivityText(
          frame.promptHint && frame.promptHint.trim().length > 0
            ? frame.promptHint
            : '正在等待系统凭据助手或 SSH 交互认证完成…',
        );
        return {
          ...current,
          active: true,
          operationId: frame.operationId,
          phase: 'AuthWaiting',
          authWaiting: true,
          authPromptHint: safeHint,
          message: safeHint,
          lastError: null,
        };
      }
      case 'completed':
        return {
          ...current,
          active: false,
          phase: 'Completed',
          percent: 100,
          authWaiting: false,
          authPromptHint: null,
          cancelling: false,
        };
      case 'failed':
        return {
          ...current,
          active: false,
          authWaiting: false,
          authPromptHint: null,
          cancelling: false,
          lastError: redactCommandError(frame.error),
        };
      case 'cancelled':
        return {
          ...current,
          active: false,
          phase: 'Cancelled',
          authWaiting: false,
          authPromptHint: null,
          cancelling: false,
        };
    }
  }

  /** 将远端引用全名格式化为可读短名（如 refs/remotes/origin/main -> origin/main） */
  export function formatUpstreamDisplayName(
    upstreamFullName: string | null,
  ): string | null {
    if (upstreamFullName === null) {
      return null;
    }
    const trimmed = upstreamFullName.trim();
    if (trimmed.length === 0) {
      return null;
    }
    if (trimmed.startsWith('refs/remotes/')) {
      return trimmed.slice('refs/remotes/'.length);
    }
    if (trimmed.startsWith('refs/heads/')) {
      return trimmed.slice('refs/heads/'.length);
    }
    return trimmed;
  }

  /**
   * 核对 RefTreeSnapshot 与 RepoSnapshot 的事务一致性（修复 C-R1-P1-13）：
   * - 必须同仓（repoId 相等）且版本一致（stateVersion 相等）；
   * - snapshot.headOid 与 refs.headOid 均非空时必须相等；
   * - Normal HEAD 下 refs.headRef 必须精确匹配 refs/heads/<headBranch>，
   *   查找分支条目时必须精确匹配 snapshot.headBranch 并校验非空 targetOid === snapshot.headOid，
   *   绝不盲信旧 refs 上另一个分支的 isHead: true。
   */
  function resolveTransactionalHeadLocalBranchEntry(
    snapshot: RepoSnapshot,
    refs: RefTreeSnapshot | null,
  ): { consistent: boolean; headEntry: RefEntry | null } {
    if (refs === null) {
      return { consistent: false, headEntry: null };
    }
    if (
      refs.repoId !== snapshot.repoId ||
      refs.stateVersion !== snapshot.stateVersion
    ) {
      return { consistent: false, headEntry: null };
    }

    const snapHeadOid =
      snapshot.headOid !== null && snapshot.headOid.trim().length > 0
        ? snapshot.headOid.trim().toLowerCase()
        : null;
    const refsHeadOid =
      refs.headOid !== null && refs.headOid.trim().length > 0
        ? refs.headOid.trim().toLowerCase()
        : null;
    if (
      snapHeadOid !== null &&
      refsHeadOid !== null &&
      refsHeadOid !== snapHeadOid
    ) {
      return { consistent: false, headEntry: null };
    }

    if (snapshot.headKind !== 'Normal') {
      return { consistent: true, headEntry: null };
    }

    if (snapshot.headBranch === null || snapshot.headBranch.trim().length === 0) {
      return { consistent: false, headEntry: null };
    }

    const rawBranch = snapshot.headBranch.trim();
    const expectedShort = rawBranch.startsWith('refs/heads/')
      ? rawBranch.slice('refs/heads/'.length)
      : rawBranch;
    const expectedFull = rawBranch.startsWith('refs/heads/')
      ? rawBranch
      : `refs/heads/${rawBranch}`;

    const refsHeadRef =
      refs.headRef !== null && refs.headRef.trim().length > 0
        ? refs.headRef.trim()
        : null;
    if (refsHeadRef !== expectedFull) {
      return { consistent: false, headEntry: null };
    }

    const matched =
      refs.localBranches.find(
        (entry) =>
          entry.fullName === expectedFull || entry.shortName === expectedShort,
      ) ?? null;
    if (matched === null) {
      return { consistent: false, headEntry: null };
    }

    // 拒绝旧 refs 将其他分支标为 HEAD 的不一致树
    const anotherBranchMarkedHead = refs.localBranches.some(
      (entry) => entry.isHead && entry !== matched,
    );
    if (anotherBranchMarkedHead) {
      return { consistent: false, headEntry: null };
    }

    const entryTargetOid = matched.targetOid.trim().toLowerCase();
    if (
      snapHeadOid !== null &&
      entryTargetOid.length > 0 &&
      entryTargetOid !== snapHeadOid
    ) {
      return { consistent: false, headEntry: null };
    }

    return { consistent: true, headEntry: matched };
  }

  /** 从 RepoSnapshot 与 RefTreeSnapshot 派生当前分支、上游三态与 ahead/behind 差值 */
  export function deriveSyncBranchTrackingInfo(
    snapshot: RepoSnapshot | null,
    refs: RefTreeSnapshot | null,
    explicitUpstreamStatus?: SyncUpstreamStatus,
  ): SyncBranchTrackingInfo {
    if (snapshot === null) {
      return {
        hasRepo: false,
        repoId: null,
        headKind: null,
        branchName: null,
        headDisplayLabel: '未打开仓库',
        upstreamStatus: 'unknown',
        upstreamFullName: null,
        upstreamDisplayName: null,
        remoteName: null,
        ahead: 0,
        behind: 0,
        diverged: false,
        hasAheadBehind: false,
        lastFetchTimestampMs: null,
      };
    }

    const shortOid =
      snapshot.headOid && snapshot.headOid.trim().length > 0
        ? snapshot.headOid.trim().slice(0, 7)
        : null;
    const branchName =
      snapshot.headKind === 'Normal' &&
      snapshot.headBranch !== null &&
      snapshot.headBranch.trim().length > 0
        ? snapshot.headBranch.trim()
        : null;

    let headDisplayLabel: string;
    switch (snapshot.headKind) {
      case 'Normal':
        headDisplayLabel = branchName ?? shortOid ?? 'HEAD';
        break;
      case 'Unborn':
        headDisplayLabel = `Unborn (${snapshot.headBranch ?? 'main'})`;
        break;
      case 'Detached':
        headDisplayLabel = shortOid ? `Detached @ ${shortOid}` : 'Detached HEAD';
        break;
    }

    const { consistent, headEntry } = resolveTransactionalHeadLocalBranchEntry(
      snapshot,
      refs,
    );

    const rawUpstream =
      consistent &&
      headEntry !== null &&
      headEntry.upstreamFullName !== null &&
      headEntry.upstreamFullName.trim().length > 0
        ? headEntry.upstreamFullName.trim()
        : null;

    let upstreamStatus: SyncUpstreamStatus;
    if (explicitUpstreamStatus !== undefined) {
      // 若外部传入的 refs 与当前 Normal 快照事务不一致，拒绝降级为 'none'
      if (
        snapshot.headKind === 'Normal' &&
        refs !== null &&
        !consistent &&
        explicitUpstreamStatus === 'none'
      ) {
        upstreamStatus = 'unknown';
      } else {
        upstreamStatus = explicitUpstreamStatus;
      }
    } else if (snapshot.headKind !== 'Normal') {
      upstreamStatus = 'none';
    } else if (!consistent || headEntry === null) {
      upstreamStatus = 'unknown';
    } else {
      upstreamStatus = rawUpstream !== null ? 'configured' : 'none';
    }

    const upstreamDisplayName = formatUpstreamDisplayName(rawUpstream);
    const inferredRemote =
      consistent &&
      headEntry?.remoteName &&
      headEntry.remoteName.trim().length > 0
        ? headEntry.remoteName.trim()
        : upstreamDisplayName !== null && upstreamDisplayName.includes('/')
          ? upstreamDisplayName.split('/')[0]
          : null;

    const ab = consistent ? (headEntry?.aheadBehind ?? null) : null;
    const ahead = ab !== null ? Math.max(0, ab.ahead) : 0;
    const behind = ab !== null ? Math.max(0, ab.behind) : 0;
    const diverged = ab !== null ? ab.diverged || (ahead > 0 && behind > 0) : false;

    return {
      hasRepo: true,
      repoId: snapshot.repoId,
      headKind: snapshot.headKind,
      branchName,
      headDisplayLabel,
      upstreamStatus,
      upstreamFullName: rawUpstream,
      upstreamDisplayName,
      remoteName: inferredRemote,
      ahead,
      behind,
      diverged,
      hasAheadBehind: ab !== null,
      lastFetchTimestampMs: consistent && refs !== null ? refs.lastFetchTimestampMs : null,
    };
  }

  /**
   * 构造普通 Fetch 请求载荷（修复 11B 残余 R2-P0-01）：
   * 除非调用方显式指定 `prune: true`，默认严格输出 `prune: false`，遵循用户 Git 配置。
   */
  export function buildFetchTriggerPayload(params: {
    repoId: string;
    remoteName?: string | null;
    prune?: boolean;
    authMode?: SyncAuthMode;
    expectedStateVersion: number;
  }): SyncFetchTriggerPayload {
    return {
      repoId: params.repoId,
      remoteName: params.remoteName ?? null,
      prune: params.prune === true,
      authMode: params.authMode ?? 'foregroundInteractive',
      expectedStateVersion: params.expectedStateVersion,
    };
  }

  /**
   * 构造 Pull 请求载荷（严格对齐冻结 PullStrategy 枚举，修复 C-R1-P1-01）：
   * - 默认输出 `remoteName: null, branchName: null`，让 Git 完整尊重当前分支的上游跟踪配置（含异名上游如本地 work 跟踪 upstream/main）；
   * - 仅当调用方显式传入用户选定的远端或分支目标时才传递非空值，普通 Pull 绝不拼接本地分支短名。
   */
  export function buildPullTriggerPayload(params: {
    repoId: string;
    remoteName?: string | null;
    branchName?: string | null;
    strategy: PullStrategy;
    authMode?: SyncAuthMode;
    expectedStateVersion: number;
  }): SyncPullTriggerPayload {
    const explicitRemoteName =
      typeof params.remoteName === 'string' && params.remoteName.trim().length > 0
        ? params.remoteName.trim()
        : null;
    const explicitBranchName =
      typeof params.branchName === 'string' && params.branchName.trim().length > 0
        ? params.branchName.trim()
        : null;
    return {
      repoId: params.repoId,
      remoteName: explicitRemoteName,
      branchName: explicitBranchName,
      strategy: params.strategy,
      authMode: params.authMode ?? 'foregroundInteractive',
      expectedStateVersion: params.expectedStateVersion,
    };
  }

  /** 将同步结构化错误格式化为脱敏、可读的中文错误说明 */
  export function formatSyncErrorMessage(error: CommandError): string {
    const sanitized = redactCommandError(error);
    const prefixMap: Readonly<Record<CommandError['code'], string>> = {
      AuthFailed: '远端认证失败',
      Cancelled: '同步已取消',
      ExternalLock: '仓库正被外部进程锁定',
      StaleState: '仓库状态已变化，请刷新后重试',
      RepoConflict: '检测到合并或变基冲突',
      HookFailed: 'Git Hook 执行拒绝',
      GitCliFailed: 'Git 同步执行失败',
      InvalidInput: '同步参数无效',
      IoError: '本地文件或网络 I/O 失败',
      SerializationError: '同步响应解析失败',
      NotImplemented: '功能尚未接入',
      Internal: '同步过程发生内部错误',
    };
    const label = prefixMap[sanitized.code];
    const detail = sanitized.message.trim();
    return detail.length > 0 ? `${label}：${detail}` : label;
  }

  /** 将阶段名格式化为中文可读标签 */
  export function formatSyncPhaseLabel(
    phase: string | null,
    kind: SyncOperationKind | null,
  ): string {
    if (isSyncAuthWaitingPhase(phase)) {
      return '等待系统认证';
    }
    const raw = phase?.trim() ?? '';
    if (raw.length === 0) {
      if (kind === 'pull') {
        return '正在 Pull';
      }
      if (kind === 'push') {
        return '正在 Push';
      }
      return '正在 Fetch';
    }
    const lower = raw.toLowerCase();
    if (lower === 'fetching') {
      return '正在 Fetch';
    }
    if (lower === 'pulling') {
      return '正在 Pull';
    }
    if (lower === 'pushing') {
      return '正在 Push';
    }
    if (lower === 'cancelling') {
      return '正在取消';
    }
    return redactActivityText(raw);
  }

  function resolveWaveSet(
    option: DeliveredWavesOption | undefined,
  ): ReadonlySet<string> | null {
    if (option === 'all') {
      return null;
    }
    if (option === 'current_baseline') {
      return new Set(['10P']);
    }
    if (option === undefined) {
      return SYNC_DEFAULT_DELIVERED_WAVES;
    }
    return option instanceof Set ? option : new Set<string>(option);
  }

  function resolveActionIdSet(
    ids: ReadonlySet<string> | readonly string[] | undefined,
  ): ReadonlySet<string> | undefined {
    if (ids === undefined) {
      return undefined;
    }
    return ids instanceof Set ? ids : new Set<string>(ids);
  }

  function formatActionShortcut(
    actionId: string,
    platform: KeyboardPlatform,
  ): string | null {
    const action = getActionById(actionId);
    if (!action) {
      return null;
    }
    const raw =
      platform === 'macos' ? action.macosShortcut : action.windowsShortcut;
    if (!raw) {
      return null;
    }
    const normalized = normalizeShortcut(raw);
    return normalized.length > 0 ? normalized : null;
  }

  /**
   * 评估 remote.fetch / remote.pull 的统一启用能力：
   * 复用 ACTION_CATALOG 的 enabledWhen 与 actionsStore 的 evaluateActionEnablement / canExecute 裁决逻辑。
   */
  export function evaluateSyncActionCapability(
    actionId: typeof SYNC_ACTION_IDS.FETCH | typeof SYNC_ACTION_IDS.PULL,
    ctx: ActionRuntimeContext,
    options: {
      snapshot: RepoSnapshot | null;
      tracking: SyncBranchTrackingInfo;
      syncActive: boolean;
      actions?: ActionsStore;
      syncWithStore?: boolean;
      deliveredWaves?: DeliveredWavesOption;
      deliveredActionIds?: ReadonlySet<string> | readonly string[];
      explicitOverride?: boolean;
      platform?: KeyboardPlatform;
    },
  ): SyncActionCapability {
    const platform = options.platform ?? detectKeyboardPlatform();
    const action = getActionById(actionId);
    const shortcutLabel = formatActionShortcut(actionId, platform);
    const baseTitle = action
      ? shortcutLabel
        ? `${action.title} (${shortcutLabel})`
        : action.title
      : actionId;

    if (!action) {
      return {
        actionId,
        enabled: false,
        reason: '未注册的同步动作',
        shortcutLabel,
        title: `${baseTitle} — 未注册的同步动作`,
      };
    }

    if (options.syncActive) {
      return {
        actionId,
        enabled: false,
        reason: '同步操作正在进行中，请等待完成或先取消',
        shortcutLabel,
        title: `${baseTitle} — 同步操作正在进行中，请等待完成或先取消`,
      };
    }

    if (options.explicitOverride === false) {
      return {
        actionId,
        enabled: false,
        reason: '当前状态不可执行此同步操作',
        shortcutLabel,
        title: `${baseTitle} — 当前状态不可执行此同步操作`,
      };
    }

    const waveSet = resolveWaveSet(options.deliveredWaves);
    const extraIds = resolveActionIdSet(options.deliveredActionIds);

    // 1. 严格按 ACTION_CATALOG.enabledWhen 给出明确中文禁用原因
    if (action.enabledWhen.requiresRepo && !ctx.hasRepo) {
      return {
        actionId,
        enabled: false,
        reason: '请先打开本地仓库',
        shortcutLabel,
        title: `${baseTitle} — 请先打开本地仓库`,
      };
    }

    if (action.enabledWhen.disabledDuringBusy && ctx.isBusy) {
      return {
        actionId,
        enabled: false,
        reason: '仓库正在执行其他操作，请稍候',
        shortcutLabel,
        title: `${baseTitle} — 仓库正在执行其他操作，请稍候`,
      };
    }

    if (actionId === SYNC_ACTION_IDS.PULL) {
      const snap = options.snapshot;
      if (snap !== null && (snap.operationKind !== 'None' || snap.conflictCount > 0)) {
        const msg = '仓库存在进行中的合并/变基或未解决冲突，请先处理后再 Pull';
        return {
          actionId,
          enabled: false,
          reason: msg,
          shortcutLabel,
          title: `${baseTitle} — ${msg}`,
        };
      }
      if (snap !== null && snap.headKind === 'Detached') {
        const msg = '当前处于分离头状态，无法直接 Pull';
        return {
          actionId,
          enabled: false,
          reason: msg,
          shortcutLabel,
          title: `${baseTitle} — ${msg}`,
        };
      }
      if (action.enabledWhen.requiresUpstream && !ctx.hasUpstream) {
        const msg =
          options.tracking.upstreamStatus === 'unknown'
            ? '正在确认上游跟踪分支状态，暂不可 Pull'
            : '当前分支尚未配置上游远端跟踪分支';
        return {
          actionId,
          enabled: false,
          reason: msg,
          shortcutLabel,
          title: `${baseTitle} — ${msg}`,
        };
      }
    }

    // 2. 与 actionsStore 能力裁决对齐（当绑定隔离 store 或显式启用 syncWithStore 时委托 canExecute）
    if (options.syncWithStore === true && options.actions !== undefined) {
      if (!options.actions.canExecute(actionId, ctx)) {
        const msg = options.actions.hasHandler(actionId)
          ? '当前上下文下不可执行此操作'
          : '当前动作未绑定处理器或未在当前波次开放';
        return {
          actionId,
          enabled: false,
          reason: msg,
          shortcutLabel,
          title: `${baseTitle} — ${msg}`,
        };
      }
    } else if (
      waveSet !== null &&
      !evaluateActionEnablement(action, ctx, waveSet, extraIds)
    ) {
      const msg = `动作未在当前波次开放（计划 ${action.implementedInWave}）`;
      return {
        actionId,
        enabled: false,
        reason: msg,
        shortcutLabel,
        title: `${baseTitle} — ${msg}`,
      };
    }

    return {
      actionId,
      enabled: true,
      reason: null,
      shortcutLabel,
      title: baseTitle,
    };
  }

  function isEventTargetInside(
    container: HTMLElement | null,
    target: EventTarget | null,
  ): boolean {
    if (container === null || target === null || typeof target !== 'object') {
      return false;
    }
    if (container === target) {
      return true;
    }
    if (
      typeof Node !== 'undefined' &&
      typeof container.contains === 'function' &&
      target instanceof Node
    ) {
      return container.contains(target);
    }
    let cursor: unknown = target;
    while (cursor !== null && typeof cursor === 'object') {
      if (cursor === container) {
        return true;
      }
      const parentNode: unknown = Reflect.get(cursor, 'parentNode');
      const parent: unknown = Reflect.get(cursor, 'parent');
      cursor = parentNode ?? parent ?? null;
    }
    return false;
  }
</script>

<script lang="ts">
  // 工具栏同步控件实现：Fetch（默认 prune: false）、Pull（Merge / Rebase 下拉）、分支与上游差值、AuthWaiting 提示、进度与取消
  import { untrack } from 'svelte';

  let {
    snapshot = null,
    refs = null,
    upstreamStatus = undefined,
    syncState = null,
    pullStrategy = undefined,
    actions = undefined,
    focusScope = undefined,
    isTextInputFocused = undefined,
    syncActionEnablementWithStore = undefined,
    deliveredWaves = undefined,
    deliveredActionIds = undefined,
    isBusy = false,
    canFetch = undefined,
    canPull = undefined,
    canCancel = true,
    showBranchSummary = true,
    platform = detectKeyboardPlatform(),
    onFetch = undefined,
    onPull = undefined,
    onPullStrategyChange = undefined,
    onCancel = undefined,
    onDismissError = undefined,
  }: SyncProps = $props();

  const resolvedActions = $derived<ActionsStore>(actions ?? actionsStore);
  const shouldSyncWithActionsStore = $derived<boolean>(
    syncActionEnablementWithStore ??
      (actions !== undefined &&
        actions !== actionsStore &&
        deliveredWaves === undefined &&
        deliveredActionIds === undefined),
  );

  let localPullStrategy = $state<PullStrategy>(
    untrack(() => pullStrategy ?? 'merge'),
  );
  let pullMenuOpen = $state<boolean>(false);
  let pendingKind = $state<'fetch' | 'pull' | null>(null);
  let localCancelling = $state<boolean>(false);
  let localError = $state<CommandError | null>(null);
  let dismissedExternalErrorRef = $state<CommandError | null>(null);

  let pullDropdownRootEl = $state<HTMLDivElement | null>(null);
  let pullToggleBtnEl = $state<HTMLButtonElement | null>(null);

  // 受控 pullStrategy 变化时同步内部状态
  $effect(() => {
    const ext = pullStrategy;
    if (ext !== undefined) {
      untrack(() => {
        localPullStrategy = ext;
      });
    }
  });

  // 外部错误变更时清除旧的忽略标记
  $effect(() => {
    const extErr = syncState?.lastError ?? null;
    if (extErr !== dismissedExternalErrorRef && extErr === null) {
      untrack(() => {
        dismissedExternalErrorRef = null;
      });
    }
  });

  const activePullStrategy = $derived<PullStrategy>(
    pullStrategy ?? localPullStrategy,
  );

  const activePullOption = $derived<PullStrategyOption>(
    PULL_STRATEGY_OPTIONS.find((opt) => opt.value === activePullStrategy) ??
      PULL_STRATEGY_OPTIONS[0],
  );

  const tracking = $derived<SyncBranchTrackingInfo>(
    deriveSyncBranchTrackingInfo(snapshot, refs, upstreamStatus),
  );

  const externalRelevantActive = $derived<boolean>(
    syncState !== null &&
      syncState.active &&
      (syncState.kind === null ||
        syncState.kind === 'fetch' ||
        syncState.kind === 'pull'),
  );

  const anyExternalSyncActive = $derived<boolean>(
    syncState !== null && syncState.active,
  );

  const isRunning = $derived<boolean>(
    externalRelevantActive || pendingKind !== null,
  );

  const activeKind = $derived<SyncOperationKind | null>(
    externalRelevantActive ? (syncState?.kind ?? pendingKind) : pendingKind,
  );

  const activeOperationId = $derived<string | null>(
    externalRelevantActive ? (syncState?.operationId ?? null) : null,
  );

  const activePhase = $derived<string | null>(
    externalRelevantActive
      ? (syncState?.phase ?? (activeKind === 'pull' ? 'Pulling' : 'Fetching'))
      : pendingKind === 'pull'
        ? 'Pulling'
        : pendingKind === 'fetch'
          ? 'Fetching'
          : null,
  );

  const activePercent = $derived<number | null>(
    externalRelevantActive &&
      typeof syncState?.percent === 'number' &&
      Number.isFinite(syncState.percent)
      ? Math.max(0, Math.min(100, Math.round(syncState.percent)))
      : null,
  );

  const isAuthWaiting = $derived<boolean>(
    externalRelevantActive &&
      (syncState?.authWaiting === true || isSyncAuthWaitingPhase(syncState?.phase)),
  );

  const authWaitingHint = $derived<string>(
    redactActivityText(
      syncState?.authPromptHint && syncState.authPromptHint.trim().length > 0
        ? syncState.authPromptHint
        : '正在等待系统凭据助手或 SSH 交互认证完成…',
    ),
  );

  const activeProgressMessage = $derived<string | null>(
    externalRelevantActive &&
      syncState?.message !== null &&
      syncState?.message !== undefined &&
      syncState.message.trim().length > 0
      ? redactActivityText(syncState.message.trim())
      : null,
  );

  const isCancelling = $derived<boolean>(
    (externalRelevantActive && syncState?.cancelling === true) || localCancelling,
  );

  let lastTrackedSyncOperationId: string | null = null;
  // 外部同步结束或切换至新 operationId 时复位本地取消中标志，避免影响下一次同步取消按钮
  $effect(() => {
    const running = isRunning;
    const currentOpId = activeOperationId;
    if (!running || currentOpId !== lastTrackedSyncOperationId) {
      lastTrackedSyncOperationId = currentOpId;
      untrack(() => {
        localCancelling = false;
      });
    }
  });

  const effectiveError = $derived<CommandError | null>(
    localError !== null
      ? localError
      : syncState?.lastError !== null &&
          syncState?.lastError !== undefined &&
          syncState.lastError !== dismissedExternalErrorRef &&
          (syncState.kind === null ||
            syncState.kind === 'fetch' ||
            syncState.kind === 'pull')
        ? redactCommandError(syncState.lastError)
        : null,
  );

  const runtimeContext = $derived.by<ActionRuntimeContext>(() => {
    const snap = snapshot;
    return {
      focusScope: focusScope ?? resolvedActions.activeFocusScope,
      isTextInputFocused:
        isTextInputFocused ?? resolvedActions.isTextInputFocused,
      hasRepo: snap !== null,
      hasSelection: false,
      hasStagedChanges: snap !== null && snap.allowedActions.hasStagedChanges,
      hasUnstagedChanges: snap !== null && snap.allowedActions.canStage,
      hasActiveOperation: snap !== null && snap.operationKind !== 'None',
      hasUpstream: tracking.upstreamStatus === 'configured',
      isBusy: isBusy || anyExternalSyncActive || pendingKind !== null,
    };
  });

  const fetchCapability = $derived<SyncActionCapability>(
    evaluateSyncActionCapability(SYNC_ACTION_IDS.FETCH, runtimeContext, {
      snapshot,
      tracking,
      syncActive: anyExternalSyncActive || pendingKind !== null,
      actions: resolvedActions,
      syncWithStore: shouldSyncWithActionsStore,
      deliveredWaves,
      deliveredActionIds,
      explicitOverride: canFetch,
      platform,
    }),
  );

  const pullCapability = $derived<SyncActionCapability>(
    evaluateSyncActionCapability(SYNC_ACTION_IDS.PULL, runtimeContext, {
      snapshot,
      tracking,
      syncActive: anyExternalSyncActive || pendingKind !== null,
      actions: resolvedActions,
      syncWithStore: shouldSyncWithActionsStore,
      deliveredWaves,
      deliveredActionIds,
      explicitOverride: canPull,
      platform,
    }),
  );

  function closePullMenu(restoreFocus = false): void {
    if (!pullMenuOpen) {
      return;
    }
    pullMenuOpen = false;
    if (restoreFocus) {
      pullToggleBtnEl?.focus();
    }
  }

  // Pull 策略菜单展开时监听 Escape 与外部点击自动关闭
  $effect(() => {
    if (!pullMenuOpen || typeof window === 'undefined') {
      return undefined;
    }
    const handleWindowKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        closePullMenu(true);
      }
    };
    const handleWindowPointerDown = (event: Event): void => {
      if (!isEventTargetInside(pullDropdownRootEl, event.target)) {
        closePullMenu(false);
      }
    };
    window.addEventListener('keydown', handleWindowKeyDown);
    window.addEventListener('pointerdown', handleWindowPointerDown);
    window.addEventListener('click', handleWindowPointerDown);
    return () => {
      window.removeEventListener('keydown', handleWindowKeyDown);
      window.removeEventListener('pointerdown', handleWindowPointerDown);
      window.removeEventListener('click', handleWindowPointerDown);
    };
  });

  async function handleFetchClick(): Promise<void> {
    if (!fetchCapability.enabled || snapshot === null) {
      return;
    }
    closePullMenu(false);
    localError = null;
    localCancelling = false;
    pendingKind = 'fetch';

    // 修复 R2-P0-01：普通 Fetch 严禁默认强制 prune: true，显式传入 prune: DEFAULT_FETCH_PRUNE (false)
    const payload = buildFetchTriggerPayload({
      repoId: snapshot.repoId,
      remoteName: tracking.remoteName,
      prune: DEFAULT_FETCH_PRUNE,
      authMode: 'foregroundInteractive',
      expectedStateVersion: snapshot.stateVersion,
    });

    try {
      if (onFetch !== undefined) {
        await onFetch(payload);
      } else if (resolvedActions.hasHandler(SYNC_ACTION_IDS.FETCH)) {
        const res = await resolvedActions.dispatchAction(
          SYNC_ACTION_IDS.FETCH,
          runtimeContext,
        );
        if (!res.executed && res.error) {
          localError = redactCommandError(res.error);
        }
      }
    } catch (err) {
      const normalized = redactCommandError(normalizeCommandError(err));
      if (normalized.code !== 'Cancelled') {
        localError = normalized;
      }
    } finally {
      pendingKind = null;
      localCancelling = false;
    }
  }

  async function handlePullClick(
    strategyOverride?: PullStrategy,
  ): Promise<void> {
    if (!pullCapability.enabled || snapshot === null) {
      return;
    }
    const strategyToUse = strategyOverride ?? activePullStrategy;
    closePullMenu(false);
    localError = null;
    localCancelling = false;
    pendingKind = 'pull';

    // 修复 C-R1-P1-01：普通 Pull 不传 remoteName 与 branchName，绝不拼接本地分支短名，
    // 让 Git 完整尊重当前分支配置的上游跟踪关系（如本地 work 跟踪 upstream/main）。
    const payload = buildPullTriggerPayload({
      repoId: snapshot.repoId,
      remoteName: null,
      branchName: null,
      strategy: strategyToUse,
      authMode: 'foregroundInteractive',
      expectedStateVersion: snapshot.stateVersion,
    });

    try {
      if (onPull !== undefined) {
        await onPull(payload);
      } else if (resolvedActions.hasHandler(SYNC_ACTION_IDS.PULL)) {
        const res = await resolvedActions.dispatchAction(
          SYNC_ACTION_IDS.PULL,
          runtimeContext,
        );
        if (!res.executed && res.error) {
          localError = redactCommandError(res.error);
        }
      }
    } catch (err) {
      const normalized = redactCommandError(normalizeCommandError(err));
      if (normalized.code !== 'Cancelled') {
        localError = normalized;
      }
    } finally {
      pendingKind = null;
      localCancelling = false;
    }
  }

  function handleSelectPullStrategy(strategy: PullStrategy): void {
    localPullStrategy = strategy;
    onPullStrategyChange?.(strategy);
    closePullMenu(true);
  }

  async function handleCancelClick(): Promise<void> {
    if (!isRunning || isCancelling || !canCancel || onCancel === undefined) {
      return;
    }
    const targetOpId = activeOperationId;
    localCancelling = true;
    try {
      const accepted = await onCancel(targetOpId);
      // 修复 P2-02：取消回调返回 false 时立即复位 localCancelling，允许用户在同一次操作中重新点击取消
      if (accepted === false && activeOperationId === targetOpId) {
        localCancelling = false;
      }
    } catch (err) {
      localError = redactCommandError(normalizeCommandError(err));
      if (activeOperationId === targetOpId) {
        localCancelling = false;
      }
    }
  }

  function handleDismissError(): void {
    if (localError !== null) {
      localError = null;
    }
    if (syncState?.lastError) {
      dismissedExternalErrorRef = syncState.lastError;
    }
    onDismissError?.();
  }
</script>

<div
  class="toolbar-sync-root"
  data-testid="toolbar-sync-root"
  data-sync-active={isRunning ? 'true' : 'false'}
  data-sync-kind={activeKind ?? ''}
  data-pull-strategy={activePullStrategy}
  data-upstream-status={tracking.upstreamStatus}
>
  {#if showBranchSummary}
    <div
      class="sync-tracking-summary"
      data-testid="sync-tracking-summary"
      title={tracking.upstreamDisplayName
        ? `${tracking.headDisplayLabel} ⇄ ${tracking.upstreamDisplayName}`
        : tracking.headDisplayLabel}
    >
      <span
        class={[
          'sync-branch-label',
          tracking.headKind === 'Detached' && 'sync-branch-detached',
        ]}
        data-testid="sync-current-branch"
      >
        {tracking.headDisplayLabel}
      </span>

      {#if tracking.hasRepo}
        <span class="sync-tracking-arrow" aria-hidden="true">⇄</span>
        {#if tracking.upstreamStatus === 'configured' && tracking.upstreamDisplayName}
          <span
            class="sync-upstream-label"
            data-testid="sync-upstream-name"
            title={tracking.upstreamFullName ?? tracking.upstreamDisplayName}
          >
            {tracking.upstreamDisplayName}
          </span>
        {:else if tracking.upstreamStatus === 'none'}
          <span
            class="sync-upstream-label sync-upstream-none"
            data-testid="sync-upstream-name"
          >
            未配置上游
          </span>
        {:else}
          <span
            class="sync-upstream-label sync-upstream-unknown"
            data-testid="sync-upstream-name"
          >
            上游待确认
          </span>
        {/if}

        {#if tracking.hasAheadBehind || tracking.ahead > 0 || tracking.behind > 0}
          <span
            class="sync-ahead-behind"
            data-testid="sync-ahead-behind"
            aria-label={`领先 ${tracking.ahead} 个提交，落后 ${tracking.behind} 个提交`}
          >
            <span
              class="sync-delta-badge sync-delta-ahead"
              data-testid="sync-ahead-count"
              title={`领先上游 ${tracking.ahead} 个提交`}
            >
              ↑{tracking.ahead}
            </span>
            <span
              class="sync-delta-badge sync-delta-behind"
              data-testid="sync-behind-count"
              title={`落后上游 ${tracking.behind} 个提交`}
            >
              ↓{tracking.behind}
            </span>
            {#if tracking.diverged}
              <span
                class="sync-delta-badge sync-delta-diverged"
                data-testid="sync-diverged-badge"
                title="本地与上游已分叉"
              >
                分叉
              </span>
            {/if}
          </span>
        {/if}
      {/if}
    </div>
  {/if}

  <div class="sync-controls" role="group" aria-label="远端拉取操作">
    <!-- Fetch 按钮（普通 Fetch 严禁默认强制 prune: true） -->
    <button
      type="button"
      class="sync-btn"
      data-testid="sync-fetch-btn"
      data-action-id={SYNC_ACTION_IDS.FETCH}
      disabled={!fetchCapability.enabled}
      aria-disabled={!fetchCapability.enabled ? 'true' : undefined}
      aria-busy={isRunning && activeKind === 'fetch' ? 'true' : undefined}
      title={fetchCapability.title}
      onclick={() => void handleFetchClick()}
    >
      <span class="sync-btn-label">Fetch</span>
    </button>

    <!-- Pull 组合按钮：左侧主按钮按当前策略执行 Pull，右侧下拉切换 Merge / Rebase -->
    <div
      class="sync-pull-split"
      data-testid="sync-pull-split"
      {@attach (node) => {
        pullDropdownRootEl = node;
        return () => {
          pullDropdownRootEl = null;
        };
      }}
    >
      <button
        type="button"
        class="sync-btn sync-pull-main-btn"
        data-testid="sync-pull-btn"
        data-action-id={SYNC_ACTION_IDS.PULL}
        data-pull-strategy={activePullStrategy}
        disabled={!pullCapability.enabled}
        aria-disabled={!pullCapability.enabled ? 'true' : undefined}
        aria-busy={isRunning && activeKind === 'pull' ? 'true' : undefined}
        title={`${pullCapability.title}（当前策略：${activePullOption.shortLabel}）`}
        onclick={() => void handlePullClick()}
      >
        <span class="sync-btn-label">Pull</span>
        <span
          class="sync-strategy-chip"
          data-testid="sync-pull-strategy-badge"
        >
          {activePullOption.shortLabel}
        </span>
        {#if tracking.behind > 0}
          <span
            class="sync-btn-count"
            data-testid="sync-pull-behind-badge"
          >
            ↓{tracking.behind}
          </span>
        {/if}
      </button>

      <button
        type="button"
        class={[
          'sync-btn',
          'sync-pull-toggle-btn',
          pullMenuOpen && 'sync-btn-active',
        ]}
        data-testid="sync-pull-strategy-toggle"
        aria-label="选择 Pull 策略"
        aria-haspopup="menu"
        aria-expanded={pullMenuOpen}
        disabled={!tracking.hasRepo || isRunning}
        title="切换 Pull 策略（Merge / Rebase）"
        {@attach (node) => {
          pullToggleBtnEl = node;
          return () => {
            pullToggleBtnEl = null;
          };
        }}
        onclick={() => {
          pullMenuOpen = !pullMenuOpen;
        }}
      >
        <span aria-hidden="true">▾</span>
      </button>

      {#if pullMenuOpen}
        <div
          class="sync-strategy-menu"
          role="menu"
          aria-label="Pull 策略选择"
          data-testid="sync-pull-strategy-menu"
        >
          <div class="sync-strategy-menu-header">选择 Pull 策略</div>
          {#each PULL_STRATEGY_OPTIONS as option (option.value)}
            {@const isSelected = activePullStrategy === option.value}
            <button
              type="button"
              role="menuitemradio"
              aria-checked={isSelected}
              class={[
                'sync-strategy-option',
                isSelected && 'sync-strategy-option-selected',
              ]}
              data-testid={`sync-pull-strategy-${option.value}`}
              data-strategy-value={option.value}
              onclick={() => handleSelectPullStrategy(option.value)}
            >
              <span class="sync-strategy-option-top">
                <span class="sync-strategy-check" aria-hidden="true">
                  {isSelected ? '✓' : ''}
                </span>
                <span class="sync-strategy-option-label">{option.label}</span>
              </span>
              <span class="sync-strategy-option-desc">{option.description}</span>
            </button>
          {/each}
        </div>
      {/if}
    </div>
  </div>

  {#if isRunning}
    <div
      class={[
        'sync-progress-region',
        isAuthWaiting && 'sync-progress-auth-waiting',
      ]}
      role="status"
      aria-live="polite"
      data-testid="sync-progress-region"
      data-auth-waiting={isAuthWaiting ? 'true' : 'false'}
    >
      <span class="sync-progress-phase" data-testid="sync-progress-phase">
        {formatSyncPhaseLabel(activePhase, activeKind)}
      </span>

      {#if activePercent !== null}
        <span class="sync-progress-percent" data-testid="sync-progress-percent">
          {activePercent}%
        </span>
      {/if}

      {#if isAuthWaiting}
        <span
          class="sync-auth-waiting-badge"
          data-testid="sync-auth-waiting"
          title={authWaitingHint}
        >
          等待系统认证：{authWaitingHint}
        </span>
      {:else if activeProgressMessage}
        <span
          class="sync-progress-message"
          data-testid="sync-progress-message"
          title={activeProgressMessage}
        >
          {activeProgressMessage}
        </span>
      {/if}

      {#if canCancel}
        <button
          type="button"
          class="sync-cancel-btn"
          data-testid="sync-cancel-btn"
          disabled={isCancelling}
          aria-busy={isCancelling ? 'true' : undefined}
          onclick={() => void handleCancelClick()}
        >
          {isCancelling ? '取消中…' : '取消'}
        </button>
      {/if}
    </div>
  {/if}

  {#if effectiveError !== null}
    <div
      class="sync-error-banner"
      role="alert"
      data-testid="sync-error-banner"
      data-error-code={effectiveError.code}
    >
      <span
        class="sync-error-text"
        title={formatSyncErrorMessage(effectiveError)}
      >
        {formatSyncErrorMessage(effectiveError)}
      </span>
      <button
        type="button"
        class="sync-error-dismiss"
        data-testid="sync-error-dismiss"
        aria-label="关闭同步错误提示"
        onclick={handleDismissError}
      >
        关闭
      </button>
    </div>
  {/if}
</div>

<style>
  .toolbar-sync-root {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    flex-shrink: 0;
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    color: var(--text-primary);
  }

  .sync-tracking-summary {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    max-width: 320px;
    min-width: 0;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-pill);
    background: var(--bg-surface);
  }

  .sync-branch-label,
  .sync-upstream-label {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .sync-branch-label {
    font-weight: 600;
    color: var(--text-primary);
  }

  .sync-branch-detached {
    color: var(--status-warning-text);
  }

  .sync-tracking-arrow {
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .sync-upstream-label {
    color: var(--text-secondary);
  }

  .sync-upstream-none,
  .sync-upstream-unknown {
    font-family: var(--font-sans);
    color: var(--text-muted);
    flex-shrink: 0;
  }

  .sync-ahead-behind {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    flex-shrink: 0;
  }

  .sync-delta-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-delta-ahead {
    background: var(--bg-selected);
    color: var(--accent-primary);
  }

  .sync-delta-behind {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .sync-delta-diverged {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-family: var(--font-sans);
  }

  .sync-controls {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .sync-pull-split {
    position: relative;
    display: inline-flex;
    align-items: stretch;
    flex-shrink: 0;
  }

  .sync-btn {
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
    flex-shrink: 0;
  }

  .sync-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .sync-btn:focus-visible,
  .sync-cancel-btn:focus-visible,
  .sync-error-dismiss:focus-visible,
  .sync-strategy-option:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .sync-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .sync-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .sync-btn-label {
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-pull-main-btn {
    border-top-right-radius: 0;
    border-bottom-right-radius: 0;
  }

  .sync-pull-toggle-btn {
    border-top-left-radius: 0;
    border-bottom-left-radius: 0;
    border-left: none;
    padding: var(--space-1) var(--space-1);
  }

  .sync-strategy-chip {
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-btn-count {
    font-family: var(--font-mono);
    font-weight: 600;
    color: var(--status-warning-text);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-strategy-menu {
    position: absolute;
    top: calc(100% + var(--space-1));
    right: 0;
    z-index: 40;
    min-width: 230px;
    padding: var(--space-1);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    box-shadow: 0 8px 24px rgba(0, 0, 0, 0.16);
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .sync-strategy-menu-header {
    padding: var(--space-half) var(--space-2);
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-muted);
    letter-spacing: var(--letter-spacing-heading);
    white-space: nowrap;
  }

  .sync-strategy-option {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-half);
    width: 100%;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    text-align: left;
    cursor: pointer;
  }

  .sync-strategy-option:hover {
    background: var(--bg-surface-hover);
  }

  .sync-strategy-option-selected {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .sync-strategy-option-top {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    font-weight: 600;
    white-space: nowrap;
  }

  .sync-strategy-check {
    display: inline-block;
    width: 12px;
    color: var(--accent-primary);
    font-family: var(--font-mono);
  }

  .sync-strategy-option-label {
    white-space: nowrap;
  }

  .sync-strategy-option-desc {
    padding-left: 16px;
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
  }

  .sync-progress-region {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    max-width: 380px;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .sync-progress-auth-waiting {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--status-warning-text);
  }

  .sync-progress-phase,
  .sync-progress-percent {
    font-family: var(--font-mono);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-auth-waiting-badge,
  .sync-progress-message {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .sync-auth-waiting-badge {
    font-weight: 600;
  }

  .sync-cancel-btn,
  .sync-error-dismiss {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .sync-cancel-btn:hover:not(:disabled),
  .sync-error-dismiss:hover {
    background: var(--bg-surface-hover);
  }

  .sync-cancel-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  .sync-error-banner {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    max-width: 380px;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--status-error-text);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .sync-error-text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
</style>
