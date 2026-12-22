<script module lang="ts">
  // 顶部工具栏推送与显式发布控件（Push / 三态上游 Publish 门控 / 非快进拒推指引 / AuthWaiting / 进度取消与错误恢复）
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
  import type {
    RefEntry,
    RefTreeSnapshot,
    SyncAuthMode,
    SyncOperationResponse,
    SyncStreamFrame,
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
    repoId: string | null;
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
    /** 可选外层附加取消能力开关（默认 true） */
    canCancel?: boolean;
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
    /** 关闭错误或非快进提示时的回调 */
    onDismissError?: () => void;
  }

  /** 判断阶段名称是否表示前台系统认证等待（兼容 AuthWaiting / authWaiting / auth_waiting） */
  export function isPushAuthWaitingPhase(
    phase: string | null | undefined,
  ): boolean {
    if (typeof phase !== 'string') {
      return false;
    }
    const normalized = phase.trim().toLowerCase().replace(/[\s_-]+/g, '');
    return normalized === 'authwaiting';
  }

  /** 将后端 SyncStreamFrame 归约到 PushProgressState（含敏感信息脱敏） */
  export function applyPushStreamFrame(
    current: PushProgressState,
    frame: SyncStreamFrame,
  ): PushProgressState {
    if (
      current.operationId !== null &&
      frame.operationId !== current.operationId
    ) {
      return current;
    }
    switch (frame.kind) {
      case 'progress': {
        const waiting = isPushAuthWaitingPhase(frame.phase);
        const safeMsg =
          frame.message !== null ? redactActivityText(frame.message) : null;
        return {
          ...current,
          active: true,
          operationId: frame.operationId,
          kind: 'push',
          phase: frame.phase,
          percent: frame.percent,
          message: safeMsg,
          authWaiting: waiting,
          authPromptHint: waiting
            ? (safeMsg ?? '正在等待系统凭据助手或 SSH 交互认证完成…')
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
          kind: 'push',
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

  /**
   * 核对 RefTreeSnapshot 与 RepoSnapshot 的事务一致性（修复 C-R1-P1-13）：
   * - 必须同仓（repoId 相等）且版本一致（stateVersion 相等）；
   * - snapshot.headOid 与 refs.headOid 均非空时必须相等；
   * - Normal HEAD 下 refs.headRef 必须精确匹配 refs/heads/<headBranch>，
   *   查找当前分支条目时优先并严格匹配 snapshot.headBranch 且校验非空 targetOid === snapshot.headOid，
   *   绝不盲信旧 refs 上另一个分支的 isHead: true。
   */
  function resolveTransactionalHeadBranchEntry(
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

  /**
   * 严格按三态推导当前仓库推送上游状态（修复 11B 残余 R2-P1-01 与 C-R1-P1-13）：
   * - 无匹配同仓同版本且 HEAD 一致的 refs，或在 refs 中找不到当前 HEAD 本地分支时一律判定 `'unknown'`，绝不伪造 `'none'`；
   * - 仅当明确确认 `'none'` 且处于正常分支（`headKind === 'Normal'`）时 `isPublishMode` 才为 `true`。
   */
  export function derivePushUpstreamInfo(
    snapshot: RepoSnapshot | null,
    refs: RefTreeSnapshot | null,
    explicitUpstreamStatus?: PushUpstreamStatus,
  ): PushUpstreamInfo {
    if (snapshot === null) {
      return {
        hasRepo: false,
        repoId: null,
        headKind: null,
        branchName: null,
        upstreamStatus: 'unknown',
        upstreamFullName: null,
        remoteName: null,
        ahead: 0,
        behind: 0,
        diverged: false,
        isPublishMode: false,
      };
    }

    const branchName =
      snapshot.headKind === 'Normal' &&
      snapshot.headBranch !== null &&
      snapshot.headBranch.trim().length > 0
        ? snapshot.headBranch.trim()
        : null;

    const { consistent, headEntry } = resolveTransactionalHeadBranchEntry(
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

    let upstreamStatus: PushUpstreamStatus;
    if (explicitUpstreamStatus !== undefined) {
      // C-R1-P1-13：当同时提供了与当前 Normal 快照事务不一致的 refs 时，拒绝按 'none' 放行 Publish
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

    const remoteName =
      consistent &&
      headEntry?.remoteName &&
      headEntry.remoteName.trim().length > 0
        ? headEntry.remoteName.trim()
        : rawUpstream !== null && rawUpstream.startsWith('refs/remotes/')
          ? rawUpstream.slice('refs/remotes/'.length).split('/')[0] ?? null
          : null;

    const ab = consistent ? (headEntry?.aheadBehind ?? null) : null;
    const ahead = ab !== null ? Math.max(0, ab.ahead) : 0;
    const behind = ab !== null ? Math.max(0, ab.behind) : 0;
    const diverged = ab !== null ? ab.diverged || (ahead > 0 && behind > 0) : false;

    // R2-P1-01 / C-R1-P1-13 核心守卫：仅当明确确认无上游 ('none') 且当前为正常分支时才进入显式 Publish 模式
    const isPublishMode =
      upstreamStatus === 'none' &&
      snapshot.headKind === 'Normal' &&
      branchName !== null;

    return {
      hasRepo: true,
      repoId: snapshot.repoId,
      headKind: snapshot.headKind,
      branchName,
      upstreamStatus,
      upstreamFullName: rawUpstream,
      remoteName,
      ahead,
      behind,
      diverged,
      isPublishMode,
    };
  }

  /**
   * 构造 Push / Publish 触发载荷（修复 C-R1-P0-03 与 R2-P1-01）：
   * - 未经用户明确指定远端时，`remoteName` 一律输出 `null`，绝不把跟踪上游远端 `upstreamInfo.remoteName` 写入载荷，
   *   由后端按 `branch.<name>.pushRemote -> remote.pushDefault -> branch.<name>.remote -> origin` 解析；
   * - `upstreamInfo.isPublishMode === true`（明确 `'none'` 且正常分支）时，经用户显式点击 Publish 才输出 `publish: true, setUpstream: true`；
   * - `'unknown'` 或 `'configured'` 或非正常分支一律输出 `publish: false, setUpstream: false`，绝不隐式升级为 Publish。
   */
  export function buildPushTriggerPayload(params: {
    snapshot: RepoSnapshot;
    upstreamInfo: PushUpstreamInfo;
    explicitRemoteName?: string | null;
    authMode?: SyncAuthMode;
  }): PushTriggerPayload {
    const publish = params.upstreamInfo.isPublishMode;
    const setUpstream = publish;
    // publish=true 必须使用 foregroundInteractive（严格遵守 ipc_m11.ts validatePushRequest 契约）
    const authMode: SyncAuthMode = publish
      ? 'foregroundInteractive'
      : (params.authMode ?? 'foregroundInteractive');
    const explicitRemoteName =
      typeof params.explicitRemoteName === 'string' &&
      params.explicitRemoteName.trim().length > 0
        ? params.explicitRemoteName.trim()
        : null;

    return {
      repoId: params.snapshot.repoId,
      remoteName: explicitRemoteName,
      branchName: publish ? params.upstreamInfo.branchName : null,
      setUpstream,
      publish,
      authMode,
      expectedStateVersion: params.snapshot.stateVersion,
    };
  }

  /** 格式化推送阶段中文标签 */
  export function formatPushPhaseLabel(phase: string | null): string {
    if (isPushAuthWaitingPhase(phase)) {
      return '等待系统认证';
    }
    const raw = phase?.trim() ?? '';
    if (raw.length === 0 || raw.toLowerCase() === 'pushing') {
      return '正在 Push';
    }
    if (raw.toLowerCase() === 'cancelling') {
      return '正在取消';
    }
    return redactActivityText(raw);
  }

  /** 将推送结构化错误格式化为脱敏可读中文说明 */
  export function formatPushErrorMessage(error: CommandError): string {
    const sanitized = redactCommandError(error);
    const prefixMap: Readonly<Record<CommandError['code'], string>> = {
      AuthFailed: '远端认证失败',
      Cancelled: '推送已取消',
      ExternalLock: '仓库正被外部进程锁定',
      StaleState: '仓库状态已变化，请刷新后重试',
      RepoConflict: '仓库存在未解决冲突',
      HookFailed: 'Git Hook 拒绝推送',
      GitCliFailed: 'Git 推送失败',
      InvalidInput: '推送参数无效',
      IoError: '网络或本地 I/O 失败',
      SerializationError: '推送响应解析失败',
      NotImplemented: '推送功能尚未接入',
      Internal: '推送过程发生内部错误',
    };
    const label = prefixMap[sanitized.code];
    const detail = sanitized.message.trim();
    return detail.length > 0 ? `${label}：${detail}` : label;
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
      return PUSH_DEFAULT_DELIVERED_WAVES;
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

  /** 评估 remote.push 的统一启用能力（共用 ACTION_CATALOG 与 actionsStore 规则） */
  export function evaluatePushActionCapability(
    ctx: ActionRuntimeContext,
    options: {
      snapshot: RepoSnapshot | null;
      upstreamInfo: PushUpstreamInfo;
      syncActive: boolean;
      actions?: ActionsStore;
      syncWithStore?: boolean;
      deliveredWaves?: DeliveredWavesOption;
      deliveredActionIds?: ReadonlySet<string> | readonly string[];
      explicitOverride?: boolean;
      explicitSourceBranch?: string | null;
      platform?: KeyboardPlatform;
    },
  ): PushActionCapability {
    const actionId = PUSH_ACTION_IDS.PUSH;
    const platform = options.platform ?? detectKeyboardPlatform();
    const action = getActionById(actionId);
    const shortcutLabel = formatActionShortcut(actionId, platform);
    const modeLabel = options.upstreamInfo.isPublishMode ? 'Publish' : 'Push';
    const baseTitle = shortcutLabel
      ? `${modeLabel} (${shortcutLabel})`
      : modeLabel;

    if (!action) {
      return {
        actionId,
        enabled: false,
        reason: '未注册的推送动作',
        shortcutLabel,
        title: `${baseTitle} — 未注册的推送动作`,
      };
    }

    if (options.syncActive) {
      const msg = '同步操作正在进行中，请等待完成或先取消';
      return {
        actionId,
        enabled: false,
        reason: msg,
        shortcutLabel,
        title: `${baseTitle} — ${msg}`,
      };
    }

    if (options.explicitOverride === false) {
      const msg = '当前状态不可执行推送';
      return {
        actionId,
        enabled: false,
        reason: msg,
        shortcutLabel,
        title: `${baseTitle} — ${msg}`,
      };
    }

    if (action.enabledWhen.requiresRepo && !ctx.hasRepo) {
      const msg = '请先打开本地仓库';
      return {
        actionId,
        enabled: false,
        reason: msg,
        shortcutLabel,
        title: `${baseTitle} — ${msg}`,
      };
    }

    if (action.enabledWhen.disabledDuringBusy && ctx.isBusy) {
      const msg = '仓库正在执行其他操作，请稍候';
      return {
        actionId,
        enabled: false,
        reason: msg,
        shortcutLabel,
        title: `${baseTitle} — ${msg}`,
      };
    }

    if (
      options.snapshot !== null &&
      (options.snapshot.headKind === 'Unborn' || options.snapshot.headOid === null)
    ) {
      const msg = '当前仓库尚无提交（Unborn HEAD），无法推送';
      return {
        actionId,
        enabled: false,
        reason: msg,
        shortcutLabel,
        title: `${baseTitle} — ${msg}`,
      };
    }

    // 修复 P2-04：Detached HEAD 未指定显式源分支时提前禁用普通 Push 并给出清晰中文原因
    const hasExplicitSourceBranch =
      typeof options.explicitSourceBranch === 'string' &&
      options.explicitSourceBranch.trim().length > 0;
    if (
      options.snapshot !== null &&
      options.snapshot.headKind === 'Detached' &&
      !hasExplicitSourceBranch
    ) {
      const msg =
        '当前处于分离头状态（Detached HEAD），无法直接执行普通 Push，请先创建或切换到本地分支';
      return {
        actionId,
        enabled: false,
        reason: msg,
        shortcutLabel,
        title: `${baseTitle} — ${msg}`,
      };
    }

    const waveSet = resolveWaveSet(options.deliveredWaves);
    const extraIds = resolveActionIdSet(options.deliveredActionIds);

    if (options.syncWithStore === true && options.actions !== undefined) {
      if (!options.actions.canExecute(actionId, ctx)) {
        const msg = options.actions.hasHandler(actionId)
          ? '当前上下文下不可执行推送'
          : '当前推送动作未绑定处理器或未开放';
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

    const extraHint =
      options.upstreamInfo.upstreamStatus === 'unknown'
        ? '（上游状态未确认，将仅执行普通 Push，不会自动发布）'
        : options.upstreamInfo.isPublishMode
          ? '（当前分支无上游，点击后将发布并设置上游跟踪分支）'
          : '';

    return {
      actionId,
      enabled: true,
      reason: null,
      shortcutLabel,
      title: `${baseTitle}${extraHint}`,
    };
  }
</script>

<script lang="ts">
  // 工具栏 Push / 显式 Publish 控件实现（严格三态上游守卫 + 非快进拒推指引 + AuthWaiting + 取消与恢复）
  import { untrack } from 'svelte';

  let {
    snapshot = null,
    refs = null,
    upstreamStatus = undefined,
    pushState = null,
    rejectedNonFastForward = false,
    nonFastForwardDetail = null,
    actions = undefined,
    focusScope = undefined,
    isTextInputFocused = undefined,
    syncActionEnablementWithStore = undefined,
    deliveredWaves = undefined,
    deliveredActionIds = undefined,
    isBusy = false,
    canPush = undefined,
    canCancel = true,
    platform = detectKeyboardPlatform(),
    onPush = undefined,
    onCancel = undefined,
    onRequestPull = undefined,
    onDismissError = undefined,
  }: PushProps = $props();

  const resolvedActions = $derived<ActionsStore>(actions ?? actionsStore);
  const shouldSyncWithActionsStore = $derived<boolean>(
    syncActionEnablementWithStore ??
      (actions !== undefined &&
        actions !== actionsStore &&
        deliveredWaves === undefined &&
        deliveredActionIds === undefined),
  );

  /** 本地非快进拒推记录（绑定仓库、分支与 HEAD OID，防止切分支/Pull 后残留旧提示） */
  interface LocalNonFastForwardRecord {
    repoId: string;
    branchName: string | null;
    headOid: string | null;
    detail: string | null;
  }

  let pendingPush = $state<boolean>(false);
  let localCancelling = $state<boolean>(false);
  let localError = $state<CommandError | null>(null);
  let localNonFastForwardRecord = $state<LocalNonFastForwardRecord | null>(null);
  let dismissedExternalErrorRef = $state<CommandError | null>(null);
  let dismissedExternalNff = $state<boolean>(false);

  const currentNffBinding = $derived<{
    repoId: string | null;
    branchName: string | null;
    headOid: string | null;
  }>({
    repoId: snapshot?.repoId ?? null,
    branchName:
      snapshot !== null && snapshot.headKind === 'Normal'
        ? snapshot.headBranch
        : null,
    headOid: snapshot?.headOid ?? null,
  });

  // 修复 P2-03：外部受控 rejectedNonFastForward 从 true 变为 false（例如 Pull 之后）时，
  // 同步清除组件本地拒推标记与详情，确保状态来源统一且不残留过期提示
  let prevExternalRejectedNff: boolean = untrack(() => rejectedNonFastForward);
  $effect(() => {
    const extRejected = rejectedNonFastForward;
    const transitionedToCleared = prevExternalRejectedNff && !extRejected;
    prevExternalRejectedNff = extRejected;
    if (!extRejected) {
      untrack(() => {
        dismissedExternalNff = false;
        if (transitionedToCleared) {
          localNonFastForwardRecord = null;
        }
      });
    }
  });

  // 修复 P2-03：仅当 (repoId, branchName, headOid) 真正变化时才清除本地拒推状态与关闭标记，
  // 避免同分支仅刷新 stateVersion 时误重置已关闭的外部拒推提示
  let lastObservedNffBinding: {
    repoId: string | null;
    branchName: string | null;
    headOid: string | null;
  } | null = null;
  $effect(() => {
    const next = currentNffBinding;
    const prev = lastObservedNffBinding;
    const bindingChanged =
      prev !== null &&
      (prev.repoId !== next.repoId ||
        prev.branchName !== next.branchName ||
        prev.headOid !== next.headOid);
    lastObservedNffBinding = {
      repoId: next.repoId,
      branchName: next.branchName,
      headOid: next.headOid,
    };
    if (bindingChanged) {
      untrack(() => {
        localNonFastForwardRecord = null;
        dismissedExternalNff = false;
      });
    }
  });

  $effect(() => {
    const extErr = pushState?.lastError ?? null;
    if (extErr === null && dismissedExternalErrorRef !== null) {
      untrack(() => {
        dismissedExternalErrorRef = null;
      });
    }
  });

  const upstreamInfo = $derived<PushUpstreamInfo>(
    derivePushUpstreamInfo(snapshot, refs, upstreamStatus),
  );

  const externalPushActive = $derived<boolean>(
    pushState !== null &&
      pushState.active &&
      (pushState.kind === 'push' || pushState.kind === null),
  );

  const anyExternalSyncActive = $derived<boolean>(
    pushState !== null && pushState.active,
  );

  const isRunning = $derived<boolean>(externalPushActive || pendingPush);

  const activeOperationId = $derived<string | null>(
    externalPushActive ? (pushState?.operationId ?? null) : null,
  );

  const activePhase = $derived<string | null>(
    externalPushActive
      ? (pushState?.phase ?? 'Pushing')
      : pendingPush
        ? 'Pushing'
        : null,
  );

  const activePercent = $derived<number | null>(
    externalPushActive &&
      typeof pushState?.percent === 'number' &&
      Number.isFinite(pushState.percent)
      ? Math.max(0, Math.min(100, Math.round(pushState.percent)))
      : null,
  );

  const isAuthWaiting = $derived<boolean>(
    externalPushActive &&
      (pushState?.authWaiting === true ||
        isPushAuthWaitingPhase(pushState?.phase)),
  );

  const authWaitingHint = $derived<string>(
    redactActivityText(
      pushState?.authPromptHint && pushState.authPromptHint.trim().length > 0
        ? pushState.authPromptHint
        : '正在等待系统凭据助手或 SSH 交互认证完成…',
    ),
  );

  const activeProgressMessage = $derived<string | null>(
    externalPushActive &&
      pushState?.message !== null &&
      pushState?.message !== undefined &&
      pushState.message.trim().length > 0
      ? redactActivityText(pushState.message.trim())
      : null,
  );

  const isCancelling = $derived<boolean>(
    (externalPushActive && pushState?.cancelling === true) || localCancelling,
  );

  let lastTrackedPushOperationId: string | null = null;
  // 外部推送结束或切换至新 operationId 时复位本地取消中标志，避免影响下一次推送取消按钮
  $effect(() => {
    const running = isRunning;
    const currentOpId = activeOperationId;
    if (!running || currentOpId !== lastTrackedPushOperationId) {
      lastTrackedPushOperationId = currentOpId;
      untrack(() => {
        localCancelling = false;
      });
    }
  });

  const activeLocalNonFastForward = $derived<LocalNonFastForwardRecord | null>(
    localNonFastForwardRecord !== null &&
      currentNffBinding.repoId !== null &&
      localNonFastForwardRecord.repoId === currentNffBinding.repoId &&
      localNonFastForwardRecord.branchName === currentNffBinding.branchName &&
      localNonFastForwardRecord.headOid === currentNffBinding.headOid
      ? localNonFastForwardRecord
      : null,
  );

  const showNonFastForward = $derived<boolean>(
    activeLocalNonFastForward !== null ||
      (rejectedNonFastForward && !dismissedExternalNff),
  );

  const effectiveNonFastForwardDetail = $derived<string | null>(
    activeLocalNonFastForward !== null && activeLocalNonFastForward.detail !== null
      ? redactActivityText(activeLocalNonFastForward.detail)
      : rejectedNonFastForward &&
          !dismissedExternalNff &&
          nonFastForwardDetail !== null &&
          nonFastForwardDetail.trim().length > 0
        ? redactActivityText(nonFastForwardDetail.trim())
        : null,
  );

  const effectiveError = $derived<CommandError | null>(
    localError !== null
      ? localError
      : pushState?.lastError !== null &&
          pushState?.lastError !== undefined &&
          pushState.lastError !== dismissedExternalErrorRef &&
          (pushState.kind === 'push' || pushState.kind === null)
        ? redactCommandError(pushState.lastError)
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
      hasUpstream: upstreamInfo.upstreamStatus === 'configured',
      isBusy: isBusy || anyExternalSyncActive || pendingPush,
    };
  });

  const pushCapability = $derived<PushActionCapability>(
    evaluatePushActionCapability(runtimeContext, {
      snapshot,
      upstreamInfo,
      syncActive: anyExternalSyncActive || pendingPush,
      actions: resolvedActions,
      syncWithStore: shouldSyncWithActionsStore,
      deliveredWaves,
      deliveredActionIds,
      explicitOverride: canPush,
      platform,
    }),
  );

  async function handlePushClick(): Promise<void> {
    if (
      !pushCapability.enabled ||
      snapshot === null ||
      snapshot.headKind === 'Detached'
    ) {
      return;
    }

    const capturedRepoId = snapshot.repoId;
    const capturedBranchName =
      snapshot.headKind === 'Normal' ? snapshot.headBranch : null;
    const capturedHeadOid = snapshot.headOid;

    localError = null;
    localNonFastForwardRecord = null;
    localCancelling = false;
    pendingPush = true;

    // 修复 C-R1-P0-03：普通 Push 未指定显式远端，由后端按 pushRemote -> pushDefault -> branch.remote -> origin 解析
    const payload = buildPushTriggerPayload({
      snapshot,
      upstreamInfo,
      authMode: 'foregroundInteractive',
    });

    try {
      if (onPush !== undefined) {
        const result = await onPush(payload);
        if (result !== undefined && result !== null && result.rejectedNonFastForward) {
          // 仅当仓库、当前分支与 HEAD OID 未发生切换时才绑定并展示本地非快进拒推状态（P2-03）
          const latestBinding = currentNffBinding;
          if (
            latestBinding.repoId === capturedRepoId &&
            latestBinding.branchName === capturedBranchName &&
            latestBinding.headOid === capturedHeadOid
          ) {
            const diag = result.diagnosticOutput.trim();
            localNonFastForwardRecord = {
              repoId: capturedRepoId,
              branchName: capturedBranchName,
              headOid: capturedHeadOid,
              detail: diag.length > 0 ? diag : null,
            };
          }
        }
      } else if (resolvedActions.hasHandler(PUSH_ACTION_IDS.PUSH)) {
        const res = await resolvedActions.dispatchAction(
          PUSH_ACTION_IDS.PUSH,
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
      pendingPush = false;
      localCancelling = false;
    }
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
    localError = null;
    if (pushState?.lastError) {
      dismissedExternalErrorRef = pushState.lastError;
    }
    onDismissError?.();
  }

  function handleDismissNonFastForward(): void {
    localNonFastForwardRecord = null;
    dismissedExternalNff = true;
    onDismissError?.();
  }
</script>

<div
  class="toolbar-push-root"
  data-testid="toolbar-push-root"
  data-push-mode={upstreamInfo.isPublishMode ? 'publish' : 'push'}
  data-upstream-status={upstreamInfo.upstreamStatus}
  data-push-active={isRunning ? 'true' : 'false'}
>
  <button
    type="button"
    class={[
      'push-btn',
      upstreamInfo.isPublishMode && 'push-btn-publish',
    ]}
    data-testid="toolbar-push-btn"
    data-action-id={PUSH_ACTION_IDS.PUSH}
    data-push-mode={upstreamInfo.isPublishMode ? 'publish' : 'push'}
    data-upstream-status={upstreamInfo.upstreamStatus}
    disabled={!pushCapability.enabled}
    aria-disabled={!pushCapability.enabled ? 'true' : undefined}
    aria-busy={isRunning ? 'true' : undefined}
    title={pushCapability.title}
    onclick={() => void handlePushClick()}
  >
    <span class="push-btn-label" data-testid="push-btn-label">
      {upstreamInfo.isPublishMode ? 'Publish' : 'Push'}
    </span>
    {#if upstreamInfo.ahead > 0}
      <span
        class="push-ahead-badge"
        data-testid="push-ahead-badge"
        aria-label={`待推送 ${upstreamInfo.ahead} 个提交`}
        title={`待推送 ${upstreamInfo.ahead} 个提交`}
      >
        ↑{upstreamInfo.ahead}
      </span>
    {/if}
  </button>

  {#if isRunning}
    <div
      class={[
        'push-progress-region',
        isAuthWaiting && 'push-progress-auth-waiting',
      ]}
      role="status"
      aria-live="polite"
      data-testid="push-progress-region"
      data-auth-waiting={isAuthWaiting ? 'true' : 'false'}
    >
      <span class="push-progress-phase" data-testid="push-progress-phase">
        {formatPushPhaseLabel(activePhase)}
      </span>

      {#if activePercent !== null}
        <span class="push-progress-percent" data-testid="push-progress-percent">
          {activePercent}%
        </span>
      {/if}

      {#if isAuthWaiting}
        <span
          class="push-auth-waiting-badge"
          data-testid="push-auth-waiting"
          title={authWaitingHint}
        >
          等待系统认证：{authWaitingHint}
        </span>
      {:else if activeProgressMessage}
        <span
          class="push-progress-message"
          data-testid="push-progress-message"
          title={activeProgressMessage}
        >
          {activeProgressMessage}
        </span>
      {/if}

      {#if canCancel}
        <button
          type="button"
          class="push-cancel-btn"
          data-testid="push-cancel-btn"
          disabled={isCancelling}
          aria-busy={isCancelling ? 'true' : undefined}
          onclick={() => void handleCancelClick()}
        >
          {isCancelling ? '取消中…' : '取消'}
        </button>
      {/if}
    </div>
  {/if}

  {#if showNonFastForward}
    <div
      class="push-nff-banner"
      role="alert"
      data-testid="push-non-fast-forward-notice"
    >
      <span
        class="push-nff-text"
        title={effectiveNonFastForwardDetail ??
          '远端包含本地尚未同步的提交，推送被非快进拒绝'}
      >
        推送被远端拒绝（非快进）：远端分支存在本地未同步的提交，已中止推送且绝不自动强推。请先执行 Pull 整合远端提交后再推送。
      </span>
      {#if onRequestPull !== undefined}
        <button
          type="button"
          class="push-nff-action-btn"
          data-testid="push-pull-first-btn"
          onclick={() => void onRequestPull?.()}
        >
          先 Pull 整合
        </button>
      {/if}
      <button
        type="button"
        class="push-dismiss-btn"
        data-testid="push-nff-dismiss-btn"
        aria-label="关闭非快进拒推提示"
        onclick={handleDismissNonFastForward}
      >
        关闭
      </button>
    </div>
  {/if}

  {#if effectiveError !== null}
    <div
      class="push-error-banner"
      role="alert"
      data-testid="push-error-banner"
      data-error-code={effectiveError.code}
    >
      <span
        class="push-error-text"
        title={formatPushErrorMessage(effectiveError)}
      >
        {formatPushErrorMessage(effectiveError)}
      </span>
      <button
        type="button"
        class="push-dismiss-btn"
        data-testid="push-error-dismiss"
        aria-label="关闭推送错误提示"
        onclick={handleDismissError}
      >
        关闭
      </button>
    </div>
  {/if}
</div>

<style>
  .toolbar-push-root {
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

  .push-btn {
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

  .push-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .push-btn:focus-visible,
  .push-cancel-btn:focus-visible,
  .push-nff-action-btn:focus-visible,
  .push-dismiss-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .push-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .push-btn-publish {
    border-color: var(--accent-primary);
    background: var(--bg-selected);
    font-weight: 600;
  }

  .push-btn-label {
    white-space: nowrap;
    flex-shrink: 0;
  }

  .push-ahead-badge {
    display: inline-flex;
    align-items: center;
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--bg-selected);
    color: var(--accent-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .push-progress-region {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    max-width: 360px;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
  }

  .push-progress-auth-waiting {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--status-warning-text);
  }

  .push-progress-phase,
  .push-progress-percent {
    font-family: var(--font-mono);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .push-auth-waiting-badge,
  .push-progress-message {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .push-auth-waiting-badge {
    font-weight: 600;
  }

  .push-nff-banner {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
    max-width: 440px;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--status-warning-text);
    border-radius: var(--radius-sm);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .push-nff-text,
  .push-error-text {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .push-error-banner {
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

  .push-cancel-btn,
  .push-nff-action-btn,
  .push-dismiss-btn {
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

  .push-nff-action-btn {
    border-color: var(--accent-primary);
    color: var(--accent-primary);
    font-weight: 600;
  }

  .push-cancel-btn:hover:not(:disabled),
  .push-nff-action-btn:hover,
  .push-dismiss-btn:hover {
    background: var(--bg-surface-hover);
  }

  .push-cancel-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }
</style>
