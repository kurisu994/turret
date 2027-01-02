// 侧边栏分区树、降级引用条目与键盘导航交互纯逻辑
import type { RemoteEntry, TagEntry } from '$lib/ipc';
import type { RefEntry, RefTreeSnapshot } from '$lib/ipc_m11';
import {
  SIDEBAR_SECTION_ORDER,
  SIDEBAR_SECTION_TITLES,
  normalizeRemoteBranchRef,
  resolveSidebarKeyAction,
  type KeyboardPlatform,
  type SidebarBranchInput,
  type SidebarRemoteInput,
  type SidebarSectionId,
  type SidebarTagInput,
  type SidebarVisibleNode,
} from '$stores/focus.svelte';
import type { SidebarSectionEntry } from './sidebar-types';

/** 合并初始折叠列表与用户切换记录，得到当前折叠节点集合 */
export function mergeCollapsedToggleMap(
  initialCollapsedIds: readonly string[],
  toggledCollapseMap: Readonly<Record<string, boolean>>,
): ReadonlySet<string> {
  const next = new Set<string>(initialCollapsedIds);
  for (const [nodeId, isCollapsed] of Object.entries(toggledCollapseMap)) {
    if (isCollapsed) {
      next.add(nodeId);
    } else {
      next.delete(nodeId);
    }
  }
  return next;
}

/** 侧边栏五分区中文无障碍分组名 */
const SIDEBAR_SECTION_ARIA_LABELS: Readonly<Record<SidebarSectionId, string>> = {
  workspace: '工作区（Workspace）',
  branches: '本地分支（Local Branches）',
  remotes: '远端分支（Remotes）',
  tags: '标签（Tags）',
  submodules: '子模块（Submodules）',
};

/** 将可见节点列表按五分区归类为标题栏与条目组（支持融合 refTree 计数与 HEAD 状态） */
export function buildSidebarSectionEntries(
  visibleNodes: readonly SidebarVisibleNode[],
  options?: {
    refTree?: RefTreeSnapshot | null;
    remoteEntries?: readonly RemoteEntry[] | null;
    tagEntries?: readonly TagEntry[] | null;
    isDetachedHead?: boolean;
    hasLocalHead?: boolean;
  },
): SidebarSectionEntry[] {
  const refTree = options?.refTree ?? null;
  const remoteEntries = options?.remoteEntries ?? null;
  const tagEntries = options?.tagEntries ?? null;
  const isDetachedHead = options?.isDetachedHead === true;
  return SIDEBAR_SECTION_ORDER.map((sectionId) => {
    const header = visibleNodes.find(
      (node) => node.kind === 'section' && node.section === sectionId,
    );
    const items = visibleNodes.filter(
      (node) => node.kind !== 'section' && node.section === sectionId,
    );

    let displayCount = header?.badgeCount ?? 0;
    if (sectionId === 'remotes' && remoteEntries !== null) {
      displayCount = remoteEntries.length;
    } else if (sectionId === 'tags' && tagEntries !== null) {
      displayCount = tagEntries.length;
    } else if (refTree !== null) {
      if (sectionId === 'branches') {
        displayCount = refTree.localBranches.length;
      } else if (sectionId === 'remotes') {
        const remoteNames = new Set<string>();
        for (const entry of refTree.remoteBranches) {
          const inferred =
            entry.remoteName?.trim() ||
            (entry.shortName.includes('/') ? entry.shortName.split('/')[0] : 'origin');
          if (inferred.length > 0) {
            remoteNames.add(inferred);
          }
        }
        displayCount = remoteNames.size;
      } else if (sectionId === 'tags') {
        displayCount = refTree.tags.length;
      }
    }

    // 当权威 refTree 已加载时严格以 refTree.localBranches 为准，禁止外部回退分支列表短路覆盖
    const hasLocalHeadFromTree =
      !isDetachedHead &&
      (refTree !== null
        ? refTree.localBranches.some((entry) => entry.isHead)
        : options?.hasLocalHead !== undefined
          ? options.hasLocalHead === true
          : items.some((item) => item.isHead === true || item.hasHead === true));

    const containsDetachedHead = sectionId === 'branches' && isDetachedHead;
    const containsHead =
      sectionId === 'branches' && (containsDetachedHead || hasLocalHeadFromTree);

    return {
      sectionId,
      title: SIDEBAR_SECTION_TITLES[sectionId],
      ariaLabel: SIDEBAR_SECTION_ARIA_LABELS[sectionId],
      displayCount,
      containsHead,
      containsDetachedHead,
      header,
      items,
    };
  });
}

/** 判断是否启用 11C 引用树视图（传入 refTree 或任一分支回调即启用） */
export function shouldUseRefTreeView(input: {
  refTree: RefTreeSnapshot | null | undefined;
  hasCallback: boolean;
}): boolean {
  return input.refTree !== undefined || input.hasCallback;
}

/** 当权威 refTree 尚未返回时，从轻量本地分支输入构造降级 RefEntry 列表 */
export function buildFallbackLocalBranchEntries(
  refTree: RefTreeSnapshot | null | undefined,
  branches: readonly SidebarBranchInput[],
  isDetachedHead = false,
): RefEntry[] {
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
      isHead: !isDetachedHead && branch.isHead === true,
      upstreamFullName: null,
      aheadBehind:
        branch.ahead !== undefined || branch.behind !== undefined
          ? { ahead, behind, diverged: ahead > 0 && behind > 0 }
          : null,
      remoteName: null,
    });
  }
  return entries;
}

/** 当权威 refTree 尚未返回时，从轻量远端输入构造降级 RefEntry 列表 */
export function buildFallbackRemoteBranchEntries(
  refTree: RefTreeSnapshot | null | undefined,
  remotes: readonly SidebarRemoteInput[],
): RefEntry[] {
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
}

/** 当权威 refTree 尚未返回时，从轻量标签输入构造降级 RefEntry 列表 */
export function buildFallbackTagEntries(
  refTree: RefTreeSnapshot | null | undefined,
  tags: readonly SidebarTagInput[],
): RefEntry[] {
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
}

/** 计算外层导航树节点：启用引用树视图时排除嵌入到 Branches 的 branches/remotes/tags 节点 */
export function buildOuterNavigableNodes(
  visibleNodes: readonly SidebarVisibleNode[],
  useRefTreeView: boolean,
): SidebarVisibleNode[] {
  if (!useRefTreeView) {
    return [...visibleNodes];
  }
  return visibleNodes.filter(
    (node) =>
      node.kind === 'section' ||
      (node.section !== 'branches' &&
        node.section !== 'remotes' &&
        node.section !== 'tags'),
  );
}

/** 过滤不可聚焦节点，得到外层键盘导航可停靠节点列表 */
export function filterFocusableSidebarNodes(
  outerNavigableNodes: readonly SidebarVisibleNode[],
): SidebarVisibleNode[] {
  return outerNavigableNodes.filter((node) => !node.disabled);
}

/** 解析外层导航树当前有效焦点节点 ID（用户游标 > 受控选中 > 首个可聚焦节点） */
export function resolveEffectiveSidebarFocusedId(params: {
  userFocusedId: string | null;
  activeSelectedId: string | null;
  focusableNodes: readonly SidebarVisibleNode[];
}): string | null {
  if (
    params.userFocusedId !== null &&
    params.focusableNodes.some((node) => node.id === params.userFocusedId)
  ) {
    return params.userFocusedId;
  }
  if (
    params.activeSelectedId !== null &&
    params.focusableNodes.some((node) => node.id === params.activeSelectedId)
  ) {
    return params.activeSelectedId;
  }
  return params.focusableNodes[0]?.id ?? null;
}

/** 解析分区空列表提示文案 */
export function getSidebarEmptySectionText(sectionId: SidebarSectionId): string {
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

/**
 * 格式化侧栏 Working Copy 变更计数徽标文本：
 * - 0..999 原样显示，保持小数量精确直观；
 * - 超过 999 折叠为 `999+`，防止 5 位数等大计数在 900px 窄窗挤占 Working Copy 核心导航标签（完整精确数值保留于 title/aria-label/data-change-count）。
 */
export function formatWorkingCopyBadgeCount(count: number): string {
  if (typeof count !== 'number' || !Number.isFinite(count) || count <= 0) {
    return '0';
  }
  const normalized = Math.floor(count);
  return normalized > 999 ? '999+' : String(normalized);
}

/** 为侧边栏节点生成稳定 data-testid */
export function getSidebarNodeTestId(node: SidebarVisibleNode): string {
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

/** 解析禁用节点悬停提示文案 */
export function getSidebarDisabledTitle(
  node: SidebarVisibleNode,
): string | undefined {
  if (!node.disabled) {
    return undefined;
  }
  if (node.plannedWave) {
    return `${node.label}（未接入，计划波次 ${node.plannedWave}）`;
  }
  return `${node.label}（暂不可用）`;
}

/** 将键盘事件解析为外层导航树动作并交由组件回调执行 */
export function applySidebarKeyAction(params: {
  event: KeyboardEvent;
  outerNavigableNodes: readonly SidebarVisibleNode[];
  effectiveFocusedId: string | null;
  platform: KeyboardPlatform;
  onFocusNode: (nodeId: string) => void;
  onExpand: (nodeId: string) => void;
  onCollapse: (nodeId: string) => void;
  onToggle: (nodeId: string) => void;
  onSelect: (node: SidebarVisibleNode) => void;
}): void {
  const { event } = params;
  // 嵌入的 Branches / RefTree 已处理的方向键、Enter 与 Space 事件不再重复冒泡至外层导航树
  if (event.defaultPrevented) {
    return;
  }
  const keyAction = resolveSidebarKeyAction(
    params.outerNavigableNodes,
    params.effectiveFocusedId,
    event,
    params.platform,
  );
  switch (keyAction.type) {
    case 'focus':
      event.preventDefault?.();
      params.onFocusNode(keyAction.nodeId);
      break;
    case 'expand':
      event.preventDefault?.();
      params.onExpand(keyAction.nodeId);
      break;
    case 'collapse':
      event.preventDefault?.();
      params.onCollapse(keyAction.nodeId);
      break;
    case 'toggle':
      event.preventDefault?.();
      event.stopPropagation?.();
      params.onToggle(keyAction.nodeId);
      break;
    case 'select':
      event.preventDefault?.();
      event.stopPropagation?.();
      params.onSelect(keyAction.node);
      break;
    case 'none':
      break;
  }
}
