<script module lang="ts">
  // 侧边栏 BRANCHES 区块纯逻辑：严格区分 BrowseHistory 与 Checkout 意图、构建分支 6 项右键菜单及禁用规则（11C.2 / b02 / b07）
  import type {
    RefEntry,
    RefSelectionIntent,
    RefTreeSnapshot,
  } from '$lib/ipc_m11';
  import type {
    RefSyncDeltaView,
    RefTreeContextMenuPayload,
    RefTreeFolderNode,
    RefTreeLeafNode,
    RefTreeMode,
    RefTreeNode,
    RefTreeRemoteGroupNode,
    RefTreeSelectPayload,
    RefTreeVisibleNode,
  } from './RefTree.svelte';

  export type {
    RefSyncDeltaView,
    RefTreeContextMenuPayload,
    RefTreeFolderNode,
    RefTreeLeafNode,
    RefTreeMode,
    RefTreeNode,
    RefTreeRemoteGroupNode,
    RefTreeSelectPayload,
    RefTreeVisibleNode,
  };

  /** 分支右键/上下文菜单动作 ID（固定 6 项分支操作） */
  export type BranchContextMenuActionId =
    | 'checkout'
    | 'new_branch_from'
    | 'rename'
    | 'delete'
    | 'merge_into_current'
    | 'rebase_current_onto';

  /** 分支右键菜单动作固定顺序 */
  export const BRANCH_CONTEXT_MENU_ACTION_ORDER: readonly BranchContextMenuActionId[] = [
    'checkout',
    'new_branch_from',
    'rename',
    'delete',
    'merge_into_current',
    'rebase_current_onto',
  ] as const;

  /** 分支右键菜单文案映射 */
  export const BRANCH_CONTEXT_MENU_LABELS: Readonly<
    Record<BranchContextMenuActionId, string>
  > = {
    checkout: 'Checkout',
    new_branch_from: 'New Branch from…',
    rename: 'Rename…',
    delete: 'Delete…',
    merge_into_current: 'Merge into current',
    rebase_current_onto: 'Rebase current onto…',
  };

  /** 单条分支上下文菜单项描述（含禁用状态与中文禁用原因） */
  export interface BranchContextMenuItem {
    id: BranchContextMenuActionId;
    label: string;
    disabled: boolean;
    disabledReason: string | null;
    destructive: boolean;
  }

  /** 分支右键菜单打开态快照 */
  export interface BranchContextMenuState {
    entry: RefEntry;
    triggerNodeId: string;
    clientX: number;
    clientY: number;
  }

  /** 分支选择回调载荷（严格区分 BrowseHistory 与 Checkout 两类意图） */
  export interface BranchSelectionEvent {
    entry: RefEntry;
    /** 完整 Git 引用名（如 refs/heads/feat/a），可直接传递给 repoListHistory 或 检出引用 IPC */
    refName: string;
    /** 简短引用名（如 feat/a） */
    shortName: string;
    /** 明确的选择意图：单击/Enter 为 BrowseHistory，双击/菜单 Checkout 为 Checkout */
    intent: RefSelectionIntent;
    /** 触发来源 */
    source: 'click' | 'double_click' | 'keyboard' | 'context_menu';
  }

  /** 分支右键/上下文菜单动作回调载荷 */
  export interface BranchContextActionEvent {
    action: BranchContextMenuActionId;
    entry: RefEntry;
    refName: string;
    shortName: string;
    /** 当 action === 'checkout' 时明确携带 'Checkout' 意图 */
    intent?: RefSelectionIntent;
  }

  /** 构建分支上下文菜单项的选项 */
  export interface BuildBranchContextMenuOptions {
    isBusy?: boolean;
    disabled?: boolean;
  }

  /** Branches.svelte 对外公开的 Svelte 5 $props() 接口 */
  export interface BranchesProps {
    /** 完整仓库引用树快照（提供 localBranches、dirty、lastFetchTimestampMs 与 repoId） */
    snapshot?: RefTreeSnapshot | null;
    /** 可选直接传入本地分支（或指定 mode 对应的引用）列表，传入时优先于 snapshot 内列表 */
    branches?: readonly RefEntry[];
    /** 透传给 RefTree 的模式（默认 'local'） */
    mode?: RefTreeMode;
    /** 工作区脏标记覆盖（省略时取 snapshot.dirty） */
    dirty?: boolean;
    /** 上次 Fetch 时间戳毫秒数覆盖（省略时取 snapshot.lastFetchTimestampMs） */
    lastFetchTimestampMs?: number | null;
    /** 当前时间戳覆盖（供测试稳定格式化相对时间） */
    nowMs?: number;
    /** 受控选中引用（支持 fullName 或 shortName） */
    selectedRef?: string | null;
    /** 非受控模式默认选中引用 */
    defaultSelectedRef?: string | null;
    /** 初始折叠节点 ID 列表 */
    initialCollapsedIds?: readonly string[];
    /** 标签路径折叠开关（仅 mode 为 tags/all 时生效，默认 true） */
    collapseTagPaths?: boolean;
    /** 受控区块展开态（省略时由内部管理） */
    expanded?: boolean;
    /** 非受控模式下区块初始是否展开（默认 true） */
    defaultExpanded?: boolean;
    /** 是否渲染 BRANCHES 区块头部（默认 true；嵌入已有标题栏的父级时可设为 false） */
    showSectionHeader?: boolean;
    /** 区块标题（默认 'BRANCHES'） */
    title?: string;
    /** 是否展示上次 Fetch 时间与工作区脏状态摘要条（默认 true） */
    showStatusMeta?: boolean;
    /** 仓库当前是否处于忙碌态（忙碌时禁用写操作菜单项与双击检出） */
    isBusy?: boolean;
    /** 统一禁用写操作标记（默认 false） */
    disabled?: boolean;
    /** 空分支列表文案（省略时按 mode 选用默认提示，local 模式默认 'No local branches'） */
    emptyText?: string;
    /** 内部 RefTree 的无障碍标签覆盖（省略时按 mode 区分本地分支/远端分支/标签引用树） */
    ariaLabel?: string;
    /** 内部 RefTree 的 data-testid 前缀（默认 'branches-tree'） */
    treeTestIdPrefix?: string;
    /** BRANCHES 区块展开/折叠回调 */
    onToggleSection?: (expanded: boolean) => void;
    /** 树内文件夹节点折叠/展开回调 */
    onToggleCollapse?: (nodeId: string, collapsed: boolean) => void;
    /** 统一引用选择意图回调（严格区分 intent: 'BrowseHistory' | 'Checkout'） */
    onSelectRef?: (event: BranchSelectionEvent) => void;
    /** 仅历史浏览回调（单击或 Enter 触发，绝不修改 HEAD） */
    onBrowseRef?: (event: BranchSelectionEvent) => void;
    /** 检出分支回调（双击或右键菜单「Checkout」触发，交由父级调用 检出引用 IPC） */
    onCheckoutRef?: (event: BranchSelectionEvent) => void;
    /** 右键菜单统一动作回调（全部 6 项均回调） */
    onContextAction?: (event: BranchContextActionEvent) => void;
    /** 右键菜单专项回调：基于该分支新建分支（New Branch from…） */
    onNewBranchFrom?: (entry: RefEntry) => void;
    /** 右键菜单专项回调：重命名分支（Rename…） */
    onRenameBranch?: (entry: RefEntry) => void;
    /** 右键菜单专项回调：删除分支（Delete…） */
    onDeleteBranch?: (entry: RefEntry) => void;
    /** 右键菜单专项回调：合并到当前分支（Merge into current） */
    onMergeIntoCurrent?: (entry: RefEntry) => void;
    /** 右键菜单专项回调：将当前分支变基到该分支（Rebase current onto…） */
    onRebaseCurrentOnto?: (entry: RefEntry) => void;
  }

  /** 判断目标引用当前是否允许执行 Checkout 操作 */
  export function isBranchCheckoutAllowed(
    entry: RefEntry,
    options: BuildBranchContextMenuOptions = {},
  ): { allowed: boolean; reason: string | null } {
    if (entry.isHead) {
      return {
        allowed: false,
        reason: '当前已检出该分支（HEAD），无需重复检出',
      };
    }
    if (options.isBusy) {
      return {
        allowed: false,
        reason: '仓库正在执行其他操作，暂不可检出',
      };
    }
    if (options.disabled) {
      return {
        allowed: false,
        reason: '当前仓库暂不可执行分支操作',
      };
    }
    return { allowed: true, reason: null };
  }

  /**
   * 为指定引用构建分支右键/上下文菜单全部 6 项及其启用态与中文禁用原因：
   * 1. Checkout
   * 2. New Branch from…
   * 3. Rename…
   * 4. Delete…
   * 5. Merge into current
   * 6. Rebase current onto…
   * 当前分支（isHead）的「Checkout」与「Delete…」（及自指向的 Merge/Rebase）明确禁用并附带中文原因。
   */
  export function buildBranchContextMenuItems(
    entry: RefEntry,
    options: BuildBranchContextMenuOptions = {},
  ): BranchContextMenuItem[] {
    const busyOrDisabledReason = options.isBusy
      ? '仓库正在执行其他操作，暂不可执行此操作'
      : options.disabled
        ? '当前仓库暂不可执行分支操作'
        : null;
    const isLocal = entry.kind === 'LocalBranch';

    return BRANCH_CONTEXT_MENU_ACTION_ORDER.map((actionId): BranchContextMenuItem => {
      const label = BRANCH_CONTEXT_MENU_LABELS[actionId];
      const destructive = actionId === 'delete';

      if (actionId === 'checkout') {
        const check = isBranchCheckoutAllowed(entry, options);
        return {
          id: actionId,
          label,
          disabled: !check.allowed,
          disabledReason: check.reason,
          destructive,
        };
      }

      if (actionId === 'new_branch_from') {
        return {
          id: actionId,
          label,
          disabled: busyOrDisabledReason !== null,
          disabledReason: busyOrDisabledReason,
          destructive,
        };
      }

      if (actionId === 'rename') {
        if (!isLocal) {
          return {
            id: actionId,
            label,
            disabled: true,
            disabledReason: '仅支持重命名本地分支',
            destructive,
          };
        }
        return {
          id: actionId,
          label,
          disabled: busyOrDisabledReason !== null,
          disabledReason: busyOrDisabledReason,
          destructive,
        };
      }

      if (actionId === 'delete') {
        if (entry.isHead) {
          return {
            id: actionId,
            label,
            disabled: true,
            disabledReason: '无法删除当前检出的分支（HEAD），请先切换到其他分支',
            destructive,
          };
        }
        if (!isLocal) {
          return {
            id: actionId,
            label,
            disabled: true,
            disabledReason: '当前分支菜单仅支持删除本地分支',
            destructive,
          };
        }
        return {
          id: actionId,
          label,
          disabled: busyOrDisabledReason !== null,
          disabledReason: busyOrDisabledReason,
          destructive,
        };
      }

      if (actionId === 'merge_into_current') {
        if (entry.isHead) {
          return {
            id: actionId,
            label,
            disabled: true,
            disabledReason: '当前分支即合并目标，无法合并到自身',
            destructive,
          };
        }
        return {
          id: actionId,
          label,
          disabled: busyOrDisabledReason !== null,
          disabledReason: busyOrDisabledReason,
          destructive,
        };
      }

      // rebase_current_onto
      if (entry.isHead) {
        return {
          id: actionId,
          label,
          disabled: true,
          disabledReason: '当前分支即变基目标，无法变基到自身',
          destructive,
        };
      }
      return {
        id: actionId,
        label,
        disabled: busyOrDisabledReason !== null,
        disabledReason: busyOrDisabledReason,
        destructive,
      };
    });
  }

  /** 将上次 Fetch 毫秒时间戳格式化为直观中文文案（独立纯函数，不依赖跨组件运行时导入） */
  export function formatBranchesLastFetchTime(
    timestampMs: number | null | undefined,
    nowMs: number = Date.now(),
  ): string {
    if (
      timestampMs === null ||
      timestampMs === undefined ||
      typeof timestampMs !== 'number' ||
      !Number.isFinite(timestampMs) ||
      timestampMs <= 0
    ) {
      return '尚未 Fetch';
    }
    const diffMs = Math.max(0, nowMs - timestampMs);
    if (diffMs < 60_000) {
      return '刚刚 Fetch';
    }
    const minutes = Math.floor(diffMs / 60_000);
    if (minutes < 60) {
      return `${minutes} 分钟前 Fetch`;
    }
    const hours = Math.floor(minutes / 60);
    if (hours < 24) {
      return `${hours} 小时前 Fetch`;
    }
    const days = Math.floor(hours / 24);
    if (days < 30) {
      return `${days} 天前 Fetch`;
    }
    const date = new Date(timestampMs);
    const yyyy = date.getUTCFullYear();
    const mm = String(date.getUTCMonth() + 1).padStart(2, '0');
    const dd = String(date.getUTCDate()).padStart(2, '0');
    return `上次 Fetch ${yyyy}-${mm}-${dd}`;
  }

  /** 提取当前区块展示的引用列表 */
  export function resolveBranchesEntries(
    snapshot: RefTreeSnapshot | null | undefined,
    branches: readonly RefEntry[] | undefined,
    mode: RefTreeMode = 'local',
  ): readonly RefEntry[] {
    if (branches !== undefined) {
      return branches;
    }
    if (!snapshot) {
      return [];
    }
    if (mode === 'remote') {
      return snapshot.remoteBranches;
    }
    if (mode === 'tags') {
      return snapshot.tags;
    }
    if (mode === 'all') {
      return [
        ...snapshot.localBranches,
        ...snapshot.remoteBranches,
        ...snapshot.tags,
      ];
    }
    return snapshot.localBranches;
  }

  /** 按引用树模式解析默认无障碍标签，支持外部 ariaLabel 显式覆盖 */
  export function resolveBranchesTreeAriaLabel(
    mode: RefTreeMode = 'local',
    ariaLabel?: string,
  ): string {
    if (ariaLabel !== undefined && ariaLabel.trim().length > 0) {
      return ariaLabel;
    }
    if (mode === 'remote') {
      return '远端分支引用树';
    }
    if (mode === 'tags') {
      return '标签引用树';
    }
    if (mode === 'all') {
      return 'Git 引用导航树';
    }
    return '本地分支引用树';
  }

  /** 按模式解析区块默认标题（向后兼容：local 模式默认 'BRANCHES'） */
  function resolveBranchesSectionTitle(
    mode: RefTreeMode,
    title?: string,
  ): string {
    if (title !== undefined) {
      return title;
    }
    if (mode === 'remote') {
      return 'REMOTES';
    }
    if (mode === 'tags') {
      return 'TAGS';
    }
    if (mode === 'all') {
      return 'REFS';
    }
    return 'BRANCHES';
  }

  /** 按模式解析空列表默认提示文案（向后兼容：local 模式默认 'No local branches'） */
  function resolveBranchesEmptyText(
    mode: RefTreeMode,
    emptyText?: string,
  ): string {
    if (emptyText !== undefined) {
      return emptyText;
    }
    if (mode === 'remote') {
      return 'No remotes configured';
    }
    if (mode === 'tags') {
      return 'No tags';
    }
    if (mode === 'all') {
      return 'No refs';
    }
    return 'No local branches';
  }

  /** 按目标引用类型构建上下文菜单的无障碍标签 */
  function resolveContextMenuAriaLabel(entry: RefEntry): string {
    if (entry.kind === 'Tag') {
      return `标签 ${entry.shortName} 操作菜单`;
    }
    if (entry.kind === 'RemoteBranch') {
      return `远端分支 ${entry.shortName} 操作菜单`;
    }
    return `分支 ${entry.shortName} 操作菜单`;
  }

  // 同页多实例上下文菜单互斥协调器：确保 local / remote / tags 等多个 Branches 实例同一时刻最多仅展开一个菜单
  interface ActiveBranchContextMenuHandle {
    instanceId: symbol;
    close: () => void;
  }

  let activeBranchContextMenuHandle: ActiveBranchContextMenuHandle | null = null;

  function claimActiveBranchContextMenu(
    instanceId: symbol,
    close: () => void,
  ): void {
    if (
      activeBranchContextMenuHandle !== null &&
      activeBranchContextMenuHandle.instanceId !== instanceId
    ) {
      const previousClose = activeBranchContextMenuHandle.close;
      activeBranchContextMenuHandle = null;
      previousClose();
    }
    activeBranchContextMenuHandle = { instanceId, close };
  }

  function releaseActiveBranchContextMenu(instanceId: symbol): void {
    if (activeBranchContextMenuHandle?.instanceId === instanceId) {
      activeBranchContextMenuHandle = null;
    }
  }
</script>

<script lang="ts">
  // 侧边栏 BRANCHES 区块组件：基于 RefTree.svelte 展示分支层级树、状态摘要，并通过 props 回调派发 BrowseHistory / Checkout 与 6 项右键菜单动作
  import { untrack } from 'svelte';
  import RefTree from './RefTree.svelte';

  let {
    snapshot = null,
    branches = undefined,
    mode = 'local',
    dirty = undefined,
    lastFetchTimestampMs = undefined,
    nowMs = undefined,
    selectedRef = undefined,
    defaultSelectedRef = null,
    initialCollapsedIds = [],
    collapseTagPaths = true,
    expanded = undefined,
    defaultExpanded = true,
    showSectionHeader = true,
    title = undefined,
    showStatusMeta = true,
    isBusy = false,
    disabled = false,
    emptyText = undefined,
    ariaLabel = undefined,
    treeTestIdPrefix = 'branches-tree',
    onToggleSection = undefined,
    onToggleCollapse = undefined,
    onSelectRef = undefined,
    onBrowseRef = undefined,
    onCheckoutRef = undefined,
    onContextAction = undefined,
    onNewBranchFrom = undefined,
    onRenameBranch = undefined,
    onDeleteBranch = undefined,
    onMergeIntoCurrent = undefined,
    onRebaseCurrentOnto = undefined,
  }: BranchesProps = $props();

  const menuInstanceId = Symbol('branches-context-menu');

  let internalExpanded = $state<boolean>(untrack(() => defaultExpanded));
  let contextMenu = $state<BranchContextMenuState | null>(null);
  let contextMenuSessionSeq = $state<number>(0);
  let lastFocusedMenuSessionSeq = 0;
  let sectionElement = $state<HTMLElement | null>(null);
  let menuElement = $state<HTMLDivElement | null>(null);

  const isSectionExpanded = $derived<boolean>(
    expanded !== undefined ? expanded : internalExpanded,
  );

  const isContextMenuOpen = $derived<boolean>(contextMenu !== null);

  const effectiveTitle = $derived<string>(
    resolveBranchesSectionTitle(mode, title),
  );

  const effectiveEmptyText = $derived<string>(
    resolveBranchesEmptyText(mode, emptyText),
  );

  const effectiveTreeAriaLabel = $derived<string>(
    resolveBranchesTreeAriaLabel(mode, ariaLabel),
  );

  const effectiveEntries = $derived<readonly RefEntry[]>(
    resolveBranchesEntries(snapshot, branches, mode),
  );

  const effectiveDirty = $derived<boolean>(
    dirty !== undefined ? dirty : (snapshot?.dirty ?? false),
  );

  const effectiveLastFetchMs = $derived<number | null>(
    lastFetchTimestampMs !== undefined
      ? lastFetchTimestampMs
      : (snapshot?.lastFetchTimestampMs ?? null),
  );

  const shouldRenderStatusMeta = $derived<boolean>(
    showStatusMeta &&
      (snapshot !== null ||
        dirty !== undefined ||
        lastFetchTimestampMs !== undefined),
  );

  const lastFetchText = $derived<string>(
    formatBranchesLastFetchTime(effectiveLastFetchMs, nowMs),
  );

  const lastFetchTitle = $derived.by<string>(() => {
    if (
      effectiveLastFetchMs === null ||
      !Number.isFinite(effectiveLastFetchMs) ||
      effectiveLastFetchMs <= 0
    ) {
      return '尚未执行远程 Fetch';
    }
    return `上次 Fetch 时间：${new Date(effectiveLastFetchMs).toISOString()}`;
  });

  const contextMenuItems = $derived<BranchContextMenuItem[]>(
    contextMenu !== null
      ? buildBranchContextMenuItems(contextMenu.entry, { isBusy, disabled })
      : [],
  );

  const contextMenuPositionStyle = $derived.by<string | undefined>(() => {
    if (contextMenu === null) {
      return undefined;
    }
    if (contextMenu.clientX <= 0 && contextMenu.clientY <= 0) {
      return undefined;
    }
    const maxX =
      typeof window !== 'undefined' && Number.isFinite(window.innerWidth)
        ? Math.max(8, window.innerWidth - 220)
        : contextMenu.clientX;
    const maxY =
      typeof window !== 'undefined' && Number.isFinite(window.innerHeight)
        ? Math.max(8, window.innerHeight - 260)
        : contextMenu.clientY;
    const x = Math.max(8, Math.min(contextMenu.clientX, maxX));
    const y = Math.max(8, Math.min(contextMenu.clientY, maxY));
    return `left: ${x}px; top: ${y}px;`;
  });

  /** 判断窗口事件的目标是否位于当前分支上下文菜单内部（兼容真实 DOM 与无头测试渲染器） */
  function isEventInsideMenu(
    event: unknown,
    currentMenuEl: HTMLElement | null,
  ): boolean {
    if (!currentMenuEl || event === null || typeof event !== 'object') {
      return false;
    }
    const target: unknown = Reflect.get(event, 'target');
    if (target === null || target === undefined || typeof target !== 'object') {
      return false;
    }
    if (target === currentMenuEl) {
      return true;
    }
    if (
      typeof Node !== 'undefined' &&
      target instanceof Node &&
      typeof currentMenuEl.contains === 'function'
    ) {
      return currentMenuEl.contains(target);
    }
    const maybeClosest: unknown = Reflect.get(target, 'closest');
    if (typeof maybeClosest === 'function') {
      const matched = (maybeClosest as (selector: string) => unknown).call(
        target,
        '[data-branch-context-menu="true"]',
      );
      if (matched === currentMenuEl) {
        return true;
      }
    }
    let cursor: unknown =
      Reflect.get(target, 'parent') ?? Reflect.get(target, 'parentNode');
    while (cursor !== null && cursor !== undefined && typeof cursor === 'object') {
      if (cursor === currentMenuEl) {
        return true;
      }
      cursor = Reflect.get(cursor, 'parent') ?? Reflect.get(cursor, 'parentNode');
    }
    return false;
  }

  /** 将焦点归还到触发上下文菜单的原分支节点 */
  function restoreFocusToTriggerNode(triggerNodeId: string): void {
    const root = sectionElement;
    if (!root || triggerNodeId.length === 0) {
      return;
    }
    const escaped = triggerNodeId.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
    const target: unknown = root.querySelector(`[data-node-id="${escaped}"]`);
    if (
      target !== null &&
      typeof target === 'object' &&
      typeof Reflect.get(target, 'focus') === 'function'
    ) {
      (Reflect.get(target, 'focus') as () => void).call(target);
    }
  }

  function closeContextMenu(restoreFocus = false): void {
    const previousTriggerId = contextMenu?.triggerNodeId ?? null;
    releaseActiveBranchContextMenu(menuInstanceId);
    if (contextMenu === null) {
      return;
    }
    contextMenu = null;
    if (restoreFocus && previousTriggerId !== null) {
      restoreFocusToTriggerNode(previousTriggerId);
    }
  }

  // 当仓库切换时自动关闭旧仓上下文菜单，杜绝跨仓误操作
  let lastRepoId: string | null | undefined = undefined;
  $effect(() => {
    const nextRepoId = snapshot?.repoId ?? null;
    if (lastRepoId !== undefined && nextRepoId !== lastRepoId) {
      releaseActiveBranchContextMenu(menuInstanceId);
      contextMenu = null;
    }
    lastRepoId = nextRepoId;
  });

  // 当区块收起或目标分支从列表消失时自动关闭陈旧上下文菜单，并在分支元信息刷新时同步最新条目
  $effect(() => {
    const entriesNow = effectiveEntries;
    const expandedNow = isSectionExpanded;
    const currentMenu = untrack(() => contextMenu);
    if (currentMenu === null) {
      return;
    }
    if (!expandedNow) {
      releaseActiveBranchContextMenu(menuInstanceId);
      contextMenu = null;
      return;
    }
    const matched = entriesNow.find(
      (entry) => entry.fullName === currentMenu.entry.fullName,
    );
    if (!matched) {
      releaseActiveBranchContextMenu(menuInstanceId);
      contextMenu = null;
    } else if (matched !== currentMenu.entry) {
      contextMenu = {
        ...currentMenu,
        entry: matched,
      };
    }
  });

  // 每次新建菜单打开会话时将焦点移至首个可用菜单项（全部禁用时聚焦菜单容器），支持开箱即用键盘导航
  $effect(() => {
    const currentMenuEl = menuElement;
    const currentSession = contextMenuSessionSeq;
    if (
      !isContextMenuOpen ||
      !currentMenuEl ||
      currentSession === lastFocusedMenuSessionSeq
    ) {
      return;
    }
    lastFocusedMenuSessionSeq = currentSession;
    const items = untrack(() => contextMenuItems);
    const firstEnabled = items.find((item) => !item.disabled);
    const targetEl: unknown = firstEnabled
      ? currentMenuEl.querySelector(`[data-action="${firstEnabled.id}"]`)
      : currentMenuEl;
    const focusTarget = targetEl ?? currentMenuEl;
    if (
      focusTarget !== null &&
      typeof focusTarget === 'object' &&
      typeof Reflect.get(focusTarget, 'focus') === 'function'
    ) {
      (Reflect.get(focusTarget, 'focus') as () => void).call(focusTarget);
    }
  });

  // 菜单打开期间在 window 级监听 Escape、外部点击与捕获阶段外部右键以可靠关闭菜单，关闭或卸载时立即清理监听与互斥占位
  $effect(() => {
    if (!isContextMenuOpen) {
      return;
    }
    if (
      typeof window === 'undefined' ||
      typeof window.addEventListener !== 'function'
    ) {
      return () => {
        releaseActiveBranchContextMenu(menuInstanceId);
      };
    }

    const handleWindowKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault?.();
        closeContextMenu(true);
      }
    };

    const handleWindowOutsideInteraction = (event: Event): void => {
      if (!isEventInsideMenu(event, menuElement)) {
        closeContextMenu(false);
      }
    };

    window.addEventListener('keydown', handleWindowKeyDown);
    window.addEventListener('mousedown', handleWindowOutsideInteraction);
    window.addEventListener('pointerdown', handleWindowOutsideInteraction);
    window.addEventListener('contextmenu', handleWindowOutsideInteraction, true);

    return () => {
      window.removeEventListener('keydown', handleWindowKeyDown);
      window.removeEventListener('mousedown', handleWindowOutsideInteraction);
      window.removeEventListener('pointerdown', handleWindowOutsideInteraction);
      window.removeEventListener(
        'contextmenu',
        handleWindowOutsideInteraction,
        true,
      );
      releaseActiveBranchContextMenu(menuInstanceId);
    };
  });

  function toggleSection(): void {
    const next = !isSectionExpanded;
    if (expanded === undefined) {
      internalExpanded = next;
    }
    if (!next) {
      closeContextMenu(false);
    }
    onToggleSection?.(next);
  }

  function handleTreeBrowseRef(payload: RefTreeSelectPayload): void {
    closeContextMenu(false);
    const event: BranchSelectionEvent = {
      entry: payload.entry,
      refName: payload.entry.fullName,
      shortName: payload.entry.shortName,
      intent: 'BrowseHistory',
      source: payload.source === 'keyboard' ? 'keyboard' : 'click',
    };
    onBrowseRef?.(event);
    onSelectRef?.(event);
  }

  function handleTreeCheckoutRef(payload: RefTreeSelectPayload): void {
    closeContextMenu(false);
    const check = isBranchCheckoutAllowed(payload.entry, { isBusy, disabled });
    if (!check.allowed) {
      return;
    }
    const event: BranchSelectionEvent = {
      entry: payload.entry,
      refName: payload.entry.fullName,
      shortName: payload.entry.shortName,
      intent: 'Checkout',
      source: 'double_click',
    };
    onCheckoutRef?.(event);
    onSelectRef?.(event);
  }

  function handleTreeContextMenu(payload: RefTreeContextMenuPayload): void {
    claimActiveBranchContextMenu(menuInstanceId, () => {
      contextMenu = null;
    });
    contextMenuSessionSeq += 1;
    contextMenu = {
      entry: payload.entry,
      triggerNodeId: payload.node.id,
      clientX: payload.clientX,
      clientY: payload.clientY,
    };
  }

  function dispatchContextMenuAction(item: BranchContextMenuItem): void {
    if (item.disabled || contextMenu === null) {
      return;
    }
    const targetEntry = contextMenu.entry;
    closeContextMenu(false);

    if (item.id === 'checkout') {
      const selectionEvent: BranchSelectionEvent = {
        entry: targetEntry,
        refName: targetEntry.fullName,
        shortName: targetEntry.shortName,
        intent: 'Checkout',
        source: 'context_menu',
      };
      onCheckoutRef?.(selectionEvent);
      onSelectRef?.(selectionEvent);
      onContextAction?.({
        action: 'checkout',
        entry: targetEntry,
        refName: targetEntry.fullName,
        shortName: targetEntry.shortName,
        intent: 'Checkout',
      });
      return;
    }

    const actionEvent: BranchContextActionEvent = {
      action: item.id,
      entry: targetEntry,
      refName: targetEntry.fullName,
      shortName: targetEntry.shortName,
    };

    switch (item.id) {
      case 'new_branch_from':
        onNewBranchFrom?.(targetEntry);
        break;
      case 'rename':
        onRenameBranch?.(targetEntry);
        break;
      case 'delete':
        onDeleteBranch?.(targetEntry);
        break;
      case 'merge_into_current':
        onMergeIntoCurrent?.(targetEntry);
        break;
      case 'rebase_current_onto':
        onRebaseCurrentOnto?.(targetEntry);
        break;
    }

    onContextAction?.(actionEvent);
  }

  function readActionAttribute(element: unknown): string | null {
    if (
      element !== null &&
      element !== undefined &&
      typeof element === 'object' &&
      typeof Reflect.get(element, 'getAttribute') === 'function'
    ) {
      return (
        Reflect.get(element, 'getAttribute') as (name: string) => string | null
      ).call(element, 'data-action');
    }
    return null;
  }

  function handleMenuKeyDown(event: KeyboardEvent): void {
    if (event.defaultPrevented === true) {
      return;
    }
    if (event.key === 'Escape') {
      event.preventDefault?.();
      event.stopPropagation?.();
      closeContextMenu(true);
      return;
    }
    if (event.key === 'Enter' || event.key === ' ') {
      const activeEl =
        typeof document !== 'undefined' ? document.activeElement : null;
      const actionId =
        readActionAttribute(event.target) ?? readActionAttribute(activeEl);
      if (actionId !== null) {
        const matched = contextMenuItems.find(
          (item) => item.id === actionId && !item.disabled,
        );
        if (matched) {
          event.preventDefault?.();
          event.stopPropagation?.();
          dispatchContextMenuAction(matched);
        }
      }
      return;
    }
    if (
      !menuElement ||
      (event.key !== 'ArrowDown' &&
        event.key !== 'ArrowUp' &&
        event.key !== 'Home' &&
        event.key !== 'End')
    ) {
      return;
    }
    const enabledItems = contextMenuItems.filter((item) => !item.disabled);
    if (enabledItems.length === 0) {
      return;
    }
    event.preventDefault?.();
    event.stopPropagation?.();
    const activeEl =
      typeof document !== 'undefined' ? document.activeElement : null;
    const activeAction =
      readActionAttribute(activeEl) ?? readActionAttribute(event.target);

    const currentIdx =
      activeAction !== null
        ? enabledItems.findIndex((item) => item.id === activeAction)
        : -1;
    let nextIdx = 0;
    if (event.key === 'Home') {
      nextIdx = 0;
    } else if (event.key === 'End') {
      nextIdx = enabledItems.length - 1;
    } else if (event.key === 'ArrowDown') {
      nextIdx = currentIdx < 0 ? 0 : (currentIdx + 1) % enabledItems.length;
    } else {
      nextIdx =
        currentIdx < 0
          ? enabledItems.length - 1
          : (currentIdx - 1 + enabledItems.length) % enabledItems.length;
    }

    const nextItem = enabledItems[nextIdx];
    const targetBtn: unknown = menuElement.querySelector(
      `[data-action="${nextItem.id}"]`,
    );
    if (
      targetBtn !== null &&
      typeof targetBtn === 'object' &&
      typeof Reflect.get(targetBtn, 'focus') === 'function'
    ) {
      (Reflect.get(targetBtn, 'focus') as () => void).call(targetBtn);
    }
  }
</script>

<section
  {@attach (node) => { sectionElement = node; return () => { sectionElement = null; }; }}
  class="branches-section"
  data-testid="branches-section"
  data-mode={mode}
  data-dirty={effectiveDirty ? 'true' : 'false'}
  aria-label={effectiveTitle}
>
  {#if showSectionHeader}
    <button
      type="button"
      class="branches-section-header"
      data-testid="branches-section-toggle"
      aria-expanded={isSectionExpanded}
      onclick={toggleSection}
    >
      <svg
        class={['chevron-icon', isSectionExpanded && 'chevron-icon-expanded']}
        width="12"
        height="12"
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        stroke-width="1.6"
        stroke-linecap="round"
        stroke-linejoin="round"
        aria-hidden="true"
      >
        <path d="M6 4l4 4-4 4" />
      </svg>
      <span class="branches-section-title">{effectiveTitle}</span>
      {#if effectiveEntries.length > 0}
        <span
          class="branches-section-count"
          data-testid="branches-section-count"
        >
          {effectiveEntries.length}
        </span>
      {/if}
    </button>
  {/if}

  {#if isSectionExpanded}
    {#if shouldRenderStatusMeta}
      <div
        class="branches-status-meta"
        data-testid="branches-status-meta"
      >
        <span
          class="branches-last-fetch"
          data-testid="branches-last-fetch"
          title={lastFetchTitle}
        >
          {lastFetchText}
        </span>
        {#if effectiveDirty}
          <span
            class="branches-dirty-badge"
            data-testid="branches-dirty-badge"
            title="工作区存在未提交改动"
          >
            工作区有改动
          </span>
        {/if}
      </div>
    {/if}

    <div class="branches-tree-host" data-testid="branches-tree-host">
      <RefTree
        {mode}
        {snapshot}
        entries={branches}
        dirty={effectiveDirty}
        lastFetchTimestampMs={effectiveLastFetchMs}
        {nowMs}
        {selectedRef}
        {defaultSelectedRef}
        {initialCollapsedIds}
        {collapseTagPaths}
        showMetaBar={false}
        disableHeadCheckout={mode === 'local'}
        ariaLabel={effectiveTreeAriaLabel}
        emptyText={effectiveEmptyText}
        testIdPrefix={treeTestIdPrefix}
        {onToggleCollapse}
        onBrowseRef={handleTreeBrowseRef}
        onCheckoutRef={handleTreeCheckoutRef}
        onContextMenu={handleTreeContextMenu}
      />
    </div>
  {/if}

  {#if contextMenu !== null}
    <div
      {@attach (node) => { menuElement = node; return () => { menuElement = null; }; }}
      class={[
        'branch-context-menu',
        contextMenuPositionStyle !== undefined && 'branch-context-menu-floating',
      ]}
      style={contextMenuPositionStyle}
      role="menu"
      tabindex={-1}
      data-testid="branch-context-menu"
      data-branch-context-menu="true"
      data-menu-mode={mode}
      data-target-ref={contextMenu.entry.fullName}
      data-target-short-name={contextMenu.entry.shortName}
      data-target-is-head={contextMenu.entry.isHead ? 'true' : 'false'}
      aria-label={resolveContextMenuAriaLabel(contextMenu.entry)}
      onkeydown={handleMenuKeyDown}
    >
      <div
        class="branch-context-menu-header"
        data-testid="branch-context-menu-header"
      >
        <span
          class="branch-context-menu-target"
          title={contextMenu.entry.shortName}
        >
          {contextMenu.entry.shortName}
        </span>
        {#if contextMenu.entry.isHead}
          <span class="branch-context-head-tag">HEAD</span>
        {/if}
      </div>

      <div class="branch-context-menu-items">
        {#each contextMenuItems as item (item.id)}
          {#if item.id === 'merge_into_current'}
            <div class="branch-context-separator" role="separator"></div>
          {/if}
          <button
            type="button"
            role="menuitem"
            class={[
              'branch-context-item',
              item.destructive && 'branch-context-item-destructive',
              item.disabled && 'branch-context-item-disabled',
            ]}
            disabled={item.disabled}
            aria-disabled={item.disabled ? 'true' : undefined}
            data-testid={`branch-context-action-${item.id}`}
            data-action={item.id}
            title={item.disabled && item.disabledReason ? item.disabledReason : item.label}
            onclick={() => dispatchContextMenuAction(item)}
            onkeydown={handleMenuKeyDown}
          >
            <span class="branch-context-item-label">{item.label}</span>
            {#if item.disabled && item.disabledReason}
              <span
                class="branch-context-reason"
                data-testid={`branch-context-reason-${item.id}`}
              >
                {item.disabledReason}
              </span>
            {/if}
          </button>
        {/each}
      </div>
    </div>
  {/if}
</section>

<style>
  .branches-section {
    position: relative;
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: none;
    -webkit-user-select: none;
  }

  .branches-section-header {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    width: 100%;
    padding: var(--space-1);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-muted);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
    text-align: left;
    cursor: pointer;
  }

  .branches-section-header:hover {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
  }

  .branches-section-header:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .chevron-icon {
    flex-shrink: 0;
    transition: transform 120ms ease;
  }

  .chevron-icon-expanded {
    transform: rotate(90deg);
  }

  .branches-section-title {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .branches-section-count {
    flex-shrink: 0;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .branches-status-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
    padding: 0 var(--space-2) var(--space-half);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    min-width: 0;
  }

  .branches-last-fetch {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .branches-dirty-badge {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .branches-tree-host {
    min-width: 0;
  }

  .branch-context-menu {
    position: absolute;
    top: var(--space-3);
    inset-inline-end: var(--space-1);
    z-index: 40;
    min-width: var(--sidebar-min-width);
    max-width: calc(var(--sidebar-width) + var(--space-3));
    padding: var(--space-1);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-md);
    background: var(--bg-panel);
    color: var(--text-primary);
    box-shadow: 0 var(--space-1) var(--space-3) rgba(0, 0, 0, 0.18);
    outline: none;
  }

  .branch-context-menu-floating {
    position: fixed;
    inset-inline-end: auto;
  }

  .branch-context-menu-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2) var(--space-1);
    margin-bottom: var(--space-half);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    min-width: 0;
  }

  .branch-context-menu-target {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
  }

  .branch-context-head-tag {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-selected);
    color: var(--accent-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .branch-context-menu-items {
    display: flex;
    flex-direction: column;
    gap: var(--space-hairline);
  }

  .branch-context-separator {
    height: var(--space-hairline);
    margin: var(--space-half) var(--space-1);
    background: var(--border-subtle);
  }

  .branch-context-item {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    gap: var(--space-hairline);
    width: 100%;
    padding: var(--space-1) var(--space-2);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    text-align: left;
    cursor: pointer;
    box-sizing: border-box;
  }

  .branch-context-item:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .branch-context-item:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .branch-context-item-destructive:not(:disabled) {
    color: var(--status-error-text);
  }

  .branch-context-item-destructive:hover:not(:disabled) {
    background: var(--status-error-bg);
  }

  .branch-context-item-disabled,
  .branch-context-item:disabled {
    opacity: 0.55;
    color: var(--text-muted);
    cursor: not-allowed;
  }

  .branch-context-item-label {
    white-space: nowrap;
  }

  .branch-context-reason {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    line-height: var(--line-height-base);
    white-space: normal;
  }
</style>
