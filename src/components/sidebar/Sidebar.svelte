<script module lang="ts">
  // 导出侧边栏五分区树构建、受控选择解析与键盘导航纯函数，供父级组件与单元测试直接复用
  export {
    SIDEBAR_SECTION_ORDER,
    SIDEBAR_SECTION_TITLES,
    buildBranchTree,
    flattenVisibleSidebarNodes,
    focusSidebarTreeNode,
    getNextFocusableNodeId,
    normalizeRemoteBranchRef,
    resolveEffectiveSelectedId,
    resolveSidebarKeyAction,
    toSidebarSelectionItem,
    type SidebarBranchFolderNode,
    type SidebarBranchInput,
    type SidebarBranchLeafNode,
    type SidebarBranchTreeNode,
    type SidebarItemKind,
    type SidebarKeyActionResult,
    type SidebarRemoteInput,
    type SidebarSectionId,
    type SidebarSelectionItem,
    type SidebarSubmoduleInput,
    type SidebarTagInput,
    type SidebarTreeDomRoot,
    type SidebarTreeInput,
    type SidebarVisibleNode,
  } from '$stores/focus.svelte';
</script>

<script lang="ts">
  // Tower 风格原生三栏侧边栏：严格按 WORKSPACE / BRANCHES / REMOTES / TAGS / SUBMODULES 组织并接入三栏真实 DOM 焦点链
  import {
    SIDEBAR_SECTION_ORDER,
    SIDEBAR_SECTION_TITLES,
    detectKeyboardPlatform,
    flattenVisibleSidebarNodes,
    focusSidebarTreeNode,
    focusStore,
    normalizeRemoteBranchRef,
    resolveEffectiveSelectedId,
    resolveSidebarKeyAction,
    toSidebarSelectionItem,
    type DeliveredWavesOption,
    type FocusStore,
    type FocusablePaneTarget,
    type KeyboardPlatform,
    type SidebarBranchInput,
    type SidebarRemoteInput,
    type SidebarSectionId,
    type SidebarSelectionItem,
    type SidebarSubmoduleInput,
    type SidebarTagInput,
    type SidebarVisibleNode,
  } from '$stores/focus.svelte';
  import type { RefEntry, RefTreeSnapshot } from '$lib/ipc_m11';
  import Branches from './Branches.svelte';
  import type {
    BranchContextActionEvent,
    BranchSelectionEvent,
  } from './Branches.svelte';

  interface SidebarProps {
    /** Working Copy 未提交变更数量，大于 0 时展示角标 */
    workingCopyChangeCount?: number;
    /** 本地分支列表（支持斜杠层级自动聚合成文件夹节点） */
    branches?: readonly SidebarBranchInput[];
    /** 远端列表（可包含远端分支子节点，内部自动规范化去重） */
    remotes?: readonly SidebarRemoteInput[];
    /** 标签列表 */
    tags?: readonly SidebarTagInput[];
    /** 子模块列表（计划波次 30B.4，未交付前以明确禁用占位呈现） */
    submodules?: readonly SidebarSubmoduleInput[];
    /** 完整仓库引用树快照（传入非 undefined 值时在 BRANCHES / REMOTES / TAGS 启用 Branches.svelte / RefTree.svelte，缺省兼容既有 10B.3 单测） */
    refTree?: RefTreeSnapshot | null;
    /** 受控引用树选中标识（支持 fullName 或 shortName，供 Branches / RefTree 高亮当前浏览引用） */
    selectedRef?: string | null;
    /** BRANCHES 区块工作区脏标记覆盖（省略时遵循 refTree.dirty） */
    branchesDirty?: boolean;
    /** BRANCHES 区块上次 Fetch 时间戳覆盖（省略时遵循 refTree.lastFetchTimestampMs） */
    branchesLastFetchTimestampMs?: number | null;
    /** 仓库当前是否忙碌（禁用分支右键写操作与双击 Checkout） */
    isBusy?: boolean;
    /** 统一禁用分支写操作开关 */
    branchesDisabled?: boolean;
    /** 是否在 BRANCHES 区块展示上次 Fetch 与工作区脏状态元信息（默认 true） */
    showBranchesStatusMeta?: boolean;
    /** 受控选中节点 ID；传入非 undefined 值（含 null）时始终由外部同步，省略时进入非受控模式 */
    selectedId?: string | null;
    /** 非受控模式下的初始默认选中节点 ID（默认 workspace:working_copy） */
    defaultSelectedId?: string | null;
    /** 初始折叠的分区或分支文件夹节点 ID 列表 */
    initialCollapsedIds?: readonly string[];
    /** 仅测试显式注入已交付波次（生产默认遵循 actionsStore 的 CURRENT_DELIVERED_WAVES） */
    deliveredWaves?: DeliveredWavesOption;
    /** 绑定的焦点 Store 实例（默认全局 focusStore） */
    focus?: FocusStore;
    /** 快捷键平台覆盖（默认按宿主自动检测） */
    platform?: KeyboardPlatform;
    /** 是否在侧边栏顶部展示 Bookmarks 视图切换入口（默认 false 以 100% 兼容既有 10B.3 单测） */
    showBookmarksEntry?: boolean;
    /** Bookmarks 视图当前是否处于激活态 */
    bookmarksSelected?: boolean;
    /** 单击或 Enter 选中可用侧边栏项回调 */
    onSelect?: (item: SidebarSelectionItem) => void;
    /** 单击顶部 Bookmarks 入口回调 */
    onSelectBookmarks?: () => void;
    /** 折叠或展开分区/文件夹/远端回调 */
    onToggleCollapse?: (nodeId: string, collapsed: boolean) => void;
    /** 单击/Enter 浏览引用历史回调（intent 恒为 BrowseHistory，绝不改 HEAD） */
    onBrowseRef?: (event: BranchSelectionEvent) => void;
    /** 双击或右键菜单「Checkout」检出引用回调（intent 恒为 Checkout） */
    onCheckoutRef?: (event: BranchSelectionEvent) => void;
    /** 分支右键菜单统一动作回调（全部 6 项均触发） */
    onBranchContextAction?: (event: BranchContextActionEvent) => void;
    /** 分支右键菜单：基于该分支新建分支（New Branch from…） */
    onNewBranchFrom?: (entry: RefEntry) => void;
    /** 分支右键菜单：重命名分支（Rename…） */
    onRenameBranch?: (entry: RefEntry) => void;
    /** 分支右键菜单：删除分支（Delete…） */
    onDeleteBranch?: (entry: RefEntry) => void;
    /** 分支右键菜单：合并到当前分支（Merge into current） */
    onMergeIntoCurrent?: (entry: RefEntry) => void;
    /** 分支右键菜单：将当前分支变基到该分支（Rebase current onto…） */
    onRebaseCurrentOnto?: (entry: RefEntry) => void;
  }

  let {
    workingCopyChangeCount = 0,
    branches = [],
    remotes = [],
    tags = [],
    submodules = [],
    refTree = undefined,
    selectedRef = undefined,
    branchesDirty = undefined,
    branchesLastFetchTimestampMs = undefined,
    isBusy = false,
    branchesDisabled = false,
    showBranchesStatusMeta = true,
    selectedId = undefined,
    defaultSelectedId = 'workspace:working_copy',
    initialCollapsedIds = [],
    deliveredWaves = undefined,
    focus = focusStore,
    platform = detectKeyboardPlatform(),
    showBookmarksEntry = false,
    bookmarksSelected = false,
    onSelect,
    onSelectBookmarks,
    onToggleCollapse,
    onBrowseRef = undefined,
    onCheckoutRef = undefined,
    onBranchContextAction = undefined,
    onNewBranchFrom = undefined,
    onRenameBranch = undefined,
    onDeleteBranch = undefined,
    onMergeIntoCurrent = undefined,
    onRebaseCurrentOnto = undefined,
  }: SidebarProps = $props();

  // 仅在非受控模式下保存用户本地点击选择，绝不覆盖外部受控 selectedId
  let internalSelectedId = $state<string | null | undefined>(undefined);
  let userFocusedId = $state<string | null>(null);
  let toggledCollapseMap = $state<Record<string, boolean>>({});
  let treeElement = $state<HTMLDivElement | null>(null);

  const isControlled = $derived<boolean>(selectedId !== undefined);
  const uncontrolledSelectedId = $derived<string | null>(
    internalSelectedId !== undefined ? internalSelectedId : defaultSelectedId,
  );

  const collapsedSet = $derived.by<ReadonlySet<string>>(() => {
    const next = new Set<string>(initialCollapsedIds);
    for (const [nodeId, isCollapsed] of Object.entries(toggledCollapseMap)) {
      if (isCollapsed) {
        next.add(nodeId);
      } else {
        next.delete(nodeId);
      }
    }
    return next;
  });

  const visibleNodes = $derived<SidebarVisibleNode[]>(
    flattenVisibleSidebarNodes({
      workingCopyChangeCount,
      branches,
      remotes,
      tags,
      submodules,
      collapsedIds: collapsedSet,
      deliveredWaves,
    }),
  );

  const activeSelectedId = $derived<string | null>(
    resolveEffectiveSelectedId({
      controlledSelectedId: selectedId,
      uncontrolledSelectedId,
      visibleNodes,
    }),
  );

  const sectionEntries = $derived.by(() =>
    SIDEBAR_SECTION_ORDER.map((sectionId) => {
      const header = visibleNodes.find(
        (node) => node.kind === 'section' && node.section === sectionId,
      );
      const items = visibleNodes.filter(
        (node) => node.kind !== 'section' && node.section === sectionId,
      );
      return {
        sectionId,
        title: SIDEBAR_SECTION_TITLES[sectionId],
        header,
        items,
      };
    }),
  );

  const useRefTreeView = $derived<boolean>(
    refTree !== undefined ||
      onBrowseRef !== undefined ||
      onCheckoutRef !== undefined ||
      onBranchContextAction !== undefined ||
      onNewBranchFrom !== undefined ||
      onRenameBranch !== undefined ||
      onDeleteBranch !== undefined ||
      onMergeIntoCurrent !== undefined ||
      onRebaseCurrentOnto !== undefined,
  );

  // 当父级启用 11C 引用树视图但权威 refTree 尚未返回时，从轻量 branches/remotes/tags 构造降级 RefEntry 列表
  const fallbackLocalBranchEntries = $derived.by<RefEntry[]>(() => {
    if (refTree !== null && refTree !== undefined) {
      return [];
    }
    const entries: RefEntry[] = [];
    for (const branch of branches) {
      const shortName = branch.name.trim().replace(/^\/+|\/+$/g, '');
      if (shortName.length === 0) {
        continue;
      }
      const ahead = typeof branch.ahead === 'number' ? Math.max(0, branch.ahead) : 0;
      const behind = typeof branch.behind === 'number' ? Math.max(0, branch.behind) : 0;
      entries.push({
        fullName: `refs/heads/${shortName}`,
        shortName,
        kind: 'LocalBranch',
        targetOid: '',
        isHead: branch.isHead === true,
        upstreamFullName: null,
        aheadBehind:
          branch.ahead !== undefined || branch.behind !== undefined
            ? { ahead, behind, diverged: ahead > 0 && behind > 0 }
            : null,
        remoteName: null,
      });
    }
    return entries;
  });

  const fallbackRemoteBranchEntries = $derived.by<RefEntry[]>(() => {
    if (refTree !== null && refTree !== undefined) {
      return [];
    }
    const seen = new Set<string>();
    const entries: RefEntry[] = [];
    for (const remote of remotes) {
      const remoteName = remote.name.trim();
      if (remoteName.length === 0) {
        continue;
      }
      for (const rawBranch of remote.branches ?? []) {
        const normalized = normalizeRemoteBranchRef(remoteName, rawBranch);
        if (!normalized) {
          continue;
        }
        const fullName = `refs/remotes/${normalized.fullRef}`;
        if (seen.has(fullName)) {
          continue;
        }
        seen.add(fullName);
        entries.push({
          fullName,
          shortName: normalized.fullRef,
          kind: 'RemoteBranch',
          targetOid: '',
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName,
        });
      }
    }
    return entries;
  });

  const fallbackTagEntries = $derived.by<RefEntry[]>(() => {
    if (refTree !== null && refTree !== undefined) {
      return [];
    }
    const seen = new Set<string>();
    const entries: RefEntry[] = [];
    for (const tag of tags) {
      const shortName = tag.name.trim();
      if (shortName.length === 0) {
        continue;
      }
      const fullName = `refs/tags/${shortName}`;
      if (seen.has(fullName)) {
        continue;
      }
      seen.add(fullName);
      entries.push({
        fullName,
        shortName,
        kind: 'Tag',
        targetOid: tag.targetOid ?? '',
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      });
    }
    return entries;
  });

  const outerNavigableNodes = $derived<SidebarVisibleNode[]>(
    useRefTreeView
      ? visibleNodes.filter(
          (node) =>
            node.kind === 'section' ||
            (node.section !== 'branches' &&
              node.section !== 'remotes' &&
              node.section !== 'tags'),
        )
      : visibleNodes,
  );

  const focusableNodes = $derived<SidebarVisibleNode[]>(
    outerNavigableNodes.filter((node) => !node.disabled),
  );

  const effectiveFocusedId = $derived.by<string | null>(() => {
    if (
      userFocusedId !== null &&
      focusableNodes.some((node) => node.id === userFocusedId)
    ) {
      return userFocusedId;
    }
    if (
      activeSelectedId !== null &&
      focusableNodes.some((node) => node.id === activeSelectedId)
    ) {
      return activeSelectedId;
    }
    return focusableNodes[0]?.id ?? null;
  });

  // 外部受控 selectedId 变更时重置游标聚焦，确保高亮与 roving tabindex 同步跟随外部状态
  let lastExternalSelectedId: string | null | undefined = undefined;
  $effect(() => {
    const nextExternal = selectedId;
    if (nextExternal !== lastExternalSelectedId) {
      lastExternalSelectedId = nextExternal;
      if (nextExternal !== undefined) {
        userFocusedId = null;
      }
    }
  });

  // 将真实侧边栏树焦点目标注册到 focusStore，三栏切换时直接把 DOM 焦点落到当前唯一活跃树节点
  $effect(() => {
    const targetFocusStore = focus;
    const currentTree = treeElement;
    if (!currentTree) {
      return;
    }
    const paneTarget: FocusablePaneTarget = {
      focus: () => {
        focusActiveTreeItem();
      },
    };
    return targetFocusStore.registerPaneTarget('sidebar', paneTarget);
  });

  function getEmptySectionText(sectionId: SidebarSectionId): string {
    if (sectionId === 'branches') {
      return 'No local branches';
    }
    if (sectionId === 'remotes') {
      return 'No remotes configured';
    }
    if (sectionId === 'tags') {
      return 'No tags';
    }
    if (sectionId === 'submodules') {
      return 'No submodules';
    }
    return 'Empty';
  }

  function getNodeTestId(node: SidebarVisibleNode): string {
    if (node.id === 'workspace:working_copy') {
      return 'sidebar-item-working-copy';
    }
    if (node.id === 'workspace:history') {
      return 'sidebar-item-history';
    }
    if (node.id === 'workspace:stashes') {
      return 'sidebar-item-stashes';
    }
    if (node.id === 'submodules:placeholder') {
      return 'sidebar-placeholder-submodules';
    }
    return `sidebar-node-${node.id}`;
  }

  function getDisabledTitle(node: SidebarVisibleNode): string | undefined {
    if (!node.disabled) {
      return undefined;
    }
    if (node.plannedWave) {
      return `${node.label}（未接入，计划波次 ${node.plannedWave}）`;
    }
    return `${node.label}（暂不可用）`;
  }

  function handleSidebarFocusIn(): void {
    focus.setScope('sidebar', { isTextInputFocused: false });
  }

  function focusActiveTreeItem(): void {
    const targetId = effectiveFocusedId;
    if (targetId !== null && focusSidebarTreeNode(treeElement, targetId)) {
      userFocusedId = targetId;
      return;
    }
    treeElement?.focus();
  }

  function handleTreeContainerFocus(event: FocusEvent): void {
    if (event.target === event.currentTarget) {
      focusActiveTreeItem();
    }
  }

  function focusNodeElement(nodeId: string): void {
    userFocusedId = nodeId;
    focusSidebarTreeNode(treeElement, nodeId);
  }

  function setCollapsed(nodeId: string, collapsed: boolean): void {
    toggledCollapseMap = {
      ...toggledCollapseMap,
      [nodeId]: collapsed,
    };
    onToggleCollapse?.(nodeId, collapsed);
  }

  function toggleCollapse(nodeId: string): void {
    const currentlyCollapsed = collapsedSet.has(nodeId);
    setCollapsed(nodeId, !currentlyCollapsed);
  }

  function selectNode(node: SidebarVisibleNode): void {
    if (node.disabled || !node.selectable) {
      return;
    }
    focus.setScope('sidebar', { isTextInputFocused: false });
    userFocusedId = node.id;
    if (!isControlled) {
      internalSelectedId = node.id;
    }

    const item = toSidebarSelectionItem(node);
    focus.setSelectedSidebarItem(item);
    onSelect?.(item);
  }

  function handleSectionClick(node: SidebarVisibleNode): void {
    if (node.disabled) {
      return;
    }
    focus.setScope('sidebar', { isTextInputFocused: false });
    userFocusedId = node.id;
    toggleCollapse(node.id);
  }

  function handleItemClick(node: SidebarVisibleNode): void {
    if (node.disabled) {
      return;
    }
    if (node.selectable) {
      selectNode(node);
    } else {
      focus.setScope('sidebar', { isTextInputFocused: false });
      userFocusedId = node.id;
    }
    if (node.expandable) {
      toggleCollapse(node.id);
    }
  }

  function handleEmbeddedBrowseRef(event: BranchSelectionEvent): void {
    focus.setScope('sidebar', { isTextInputFocused: false });
    onBrowseRef?.(event);
  }

  function handleEmbeddedCheckoutRef(event: BranchSelectionEvent): void {
    focus.setScope('sidebar', { isTextInputFocused: false });
    if (isBusy || branchesDisabled) {
      return;
    }
    onCheckoutRef?.(event);
  }

  function handleTreeKeyDown(event: KeyboardEvent): void {
    // 嵌入的 Branches / RefTree 已处理的方向键与 Enter 事件不再重复冒泡至外层导航树
    if (event.defaultPrevented) {
      return;
    }
    const keyAction = resolveSidebarKeyAction(
      outerNavigableNodes,
      effectiveFocusedId,
      event,
      platform,
    );

    switch (keyAction.type) {
      case 'focus':
        event.preventDefault();
        focusNodeElement(keyAction.nodeId);
        break;
      case 'expand':
        event.preventDefault();
        userFocusedId = keyAction.nodeId;
        setCollapsed(keyAction.nodeId, false);
        break;
      case 'collapse':
        event.preventDefault();
        userFocusedId = keyAction.nodeId;
        setCollapsed(keyAction.nodeId, true);
        break;
      case 'toggle':
        event.preventDefault();
        userFocusedId = keyAction.nodeId;
        toggleCollapse(keyAction.nodeId);
        break;
      case 'select':
        event.preventDefault();
        selectNode(keyAction.node);
        break;
      case 'none':
        break;
    }
  }
</script>

<aside
  class="turret-sidebar"
  data-testid="tower-sidebar"
  data-focus-scope="sidebar"
  aria-label="仓库导航侧边栏"
  onfocusin={handleSidebarFocusIn}
>
  {#if showBookmarksEntry}
    <div class="sidebar-bookmarks-bar" data-testid="sidebar-bookmarks-bar">
      <button
        type="button"
        class={[
          'sidebar-bookmarks-btn',
          bookmarksSelected && 'sidebar-bookmarks-btn-selected',
        ]}
        data-testid="sidebar-item-bookmarks"
        aria-current={bookmarksSelected ? 'page' : undefined}
        onclick={() => {
          focus.setScope('sidebar', { isTextInputFocused: false });
          onSelectBookmarks?.();
        }}
      >
        <svg
          class="node-icon"
          width="13"
          height="13"
          viewBox="0 0 16 16"
          fill="none"
          stroke="currentColor"
          stroke-width="1.4"
          stroke-linecap="round"
          stroke-linejoin="round"
          aria-hidden="true"
        >
          <path d="M4 2.5h8v11l-4-2.8-4 2.8z" />
        </svg>
        <span class="row-label">Bookmarks</span>
      </button>
    </div>
  {/if}

  <div
    {@attach (node) => { treeElement = node; return () => { treeElement = null; }; }}
    class="sidebar-tree"
    role="tree"
    tabindex={-1}
    aria-label="仓库分区导航树"
    onfocus={handleTreeContainerFocus}
    onkeydown={handleTreeKeyDown}
  >
    {#each sectionEntries as entry (entry.sectionId)}
      <section
        class="sidebar-section"
        data-testid={`sidebar-section-${entry.sectionId}`}
        data-section={entry.sectionId}
      >
        {#if entry.header}
          <button
            type="button"
            class="sidebar-section-header"
            role="treeitem"
            aria-level={1}
            aria-expanded={entry.header.expanded}
            aria-selected={false}
            data-node-id={entry.header.id}
            data-node-kind="section"
            data-planned-wave={entry.header.plannedWave}
            data-testid={`sidebar-section-toggle-${entry.sectionId}`}
            tabindex={!entry.header.disabled && effectiveFocusedId === entry.header.id ? 0 : -1}
            onclick={() => {
              if (entry.header) {
                handleSectionClick(entry.header);
              }
            }}
            onfocus={() => {
              if (entry.header && !entry.header.disabled) {
                userFocusedId = entry.header.id;
              }
            }}
          >
            <svg
              class={['chevron-icon', entry.header.expanded && 'chevron-icon-expanded']}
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
            <span class="sidebar-section-title">{entry.title}</span>
            {#if entry.sectionId !== 'workspace' && (entry.header.badgeCount ?? 0) > 0}
              <span class="section-count">{entry.header.badgeCount}</span>
            {/if}
          </button>

          {#if entry.header.expanded}
            <div
              class="sidebar-group"
              role="group"
              aria-label={entry.title}
              data-testid={`sidebar-group-${entry.sectionId}`}
            >
              {#if useRefTreeView && entry.sectionId === 'branches'}
                <div class="sidebar-ref-tree-slot" data-testid="sidebar-branches-ref-tree">
                  {#key refTree?.repoId ?? '__no_repo__'}
                    <Branches
                      snapshot={refTree ?? null}
                      branches={refTree !== null && refTree !== undefined
                        ? undefined
                        : fallbackLocalBranchEntries}
                      mode="local"
                      dirty={branchesDirty}
                      lastFetchTimestampMs={branchesLastFetchTimestampMs}
                      {selectedRef}
                      showSectionHeader={false}
                      showStatusMeta={showBranchesStatusMeta}
                      {isBusy}
                      disabled={branchesDisabled}
                      emptyText="No local branches"
                      treeTestIdPrefix="branches-tree"
                      {onToggleCollapse}
                      onBrowseRef={handleEmbeddedBrowseRef}
                      onCheckoutRef={handleEmbeddedCheckoutRef}
                      onContextAction={onBranchContextAction}
                      {onNewBranchFrom}
                      {onRenameBranch}
                      {onDeleteBranch}
                      {onMergeIntoCurrent}
                      {onRebaseCurrentOnto}
                    />
                  {/key}
                </div>
              {:else if useRefTreeView && entry.sectionId === 'remotes'}
                <div class="sidebar-ref-tree-slot" data-testid="sidebar-remotes-ref-tree">
                  {#key refTree?.repoId ?? '__no_repo__'}
                    <Branches
                      snapshot={refTree ?? null}
                      branches={refTree !== null && refTree !== undefined
                        ? undefined
                        : fallbackRemoteBranchEntries}
                      mode="remote"
                      {selectedRef}
                      showSectionHeader={false}
                      showStatusMeta={false}
                      {isBusy}
                      disabled={branchesDisabled}
                      emptyText="No remotes configured"
                      treeTestIdPrefix="remotes-tree"
                      {onToggleCollapse}
                      onBrowseRef={handleEmbeddedBrowseRef}
                      onCheckoutRef={handleEmbeddedCheckoutRef}
                      onContextAction={onBranchContextAction}
                      {onNewBranchFrom}
                      {onRenameBranch}
                      {onDeleteBranch}
                      {onMergeIntoCurrent}
                      {onRebaseCurrentOnto}
                    />
                  {/key}
                </div>
              {:else if useRefTreeView && entry.sectionId === 'tags'}
                <div class="sidebar-ref-tree-slot" data-testid="sidebar-tags-ref-tree">
                  {#key refTree?.repoId ?? '__no_repo__'}
                    <Branches
                      snapshot={refTree ?? null}
                      branches={refTree !== null && refTree !== undefined
                        ? undefined
                        : fallbackTagEntries}
                      mode="tags"
                      {selectedRef}
                      showSectionHeader={false}
                      showStatusMeta={false}
                      {isBusy}
                      disabled={branchesDisabled}
                      emptyText="No tags"
                      treeTestIdPrefix="tags-tree"
                      {onToggleCollapse}
                      onBrowseRef={handleEmbeddedBrowseRef}
                      onCheckoutRef={handleEmbeddedCheckoutRef}
                      onContextAction={onBranchContextAction}
                      {onNewBranchFrom}
                      {onRenameBranch}
                      {onDeleteBranch}
                      {onMergeIntoCurrent}
                      {onRebaseCurrentOnto}
                    />
                  {/key}
                </div>
              {:else if entry.items.length > 0}
                {#each entry.items as node (node.id)}
                  <button
                    type="button"
                    class={[
                      'sidebar-row',
                      !node.disabled && activeSelectedId === node.id && 'sidebar-row-selected',
                      node.kind === 'branch_folder' && 'sidebar-row-folder',
                      node.isHead && 'sidebar-row-head',
                      node.disabled && 'sidebar-row-disabled',
                    ]}
                    style={`--tree-depth: ${node.depth}`}
                    role="treeitem"
                    disabled={node.disabled}
                    aria-disabled={node.disabled ? 'true' : undefined}
                    aria-level={node.depth + 2}
                    aria-selected={!node.disabled && activeSelectedId === node.id}
                    aria-current={!node.disabled &&
                    node.kind === 'workspace' &&
                    activeSelectedId === node.id
                      ? 'page'
                      : undefined}
                    aria-expanded={node.expandable ? node.expanded : undefined}
                    data-node-id={node.id}
                    data-node-kind={node.kind}
                    data-full-name={node.fullName}
                    data-disabled={node.disabled ? 'true' : undefined}
                    data-planned-wave={node.plannedWave}
                    data-head={node.isHead ? 'true' : undefined}
                    data-change-count={node.id === 'workspace:working_copy'
                      ? workingCopyChangeCount
                      : undefined}
                    data-testid={getNodeTestId(node)}
                    title={getDisabledTitle(node)}
                    tabindex={!node.disabled && effectiveFocusedId === node.id ? 0 : -1}
                    onclick={() => handleItemClick(node)}
                    onfocus={() => {
                      if (!node.disabled) {
                        userFocusedId = node.id;
                      }
                    }}
                  >
                    <span class="row-prefix">
                      {#if node.expandable}
                        <svg
                          class={['chevron-icon', node.expanded && 'chevron-icon-expanded']}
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
                      {:else}
                        <span class="chevron-spacer" aria-hidden="true"></span>
                      {/if}

                      {#if node.id === 'workspace:working_copy'}
                        <svg
                          class="node-icon"
                          width="13"
                          height="13"
                          viewBox="0 0 16 16"
                          fill="none"
                          stroke="currentColor"
                          stroke-width="1.4"
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          aria-hidden="true"
                        >
                          <path d="M4 2.5h5.5L12.5 5.5v8H4z" />
                          <path d="M9.5 2.5v3h3" />
                        </svg>
                      {:else if node.id === 'workspace:history'}
                        <svg
                          class="node-icon"
                          width="13"
                          height="13"
                          viewBox="0 0 16 16"
                          fill="none"
                          stroke="currentColor"
                          stroke-width="1.4"
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          aria-hidden="true"
                        >
                          <circle cx="8" cy="8" r="5.5" />
                          <path d="M8 5v3.2l2.2 1.3" />
                        </svg>
                      {:else if node.id === 'workspace:stashes'}
                        <svg
                          class="node-icon"
                          width="13"
                          height="13"
                          viewBox="0 0 16 16"
                          fill="none"
                          stroke="currentColor"
                          stroke-width="1.4"
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          aria-hidden="true"
                        >
                          <rect x="2.5" y="3.5" width="11" height="3" rx="0.8" />
                          <path d="M3.5 6.5v6h9v-6" />
                          <path d="M6.5 9.2h3" />
                        </svg>
                      {:else if node.kind === 'branch_folder'}
                        <svg
                          class="node-icon"
                          width="13"
                          height="13"
                          viewBox="0 0 16 16"
                          fill="none"
                          stroke="currentColor"
                          stroke-width="1.4"
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          aria-hidden="true"
                        >
                          <path d="M2.5 4.5h4l1.2 1.5h5.8v6.5h-11z" />
                        </svg>
                      {:else if node.kind === 'branch' || node.kind === 'remote_branch'}
                        <svg
                          class="node-icon"
                          width="13"
                          height="13"
                          viewBox="0 0 16 16"
                          fill="none"
                          stroke="currentColor"
                          stroke-width="1.4"
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          aria-hidden="true"
                        >
                          <circle cx="5" cy="4" r="1.5" />
                          <circle cx="5" cy="12" r="1.5" />
                          <circle cx="11" cy="6.5" r="1.5" />
                          <path d="M5 5.5v5" />
                          <path d="M5 10.5c0-2 6-1.5 6-2.5" />
                        </svg>
                      {:else if node.kind === 'remote'}
                        <svg
                          class="node-icon"
                          width="13"
                          height="13"
                          viewBox="0 0 16 16"
                          fill="none"
                          stroke="currentColor"
                          stroke-width="1.4"
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          aria-hidden="true"
                        >
                          <circle cx="8" cy="8" r="5.5" />
                          <path d="M2.5 8h11" />
                          <path d="M8 2.5c1.7 1.6 1.7 9.4 0 11" />
                          <path d="M8 2.5c-1.7 1.6-1.7 9.4 0 11" />
                        </svg>
                      {:else if node.kind === 'submodule' || node.kind === 'placeholder'}
                        <svg
                          class="node-icon"
                          width="13"
                          height="13"
                          viewBox="0 0 16 16"
                          fill="none"
                          stroke="currentColor"
                          stroke-width="1.4"
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          aria-hidden="true"
                        >
                          <path d="M8 2.5l4.8 2.7v5.6L8 13.5l-4.8-2.7V5.2z" />
                          <path d="M8 8v5.5" />
                          <path d="M3.2 5.2L8 8l4.8-2.8" />
                        </svg>
                      {:else}
                        <svg
                          class="node-icon"
                          width="13"
                          height="13"
                          viewBox="0 0 16 16"
                          fill="none"
                          stroke="currentColor"
                          stroke-width="1.4"
                          stroke-linecap="round"
                          stroke-linejoin="round"
                          aria-hidden="true"
                        >
                          <path d="M3 3h4.5l5.5 5.5-4.5 4.5L3 7.5z" />
                          <circle cx="5.7" cy="5.7" r="0.8" fill="currentColor" />
                        </svg>
                      {/if}
                    </span>

                    <span class="row-label" title={node.fullName}>{node.label}</span>

                    <span class="row-trailing">
                      {#if node.id === 'workspace:working_copy' && workingCopyChangeCount > 0}
                        <span
                          class="change-badge"
                          data-testid="working-copy-badge"
                          title={`Working Copy 未提交变更 ${workingCopyChangeCount} 项`}
                        >
                          {workingCopyChangeCount}
                        </span>
                      {/if}

                      {#if node.kind === 'branch' && node.isHead}
                        <span
                          class="head-pill"
                          data-testid="branch-head-indicator"
                          title="当前检出分支 (HEAD)"
                        >
                          HEAD
                        </span>
                      {/if}

                      {#if node.kind === 'branch' && ((node.ahead ?? 0) > 0 || (node.behind ?? 0) > 0)}
                        <span class="sync-badge" data-testid="branch-sync-badge">
                          {#if (node.ahead ?? 0) > 0}
                            <span class="sync-ahead">↑{node.ahead}</span>
                          {/if}
                          {#if (node.behind ?? 0) > 0}
                            <span class="sync-behind">↓{node.behind}</span>
                          {/if}
                        </span>
                      {/if}

                      {#if node.kind === 'branch_folder' && (node.badgeCount ?? 0) > 0}
                        <span class="folder-count">{node.badgeCount}</span>
                      {/if}
                    </span>
                  </button>
                {/each}
              {:else}
                <p
                  class="sidebar-empty"
                  data-testid={`sidebar-empty-${entry.sectionId}`}
                >
                  {getEmptySectionText(entry.sectionId)}
                </p>
              {/if}
            </div>
          {/if}
        {/if}
      </section>
    {/each}
  </div>
</aside>

<style>
  .turret-sidebar {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-width: var(--sidebar-min-width);
    background: var(--bg-sidebar);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    overflow-y: auto;
    user-select: none;
    -webkit-user-select: none;
  }

  .sidebar-bookmarks-bar {
    padding: var(--space-2) var(--space-2) var(--space-1);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .sidebar-bookmarks-btn {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    width: 100%;
    padding: var(--space-1) var(--space-2);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 500;
    text-align: left;
    cursor: pointer;
  }

  .sidebar-bookmarks-btn:hover {
    background: var(--bg-surface-hover);
  }

  .sidebar-bookmarks-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .sidebar-bookmarks-btn-selected {
    background: var(--bg-selected);
    color: var(--accent-primary);
    font-weight: 600;
  }

  .sidebar-bookmarks-btn-selected:hover {
    background: var(--bg-selected);
  }

  .sidebar-tree {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2);
    outline: none;
  }

  .sidebar-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .sidebar-section-header {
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

  .sidebar-section-header:hover {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
  }

  .sidebar-section-header:focus-visible,
  .sidebar-row:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .sidebar-section-title {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .section-count,
  .folder-count {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .sidebar-group {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
  }

  .sidebar-row {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    width: 100%;
    padding-block: var(--space-1);
    padding-inline-start: calc(var(--space-1) + var(--tree-depth, 0) * var(--space-3));
    padding-inline-end: var(--space-2);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    text-align: left;
    cursor: pointer;
  }

  .sidebar-row:hover {
    background: var(--bg-surface-hover);
  }

  .sidebar-row-selected {
    background: var(--bg-selected);
    font-weight: 500;
  }

  .sidebar-row-selected:hover {
    background: var(--bg-selected);
  }

  .sidebar-row-folder {
    color: var(--text-secondary);
  }

  .sidebar-row-head .row-label {
    font-weight: 600;
  }

  .sidebar-row-disabled,
  .sidebar-row:disabled {
    opacity: 0.45;
    color: var(--text-muted);
    cursor: not-allowed;
  }

  .sidebar-row-disabled:hover,
  .sidebar-row:disabled:hover {
    background: transparent;
  }

  .row-prefix {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .sidebar-row-selected .row-prefix {
    color: var(--accent-primary);
  }

  .chevron-icon {
    flex-shrink: 0;
    transition: transform 120ms ease;
  }

  .chevron-icon-expanded {
    transform: rotate(90deg);
  }

  .chevron-spacer {
    display: inline-block;
    width: var(--space-3);
    flex-shrink: 0;
  }

  .node-icon {
    flex-shrink: 0;
  }

  .row-label {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .row-trailing {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .change-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    background: var(--accent-primary);
    color: var(--accent-contrast);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .head-pill {
    padding: 0 var(--space-1);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--accent-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
  }

  .sync-badge {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
  }

  .sync-ahead,
  .sync-behind {
    white-space: nowrap;
  }

  .sidebar-ref-tree-slot {
    min-width: 0;
  }

  .sidebar-empty {
    margin: 0;
    padding: var(--space-half) var(--space-2);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }
</style>
