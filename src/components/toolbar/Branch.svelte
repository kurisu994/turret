<script module lang="ts">
  // 顶部工具栏分支切换下拉与新建分支对话框（本地分支切换、HEAD/ahead-behind/脏态标识、客户端合法性校验与键盘焦点管理）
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
    BranchOperationResponse,
    RefEntry,
    RefTreeSnapshot,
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
  import { redactCommandError } from './Activity.svelte';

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
    /** 打开 New Branch 对话框时的预填起点（例如右键某分支选 New Branch from…） */
    defaultStartPoint?: string | null;
    /** 快捷键展示平台 */
    platform?: KeyboardPlatform;
    /** 点击本地分支执行 Checkout 回调 */
    onCheckoutBranch?: (
      payload: BranchCheckoutTriggerPayload,
    ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
    /** 提交 New Branch 对话框回调 */
    onCreateBranch?: (
      payload: BranchCreateTriggerPayload,
    ) => void | BranchOperationResponse | null | Promise<void | BranchOperationResponse | null>;
    /** New Branch 对话框开关变化通知（受控模式下供父级同步 createDialogOpen） */
    onCreateDialogOpenChange?: (open: boolean) => void;
  }

  function hasControlChar(value: string): boolean {
    for (let i = 0; i < value.length; i += 1) {
      const code = value.charCodeAt(i);
      if (code <= 0x1f || code === 0x7f) {
        return true;
      }
    }
    return false;
  }

  /**
   * 严格客户端 Git 分支名称合法性校验（与后端 `ipc_m11.rs` `validate_plain_branch_name` 及 `git check-ref-format --branch` 100% 对齐）：
   * - 拒绝空名、空白、控制字符、以 '-' 开头（防 Git 选项注入）、':'、'refs/' 前缀、保留名 HEAD / @；
   * - 拒绝首尾 '/'、尾随 '.'、'..'、'//'、'@{'、禁止字符 (~ ^ ? * [ \) 及以 '.' 开头或 '.lock' 结尾的路径段；
   * - 可选检测是否与当前仓库既有本地分支重名。
   */
  export function validateBranchName(
    rawName: string,
    existingLocalBranches?: readonly string[],
  ): BranchNameValidationResult {
    if (rawName.length === 0 || rawName.trim().length === 0) {
      return {
        valid: false,
        code: 'empty',
        error: '分支名称不能为空。',
      };
    }
    if (hasControlChar(rawName)) {
      return {
        valid: false,
        code: 'control_char',
        error: '分支名称不能包含换行或控制字符。',
      };
    }
    if (/\s/.test(rawName)) {
      return {
        valid: false,
        code: 'whitespace',
        error: '分支名称不能包含空格或空白字符。',
      };
    }
    if (rawName.startsWith('-')) {
      return {
        valid: false,
        code: 'leading_dash',
        error: '分支名称不能以 "-" 开头（防止 Git 选项注入）。',
      };
    }
    if (rawName.includes(':')) {
      return {
        valid: false,
        code: 'colon',
        error: '分支名称不能包含 ":" 字符。',
      };
    }
    if (rawName.startsWith('refs/')) {
      return {
        valid: false,
        code: 'refs_prefix',
        error: '请输入分支短名，不能以 "refs/" 开头。',
      };
    }
    if (rawName === 'HEAD' || rawName === '@') {
      return {
        valid: false,
        code: 'reserved_name',
        error: `分支名称不能使用 Git 保留名 "${rawName}"。`,
      };
    }
    if (rawName.startsWith('/') || rawName.endsWith('/')) {
      return {
        valid: false,
        code: 'slash_boundary',
        error: '分支名称不能以 "/" 开头或结尾。',
      };
    }
    if (rawName.endsWith('.')) {
      return {
        valid: false,
        code: 'trailing_dot',
        error: '分支名称不能以 "." 结尾。',
      };
    }
    if (rawName.includes('..')) {
      return {
        valid: false,
        code: 'double_dot',
        error: '分支名称不能包含连续点号 ".."。',
      };
    }
    if (rawName.includes('//')) {
      return {
        valid: false,
        code: 'double_slash',
        error: '分支名称不能包含连续斜杠 "//"。',
      };
    }
    if (rawName.includes('@{')) {
      return {
        valid: false,
        code: 'reflog_syntax',
        error: '分支名称不能包含 "@{" 语法序列。',
      };
    }
    if (/[~^?*[\\]/.test(rawName)) {
      return {
        valid: false,
        code: 'forbidden_char',
        error: '分支名称包含 Git 禁止字符（~ ^ ? * [ \\）。',
      };
    }

    const segments = rawName.split('/');
    for (const segment of segments) {
      if (
        segment.length === 0 ||
        segment === '.' ||
        segment === '..' ||
        segment.startsWith('.')
      ) {
        return {
          valid: false,
          code: 'invalid_segment',
          error: `分支路径段 "${segment}" 非法：不能空段或以 "." 开头。`,
        };
      }
      if (segment.endsWith('.lock')) {
        return {
          valid: false,
          code: 'lock_suffix',
          error: '分支名称或路径段不能以 ".lock" 结尾。',
        };
      }
    }

    if (existingLocalBranches !== undefined) {
      for (const existing of existingLocalBranches) {
        if (existing === rawName) {
          return {
            valid: false,
            code: 'already_exists',
            error: `本地已存在同名分支 "${rawName}"。`,
          };
        }
      }
    }

    return { valid: true, code: null, error: null };
  }

  /** 校验新建分支的可选起点引用（留空时返回 normalized: null，拒绝空白/控制字符与以 '-' 开头注入） */
  export function validateBranchStartPoint(
    rawStartPoint: string | null | undefined,
  ): BranchStartPointValidationResult {
    if (rawStartPoint === null || rawStartPoint === undefined) {
      return { valid: true, normalized: null, error: null };
    }
    if (rawStartPoint.trim().length === 0) {
      return { valid: true, normalized: null, error: null };
    }
    if (hasControlChar(rawStartPoint) || /\s/.test(rawStartPoint)) {
      return {
        valid: false,
        normalized: null,
        error: '起点引用不能包含空格或控制字符。',
      };
    }
    if (rawStartPoint.startsWith('-')) {
      return {
        valid: false,
        normalized: null,
        error: '起点引用不能以 "-" 开头（防止 Git 选项注入）。',
      };
    }
    return { valid: true, normalized: rawStartPoint, error: null };
  }

  /**
   * 解析新建分支对话框预填起点的初始草稿状态（修复 C-R1-P1-02）：
   * - 优先精确匹配本地分支完整引用 `branch.fullName`（`refs/heads/...`）；
   * - 若调用方传入短名（不以 `refs/` 开头）且匹配本地分支，映射到对应完整引用 `branch.fullName`，
   *   使合法分支名 `__custom__`（`refs/heads/__custom__`）与 `CUSTOM_START_POINT_SENTINEL` 彻底分离；
   * - 其余情况（如标签 `refs/tags/...`、远端引用或提交 SHA）切至自定义起点哨兵。
   */
  export function resolveInitialStartPointDraft(
    prefillStartPoint: string | null | undefined,
    localBranches: readonly BranchDropdownItem[],
  ): BranchStartPointDraft {
    if (
      prefillStartPoint === null ||
      prefillStartPoint === undefined ||
      prefillStartPoint.trim().length === 0
    ) {
      return { startPointSelect: '', customStartPoint: '' };
    }
    const trimmed = prefillStartPoint.trim();
    const byFullName = localBranches.find(
      (branch) => branch.fullName === trimmed,
    );
    if (byFullName !== undefined) {
      return {
        startPointSelect: byFullName.fullName,
        customStartPoint: '',
      };
    }
    if (!trimmed.startsWith('refs/')) {
      const byShortName = localBranches.find(
        (branch) => branch.shortName === trimmed,
      );
      if (byShortName !== undefined) {
        return {
          startPointSelect: byShortName.fullName,
          customStartPoint: '',
        };
      }
    }
    return {
      startPointSelect: CUSTOM_START_POINT_SENTINEL,
      customStartPoint: trimmed,
    };
  }

  /** 构建本地分支下拉列表视图模型（当前 HEAD 置顶，保留脏态与 ahead/behind 差值） */
  export function buildBranchDropdownItems(
    snapshot: RepoSnapshot | null,
    refs: RefTreeSnapshot | null,
  ): BranchDropdownItem[] {
    if (snapshot === null) {
      return [];
    }
    const matchingRefs =
      refs !== null && refs.repoId === snapshot.repoId ? refs : null;
    const isDirty =
      (matchingRefs?.dirty === true) || snapshot.files.length > 0;

    if (matchingRefs !== null && matchingRefs.localBranches.length > 0) {
      const items: BranchDropdownItem[] = matchingRefs.localBranches.map(
        (entry: RefEntry) => {
          const ab = entry.aheadBehind;
          const ahead = ab ? Math.max(0, ab.ahead) : 0;
          const behind = ab ? Math.max(0, ab.behind) : 0;
          const fullName =
            entry.fullName.trim().length > 0
              ? entry.fullName.trim()
              : `refs/heads/${entry.shortName}`;
          const isHead =
            snapshot.headKind === 'Normal'
              ? snapshot.headBranch !== null && snapshot.headBranch.trim().length > 0
                ? entry.shortName === snapshot.headBranch.trim() ||
                  fullName === snapshot.headBranch.trim()
                : entry.isHead
              : false;
          return {
            shortName: entry.shortName,
            fullName,
            targetOid: entry.targetOid,
            isHead,
            upstreamFullName: entry.upstreamFullName,
            ahead,
            behind,
            diverged: ab ? ab.diverged || (ahead > 0 && behind > 0) : false,
            hasAheadBehind: ab !== null,
            dirty: isHead && isDirty,
          };
        },
      );
      items.sort((a, b) => {
        if (a.isHead !== b.isHead) {
          return a.isHead ? -1 : 1;
        }
        return a.shortName.localeCompare(b.shortName);
      });
      return items;
    }

    if (
      snapshot.headKind === 'Normal' &&
      snapshot.headBranch !== null &&
      snapshot.headBranch.trim().length > 0
    ) {
      const shortName = snapshot.headBranch.trim();
      return [
        {
          shortName,
          fullName: `refs/heads/${shortName}`,
          targetOid: snapshot.headOid ?? '',
          isHead: true,
          upstreamFullName: null,
          ahead: 0,
          behind: 0,
          diverged: false,
          hasAheadBehind: false,
          dirty: isDirty,
        },
      ];
    }

    return [];
  }

  /** 构建工具栏当前分支按钮摘要 */
  export function buildBranchCurrentSummary(
    snapshot: RepoSnapshot | null,
    refs: RefTreeSnapshot | null,
    items: readonly BranchDropdownItem[],
  ): BranchCurrentSummary {
    if (snapshot === null) {
      return {
        hasRepo: false,
        headKind: null,
        branchName: null,
        displayLabel: '未打开仓库',
        dirty: false,
        ahead: 0,
        behind: 0,
        diverged: false,
      };
    }

    const matchingRefs =
      refs !== null && refs.repoId === snapshot.repoId ? refs : null;
    const dirty = (matchingRefs?.dirty === true) || snapshot.files.length > 0;
    const headItem = items.find((item) => item.isHead) ?? null;
    const shortOid =
      snapshot.headOid && snapshot.headOid.trim().length > 0
        ? snapshot.headOid.trim().slice(0, 7)
        : null;

    let displayLabel: string;
    switch (snapshot.headKind) {
      case 'Normal':
        displayLabel = snapshot.headBranch ?? headItem?.shortName ?? 'HEAD';
        break;
      case 'Unborn':
        displayLabel = `Unborn (${snapshot.headBranch ?? 'main'})`;
        break;
      case 'Detached':
        displayLabel = shortOid ? `Detached @ ${shortOid}` : 'Detached HEAD';
        break;
    }

    return {
      hasRepo: true,
      headKind: snapshot.headKind,
      branchName:
        snapshot.headKind === 'Normal'
          ? (snapshot.headBranch ?? headItem?.shortName ?? null)
          : null,
      displayLabel,
      dirty,
      ahead: headItem?.ahead ?? 0,
      behind: headItem?.behind ?? 0,
      diverged: headItem?.diverged ?? false,
    };
  }

  /** 安全捕获当前拥有 focus() 的元素，支持判断节点是否仍挂载在树中 */
  export function captureBranchFocusTarget(
    element: unknown,
  ): BranchFocusableTarget | null {
    if (element === null || element === undefined || typeof element !== 'object') {
      return null;
    }
    const focusFn: unknown = Reflect.get(element, 'focus');
    if (typeof focusFn !== 'function') {
      return null;
    }
    return {
      focus() {
        Reflect.apply(focusFn, element, []);
      },
      isAlive() {
        const connected: unknown = Reflect.get(element, 'isConnected');
        if (typeof connected === 'boolean') {
          return connected;
        }
        const parentNode: unknown = Reflect.get(element, 'parentNode');
        const parent: unknown = Reflect.get(element, 'parent');
        return parentNode !== null && parentNode !== undefined
          ? true
          : parent !== null && parent !== undefined;
      },
    };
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
      return BRANCH_DEFAULT_DELIVERED_WAVES;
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

  /** 评估 branch.new / branch.checkout 的统一启用能力（共用 ACTION_CATALOG 与 actionsStore 规则） */
  export function evaluateBranchActionCapability(
    actionId: typeof BRANCH_ACTION_IDS.NEW | typeof BRANCH_ACTION_IDS.CHECKOUT,
    ctx: ActionRuntimeContext,
    options: {
      snapshot: RepoSnapshot | null;
      actions?: ActionsStore;
      syncWithStore?: boolean;
      deliveredWaves?: DeliveredWavesOption;
      deliveredActionIds?: ReadonlySet<string> | readonly string[];
      platform?: KeyboardPlatform;
    },
  ): BranchActionCapability {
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
        reason: '未注册的分支动作',
        shortcutLabel,
        title: `${baseTitle} — 未注册的分支动作`,
      };
    }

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

    if (
      actionId === BRANCH_ACTION_IDS.NEW &&
      options.snapshot !== null &&
      options.snapshot.headKind === 'Unborn' &&
      !options.snapshot.allowedActions.canCreateBranchAtHead
    ) {
      const msg = '空仓库尚无提交，无法基于当前 HEAD 创建新分支';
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
          ? '当前上下文下不可执行此分支操作'
          : '当前分支动作未绑定处理器或未开放';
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
  // 工具栏分支下拉与新建分支对话框实现
  import { untrack } from 'svelte';

  let {
    snapshot = null,
    refs = null,
    actions = undefined,
    focusScope = undefined,
    isTextInputFocused = undefined,
    syncActionEnablementWithStore = undefined,
    deliveredWaves = undefined,
    deliveredActionIds = undefined,
    isBusy = false,
    createDialogOpen = undefined,
    defaultStartPoint = null,
    platform = detectKeyboardPlatform(),
    onCheckoutBranch = undefined,
    onCreateBranch = undefined,
    onCreateDialogOpenChange = undefined,
  }: BranchProps = $props();

  const resolvedActions = $derived<ActionsStore>(actions ?? actionsStore);
  const shouldSyncWithActionsStore = $derived<boolean>(
    syncActionEnablementWithStore ??
      (actions !== undefined &&
        actions !== actionsStore &&
        deliveredWaves === undefined &&
        deliveredActionIds === undefined),
  );

  let dropdownOpen = $state<boolean>(false);
  let internalDialogOpen = $state<boolean>(false);
  let branchNameInput = $state<string>('');
  let branchNameTouched = $state<boolean>(false);
  let startPointSelect = $state<string>('');
  let customStartPoint = $state<string>('');
  let checkoutAfterCreate = $state<boolean>(true);
  let submittingCreate = $state<boolean>(false);
  let checkingOutBranch = $state<string | null>(null);
  let submitError = $state<CommandError | null>(null);
  let checkoutError = $state<CommandError | null>(null);

  let dropdownRootEl = $state<HTMLDivElement | null>(null);
  let triggerBtnEl = $state<HTMLButtonElement | null>(null);
  let nameInputEl = $state<HTMLInputElement | null>(null);

  let previousDialogFocus: BranchFocusableTarget | null = null;
  let wasDialogOpen = false;
  let focusRestoredForClose = false;
  let draftInitializedForOpen = false;

  const isDialogOpen = $derived<boolean>(
    createDialogOpen !== undefined ? createDialogOpen : internalDialogOpen,
  );

  const localBranchItems = $derived<BranchDropdownItem[]>(
    buildBranchDropdownItems(snapshot, refs),
  );

  const localBranchNames = $derived<readonly string[]>(
    localBranchItems.map((item) => item.shortName),
  );

  const currentSummary = $derived<BranchCurrentSummary>(
    buildBranchCurrentSummary(snapshot, refs, localBranchItems),
  );

  const runtimeContext = $derived.by<ActionRuntimeContext>(() => {
    const snap = snapshot;
    const expectedHeadFull =
      snap !== null &&
      snap.headKind === 'Normal' &&
      snap.headBranch !== null &&
      snap.headBranch.trim().length > 0
        ? snap.headBranch.trim().startsWith('refs/heads/')
          ? snap.headBranch.trim()
          : `refs/heads/${snap.headBranch.trim()}`
        : null;
    const headEntry =
      refs !== null &&
      snap !== null &&
      refs.repoId === snap.repoId &&
      refs.stateVersion === snap.stateVersion &&
      expectedHeadFull !== null &&
      refs.headRef === expectedHeadFull
        ? refs.localBranches.find(
            (entry) =>
              entry.fullName === expectedHeadFull ||
              entry.shortName === snap.headBranch?.trim(),
          )
        : undefined;
    return {
      focusScope: focusScope ?? resolvedActions.activeFocusScope,
      isTextInputFocused:
        isTextInputFocused ?? resolvedActions.isTextInputFocused,
      hasRepo: snap !== null,
      hasSelection: false,
      hasStagedChanges: snap !== null && snap.allowedActions.hasStagedChanges,
      hasUnstagedChanges: snap !== null && snap.allowedActions.canStage,
      hasActiveOperation: snap !== null && snap.operationKind !== 'None',
      hasUpstream:
        headEntry !== undefined &&
        headEntry.upstreamFullName !== null &&
        headEntry.upstreamFullName.trim().length > 0,
      isBusy: isBusy || checkingOutBranch !== null || submittingCreate,
    };
  });

  const newBranchCapability = $derived<BranchActionCapability>(
    evaluateBranchActionCapability(BRANCH_ACTION_IDS.NEW, runtimeContext, {
      snapshot,
      actions: resolvedActions,
      syncWithStore: shouldSyncWithActionsStore,
      deliveredWaves,
      deliveredActionIds,
      platform,
    }),
  );

  const checkoutCapability = $derived<BranchActionCapability>(
    evaluateBranchActionCapability(BRANCH_ACTION_IDS.CHECKOUT, runtimeContext, {
      snapshot,
      actions: resolvedActions,
      syncWithStore: shouldSyncWithActionsStore,
      deliveredWaves,
      deliveredActionIds,
      platform,
    }),
  );

  const nameValidation = $derived<BranchNameValidationResult>(
    validateBranchName(branchNameInput, localBranchNames),
  );

  const effectiveRawStartPoint = $derived<string | null>(
    startPointSelect === CUSTOM_START_POINT_SENTINEL
      ? customStartPoint
      : startPointSelect.length > 0
        ? startPointSelect
        : null,
  );

  const startPointValidation = $derived<BranchStartPointValidationResult>(
    validateBranchStartPoint(effectiveRawStartPoint),
  );

  const showNameError = $derived<boolean>(
    !nameValidation.valid &&
      (branchNameTouched || branchNameInput.length > 0),
  );

  const canSubmitCreate = $derived<boolean>(
    snapshot !== null &&
      !submittingCreate &&
      newBranchCapability.enabled &&
      nameValidation.valid &&
      startPointValidation.valid,
  );

  function initializeDialogDraft(prefillStartPoint: string | null): void {
    branchNameInput = '';
    branchNameTouched = false;
    checkoutAfterCreate = true;
    submitError = null;
    const initialDraft = resolveInitialStartPointDraft(
      prefillStartPoint,
      localBranchItems,
    );
    startPointSelect = initialDraft.startPointSelect;
    customStartPoint = initialDraft.customStartPoint;
  }

  function restoreDialogFocusOnce(): void {
    if (focusRestoredForClose) {
      return;
    }
    focusRestoredForClose = true;
    const captured = previousDialogFocus;
    previousDialogFocus = null;
    if (captured !== null && captured.isAlive()) {
      captured.focus();
      return;
    }
    triggerBtnEl?.focus();
  }

  function openCreateDialog(
    originElement: unknown = null,
    prefillStartPoint: string | null = defaultStartPoint,
  ): void {
    if (!newBranchCapability.enabled && createDialogOpen === undefined) {
      return;
    }
    dropdownOpen = false;
    checkoutError = null;
    focusRestoredForClose = false;
    if (previousDialogFocus === null) {
      const fallbackActive =
        originElement ??
        (typeof document !== 'undefined' ? document.activeElement : null);
      previousDialogFocus = captureBranchFocusTarget(fallbackActive);
    }
    initializeDialogDraft(prefillStartPoint);
    draftInitializedForOpen = true;
    if (createDialogOpen === undefined) {
      internalDialogOpen = true;
    }
    onCreateDialogOpenChange?.(true);
  }

  function closeCreateDialog(restoreFocus = true): void {
    submittingCreate = false;
    submitError = null;
    draftInitializedForOpen = false;
    if (createDialogOpen === undefined) {
      internalDialogOpen = false;
    }
    onCreateDialogOpenChange?.(false);
    if (restoreFocus) {
      restoreDialogFocusOnce();
    } else {
      focusRestoredForClose = true;
      previousDialogFocus = null;
    }
  }

  function closeDropdown(restoreFocus = false): void {
    if (!dropdownOpen) {
      return;
    }
    dropdownOpen = false;
    if (restoreFocus) {
      triggerBtnEl?.focus();
    }
  }

  // 监测对话框开关转换（支持外部受控 createDialogOpen 切换）：打开时捕获原焦点并重置草稿，关闭时幂等恢复焦点
  $effect(() => {
    const openNow = isDialogOpen;
    if (openNow && !wasDialogOpen) {
      wasDialogOpen = true;
      untrack(() => {
        focusRestoredForClose = false;
        if (previousDialogFocus === null && typeof document !== 'undefined') {
          previousDialogFocus = captureBranchFocusTarget(document.activeElement);
        }
        if (!draftInitializedForOpen) {
          initializeDialogDraft(defaultStartPoint);
          draftInitializedForOpen = true;
        }
      });
    } else if (!openNow && wasDialogOpen) {
      wasDialogOpen = false;
      untrack(() => {
        submittingCreate = false;
        submitError = null;
        draftInitializedForOpen = false;
        restoreDialogFocusOnce();
      });
    }
  });

  // 对话框打开且输入框挂载完成后自动聚焦分支名称输入框
  $effect(() => {
    const el = nameInputEl;
    if (isDialogOpen && el !== null) {
      untrack(() => {
        el.focus();
      });
    }
  });

  // 下拉列表展开期间监听 Escape 与外部点击关闭
  $effect(() => {
    if (!dropdownOpen || typeof window === 'undefined') {
      return undefined;
    }
    const handleKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        closeDropdown(true);
      }
    };
    const handlePointerDown = (event: Event): void => {
      if (!isEventTargetInside(dropdownRootEl, event.target)) {
        closeDropdown(false);
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    window.addEventListener('pointerdown', handlePointerDown);
    window.addEventListener('click', handlePointerDown);
    return () => {
      window.removeEventListener('keydown', handleKeyDown);
      window.removeEventListener('pointerdown', handlePointerDown);
      window.removeEventListener('click', handlePointerDown);
    };
  });

  // 对话框打开期间兜底监听 Escape 取消关闭
  $effect(() => {
    if (!isDialogOpen || typeof window === 'undefined') {
      return undefined;
    }
    const handleDialogEscape = (event: KeyboardEvent): void => {
      if (event.defaultPrevented) {
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        closeCreateDialog(true);
      }
    };
    window.addEventListener('keydown', handleDialogEscape);
    return () => {
      window.removeEventListener('keydown', handleDialogEscape);
    };
  });

  async function handleCheckoutItemClick(
    item: BranchDropdownItem,
  ): Promise<void> {
    if (item.isHead || !checkoutCapability.enabled || snapshot === null) {
      return;
    }
    checkoutError = null;
    checkingOutBranch = item.shortName;

    const fullRefName =
      item.fullName.trim().length > 0
        ? item.fullName.trim()
        : `refs/heads/${item.shortName}`;

    const payload: BranchCheckoutTriggerPayload = {
      repoId: snapshot.repoId,
      targetRef: item.shortName,
      fullRefName,
      intent: 'Checkout',
      expectedStateVersion: snapshot.stateVersion,
    };

    try {
      if (onCheckoutBranch !== undefined) {
        await onCheckoutBranch(payload);
      } else if (resolvedActions.hasHandler(BRANCH_ACTION_IDS.CHECKOUT)) {
        const res = await resolvedActions.dispatchAction(
          BRANCH_ACTION_IDS.CHECKOUT,
          runtimeContext,
        );
        if (!res.executed && res.error) {
          checkoutError = redactCommandError(res.error);
          return;
        }
      }
      closeDropdown(true);
    } catch (err) {
      checkoutError = redactCommandError(normalizeCommandError(err));
    } finally {
      checkingOutBranch = null;
    }
  }

  async function handleCreateSubmit(): Promise<void> {
    branchNameTouched = true;
    if (!nameValidation.valid || !startPointValidation.valid) {
      return;
    }
    if (snapshot === null || submittingCreate || !newBranchCapability.enabled) {
      return;
    }

    submittingCreate = true;
    submitError = null;

    const payload: BranchCreateTriggerPayload = {
      repoId: snapshot.repoId,
      name: branchNameInput,
      startPoint: startPointValidation.normalized,
      checkoutAfterCreate,
      expectedStateVersion: snapshot.stateVersion,
    };

    try {
      if (onCreateBranch !== undefined) {
        await onCreateBranch(payload);
      } else if (resolvedActions.hasHandler(BRANCH_ACTION_IDS.NEW)) {
        const res = await resolvedActions.dispatchAction(
          BRANCH_ACTION_IDS.NEW,
          runtimeContext,
        );
        if (!res.executed && res.error) {
          submitError = redactCommandError(res.error);
          return;
        }
      }
      closeCreateDialog(true);
    } catch (err) {
      submitError = redactCommandError(normalizeCommandError(err));
    } finally {
      submittingCreate = false;
    }
  }

  function handleFormSubmit(event: SubmitEvent): void {
    event.preventDefault();
    void handleCreateSubmit();
  }

  function handleDialogFieldKeyDown(event: KeyboardEvent): void {
    if (event.key === 'Escape') {
      event.preventDefault();
      event.stopPropagation();
      closeCreateDialog(true);
      return;
    }
    if (event.key === 'Enter') {
      event.preventDefault();
      void handleCreateSubmit();
    }
  }
</script>

<div
  class="toolbar-branch-root"
  data-testid="toolbar-branch-root"
  data-has-repo={currentSummary.hasRepo ? 'true' : 'false'}
  data-dirty={currentSummary.dirty ? 'true' : 'false'}
  data-dropdown-open={dropdownOpen ? 'true' : 'false'}
  {@attach (node) => {
    dropdownRootEl = node;
    return () => {
      dropdownRootEl = null;
    };
  }}
>
  <button
    type="button"
    class={[
      'branch-trigger-btn',
      dropdownOpen && 'branch-trigger-btn-open',
      currentSummary.headKind === 'Detached' && 'branch-trigger-btn-detached',
    ]}
    data-testid="toolbar-branch-trigger"
    aria-haspopup="menu"
    aria-expanded={dropdownOpen}
    disabled={!currentSummary.hasRepo}
    title={currentSummary.hasRepo
      ? `当前分支：${currentSummary.displayLabel}${currentSummary.dirty ? '（工作区有未提交改动）' : ''}`
      : '请先打开本地仓库'}
    {@attach (node) => {
      triggerBtnEl = node;
      return () => {
        triggerBtnEl = null;
      };
    }}
    onclick={() => {
      if (!currentSummary.hasRepo) {
        return;
      }
      checkoutError = null;
      dropdownOpen = !dropdownOpen;
    }}
  >
    <span class="branch-trigger-prefix" aria-hidden="true">⎇</span>
    <span
      class="branch-trigger-label"
      data-testid="toolbar-branch-current-label"
    >
      {currentSummary.displayLabel}
    </span>
    {#if currentSummary.dirty}
      <span
        class="branch-dirty-dot"
        data-testid="toolbar-branch-dirty-indicator"
        title="工作区存在未提交改动"
        aria-label="工作区存在未提交改动"
      >
        ●
      </span>
    {/if}
    {#if currentSummary.ahead > 0 || currentSummary.behind > 0}
      <span
        class="branch-trigger-delta"
        data-testid="toolbar-branch-ahead-behind"
      >
        {#if currentSummary.ahead > 0}
          <span>↑{currentSummary.ahead}</span>
        {/if}
        {#if currentSummary.behind > 0}
          <span>↓{currentSummary.behind}</span>
        {/if}
      </span>
    {/if}
    <span class="branch-trigger-caret" aria-hidden="true">▾</span>
  </button>

  {#if dropdownOpen}
    <div
      class="branch-dropdown-menu"
      role="menu"
      aria-label="本地分支列表与分支操作"
      data-testid="toolbar-branch-dropdown"
    >
      <div class="branch-dropdown-header">
        <span>本地分支（{localBranchItems.length}）</span>
        {#if currentSummary.dirty}
          <span
            class="branch-dropdown-dirty-pill"
            data-testid="toolbar-branch-dropdown-dirty"
          >
            工作区有未提交改动
          </span>
        {/if}
      </div>

      {#if checkoutError !== null}
        <div
          class="branch-dropdown-error"
          role="alert"
          data-testid="toolbar-branch-checkout-error"
        >
          [{checkoutError.code}] {checkoutError.message}
        </div>
      {/if}

      <div class="branch-dropdown-list" data-testid="toolbar-branch-list">
        {#if localBranchItems.length === 0}
          <div class="branch-dropdown-empty" data-testid="toolbar-branch-empty">
            暂无本地分支
          </div>
        {:else}
          {#each localBranchItems as item (item.fullName)}
            {@const itemDisabled =
              item.isHead || !checkoutCapability.enabled}
            <button
              type="button"
              role="menuitem"
              class={[
                'branch-dropdown-item',
                item.isHead && 'branch-dropdown-item-head',
              ]}
              data-testid={`toolbar-branch-item-${item.shortName}`}
              data-branch-name={item.shortName}
              data-branch-full-ref={item.fullName}
              data-is-head={item.isHead ? 'true' : 'false'}
              disabled={itemDisabled}
              aria-disabled={itemDisabled ? 'true' : undefined}
              title={item.isHead
                ? `当前已检出分支 ${item.shortName}`
                : checkoutCapability.enabled
                  ? `检出分支 ${item.shortName}`
                  : (checkoutCapability.reason ?? `无法检出 ${item.shortName}`)}
              onclick={() => void handleCheckoutItemClick(item)}
            >
              <span class="branch-item-main">
                <span class="branch-item-check" aria-hidden="true">
                  {item.isHead ? '✓' : ''}
                </span>
                <span class="branch-item-name" title={item.shortName}>
                  {item.shortName}
                </span>
                {#if item.isHead}
                  <span
                    class="branch-head-tag"
                    data-testid="toolbar-branch-head-marker"
                  >
                    HEAD
                  </span>
                {/if}
                {#if item.dirty}
                  <span
                    class="branch-item-dirty-tag"
                    data-testid="toolbar-branch-item-dirty"
                    title="当前工作区有未提交改动"
                  >
                    脏
                  </span>
                {/if}
              </span>

              <span class="branch-item-meta">
                {#if checkingOutBranch === item.shortName}
                  <span class="branch-item-busy">切换中…</span>
                {:else if item.hasAheadBehind && (item.ahead > 0 || item.behind > 0)}
                  {#if item.ahead > 0}
                    <span class="branch-delta-ahead">↑{item.ahead}</span>
                  {/if}
                  {#if item.behind > 0}
                    <span class="branch-delta-behind">↓{item.behind}</span>
                  {/if}
                {/if}
              </span>
            </button>
          {/each}
        {/if}
      </div>

      <div class="branch-dropdown-divider" role="separator"></div>

      <button
        type="button"
        role="menuitem"
        class="branch-new-entry-btn"
        data-testid="toolbar-branch-new-entry"
        data-action-id={BRANCH_ACTION_IDS.NEW}
        disabled={!newBranchCapability.enabled}
        aria-disabled={!newBranchCapability.enabled ? 'true' : undefined}
        title={newBranchCapability.title}
        onclick={() => openCreateDialog(triggerBtnEl, defaultStartPoint)}
      >
        <span>New Branch…</span>
        {#if newBranchCapability.shortcutLabel}
          <kbd class="branch-shortcut-kbd">
            {newBranchCapability.shortcutLabel}
          </kbd>
        {/if}
      </button>
    </div>
  {/if}
</div>

{#if isDialogOpen}
  <div class="branch-dialog-layer" data-testid="new-branch-dialog-layer">
    <button
      type="button"
      class="branch-dialog-backdrop"
      tabindex={-1}
      aria-label="关闭新建分支对话框"
      data-testid="new-branch-dialog-backdrop"
      onclick={() => closeCreateDialog(true)}
    ></button>

    <div
      class="branch-dialog"
      role="dialog"
      aria-modal="true"
      aria-labelledby="new-branch-dialog-title"
      data-testid="new-branch-dialog"
      data-focus-scope="text_input"
    >
      <header class="branch-dialog-header">
        <h2 id="new-branch-dialog-title" class="branch-dialog-title">
          New Branch
        </h2>
        <button
          type="button"
          class="branch-dialog-close-btn"
          data-testid="new-branch-close-btn"
          aria-label="关闭"
          onclick={() => closeCreateDialog(true)}
        >
          Esc
        </button>
      </header>

      <form
        class="branch-dialog-form"
        data-testid="new-branch-form"
        onsubmit={handleFormSubmit}
      >
        <div class="branch-field">
          <label class="branch-field-label" for="new-branch-name-input">
            分支名称
          </label>
          <input
            id="new-branch-name-input"
            type="text"
            class={[
              'branch-text-input',
              showNameError && 'branch-text-input-invalid',
            ]}
            data-testid="new-branch-name-input"
            placeholder="例如 feat/toolbar-sync"
            value={branchNameInput}
            disabled={submittingCreate}
            aria-invalid={showNameError ? 'true' : 'false'}
            aria-describedby={showNameError ? 'new-branch-name-error' : undefined}
            {@attach (node) => {
              nameInputEl = node;
              return () => {
                nameInputEl = null;
              };
            }}
            oninput={(event) => {
              branchNameInput = event.currentTarget.value;
              branchNameTouched = true;
              if (submitError !== null) {
                submitError = null;
              }
            }}
            onkeydown={handleDialogFieldKeyDown}
          />
          {#if showNameError && nameValidation.error}
            <p
              id="new-branch-name-error"
              class="branch-field-error"
              role="alert"
              data-testid="new-branch-name-error"
            >
              {nameValidation.error}
            </p>
          {/if}
        </div>

        <div class="branch-field">
          <label class="branch-field-label" for="new-branch-start-point-select">
            起点（可选，留空默认当前 HEAD）
          </label>
          <select
            id="new-branch-start-point-select"
            class="branch-select-input"
            data-testid="new-branch-start-point-select"
            value={startPointSelect}
            disabled={submittingCreate}
            onchange={(event) => {
              startPointSelect = event.currentTarget.value;
              if (startPointSelect !== CUSTOM_START_POINT_SENTINEL) {
                customStartPoint = '';
              }
              if (submitError !== null) {
                submitError = null;
              }
            }}
            onkeydown={handleDialogFieldKeyDown}
          >
            <option value="">
              当前 HEAD（{currentSummary.displayLabel}）
            </option>
            {#each localBranchItems as branch (branch.fullName)}
              <option value={branch.fullName}>
                {branch.shortName}{branch.isHead ? ' (HEAD)' : ''}
              </option>
            {/each}
            <option value={CUSTOM_START_POINT_SENTINEL}>
              自定义引用 / 提交 SHA…
            </option>
          </select>

          {#if startPointSelect === CUSTOM_START_POINT_SENTINEL}
            <input
              type="text"
              class={[
                'branch-text-input',
                !startPointValidation.valid && 'branch-text-input-invalid',
              ]}
              data-testid="new-branch-start-point-custom-input"
              aria-label="自定义起点引用或提交 SHA"
              placeholder="输入分支、标签名或提交 SHA（留空则使用当前 HEAD）"
              value={customStartPoint}
              disabled={submittingCreate}
              oninput={(event) => {
                customStartPoint = event.currentTarget.value;
                if (submitError !== null) {
                  submitError = null;
                }
              }}
              onkeydown={handleDialogFieldKeyDown}
            />
          {/if}

          {#if !startPointValidation.valid && startPointValidation.error}
            <p
              class="branch-field-error"
              role="alert"
              data-testid="new-branch-start-point-error"
            >
              {startPointValidation.error}
            </p>
          {/if}
        </div>

        <label class="branch-checkbox-row" for="new-branch-checkout-checkbox">
          <input
            id="new-branch-checkout-checkbox"
            type="checkbox"
            data-testid="new-branch-checkout-checkbox"
            checked={checkoutAfterCreate}
            disabled={submittingCreate}
            onchange={(event) => {
              checkoutAfterCreate = event.currentTarget.checked;
            }}
          />
          <span>创建后立即检出该分支（Checkout after create）</span>
        </label>

        {#if submitError !== null}
          <div
            class="branch-submit-error"
            role="alert"
            data-testid="new-branch-submit-error"
            data-error-code={submitError.code}
          >
            创建分支失败 [{submitError.code}]：{submitError.message}
          </div>
        {/if}

        <footer class="branch-dialog-footer">
          <button
            type="button"
            class="branch-dialog-btn"
            data-testid="new-branch-cancel-btn"
            onclick={() => closeCreateDialog(true)}
          >
            取消
          </button>
          <button
            type="button"
            class="branch-dialog-btn branch-dialog-btn-primary"
            data-testid="new-branch-submit-btn"
            disabled={!canSubmitCreate}
            aria-disabled={!canSubmitCreate ? 'true' : undefined}
            aria-busy={submittingCreate ? 'true' : undefined}
            onclick={() => void handleCreateSubmit()}
          >
            {submittingCreate ? '创建中…' : '创建分支'}
          </button>
        </footer>
      </form>
    </div>
  </div>
{/if}

<style>
  .toolbar-branch-root {
    position: relative;
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    color: var(--text-primary);
  }

  .branch-trigger-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    max-width: 240px;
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

  .branch-trigger-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .branch-trigger-btn:focus-visible,
  .branch-dropdown-item:focus-visible,
  .branch-new-entry-btn:focus-visible,
  .branch-dialog-btn:focus-visible,
  .branch-dialog-close-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .branch-trigger-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .branch-trigger-btn-open {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .branch-trigger-btn-detached {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-color: var(--status-warning-text);
  }

  .branch-trigger-prefix,
  .branch-trigger-caret {
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .branch-trigger-label {
    font-family: var(--font-mono);
    font-weight: 600;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .branch-dirty-dot {
    color: var(--status-warning-text);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .branch-trigger-delta {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .branch-dropdown-menu {
    position: absolute;
    top: calc(100% + var(--space-1));
    left: 0;
    z-index: 40;
    min-width: 260px;
    max-width: 340px;
    padding: var(--space-1);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    box-shadow: 0 8px 24px rgba(0, 0, 0, 0.16);
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .branch-dropdown-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-half) var(--space-2);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .branch-dropdown-dirty-pill {
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-size: var(--font-size-xs);
    white-space: nowrap;
  }

  .branch-dropdown-error {
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .branch-dropdown-list {
    display: flex;
    flex-direction: column;
    gap: var(--space-hairline);
    max-height: 240px;
    overflow-y: auto;
  }

  .branch-dropdown-empty {
    padding: var(--space-2);
    color: var(--text-muted);
    text-align: center;
  }

  .branch-dropdown-item {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    width: 100%;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    text-align: left;
    cursor: pointer;
  }

  .branch-dropdown-item:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .branch-dropdown-item:disabled {
    cursor: default;
  }

  .branch-dropdown-item-head {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    font-weight: 600;
  }

  .branch-item-main {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
    flex: 1;
  }

  .branch-item-check {
    display: inline-block;
    width: 12px;
    color: var(--accent-primary);
    font-family: var(--font-mono);
    flex-shrink: 0;
  }

  .branch-item-name {
    font-family: var(--font-mono);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .branch-head-tag,
  .branch-item-dirty-tag {
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .branch-head-tag {
    background: var(--bg-panel);
    color: var(--accent-primary);
    border: var(--space-hairline) solid var(--accent-primary);
  }

  .branch-item-dirty-tag {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .branch-item-meta {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .branch-delta-ahead {
    color: var(--accent-primary);
  }

  .branch-delta-behind {
    color: var(--status-warning-text);
  }

  .branch-item-busy {
    color: var(--text-muted);
    font-family: var(--font-sans);
  }

  .branch-dropdown-divider {
    height: var(--space-hairline);
    background: var(--border-subtle);
  }

  .branch-new-entry-btn {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    width: 100%;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid transparent;
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
  }

  .branch-new-entry-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .branch-new-entry-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .branch-shortcut-kbd {
    padding: 0 var(--space-1);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-muted);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .branch-dialog-layer {
    position: fixed;
    inset: 0;
    z-index: 60;
    display: flex;
    align-items: center;
    justify-content: center;
    padding: var(--space-3);
  }

  .branch-dialog-backdrop {
    position: absolute;
    inset: 0;
    border: none;
    background: rgba(0, 0, 0, 0.42);
    cursor: default;
  }

  .branch-dialog {
    position: relative;
    z-index: 1;
    width: 100%;
    max-width: 440px;
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: 0 16px 40px rgba(0, 0, 0, 0.25);
    overflow: hidden;
  }

  .branch-dialog-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-2) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .branch-dialog-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
  }

  .branch-dialog-close-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .branch-dialog-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    padding: var(--space-3);
  }

  .branch-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .branch-field-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .branch-text-input,
  .branch-select-input {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-sm);
  }

  .branch-text-input:focus,
  .branch-select-input:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .branch-text-input-invalid {
    border-color: var(--status-error-text);
  }

  .branch-field-error {
    margin: 0;
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .branch-checkbox-row {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--font-size-sm);
    color: var(--text-primary);
    cursor: pointer;
  }

  .branch-submit-error {
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .branch-dialog-footer {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-1);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .branch-dialog-btn {
    padding: var(--space-1) var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 500;
    cursor: pointer;
    white-space: nowrap;
  }

  .branch-dialog-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
    border-color: var(--border-strong);
  }

  .branch-dialog-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .branch-dialog-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .branch-dialog-btn-primary:hover:not(:disabled) {
    opacity: 0.92;
  }
</style>
