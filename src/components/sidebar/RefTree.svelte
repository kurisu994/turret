<script module lang="ts">
  // 通用 Git 引用树纯逻辑：按 `/` 多级路径折叠、远端按 remoteName 分组、标签可选路径折叠、状态差值与键盘导航裁决（11C.2 / b02）
  import type {
    RefAheadBehind,
    RefEntry,
    RefKind,
    RefSelectionIntent,
    RefTreeSnapshot,
  } from '$lib/ipc_m11';
  import type {
    KeyboardEventLike,
    SidebarTreeDomRoot,
  } from '$stores/focus.svelte';

  /** 引用树展示模式：本地分支 / 远端分支 / 标签 / 全量分组 */
  export type RefTreeMode = 'local' | 'remote' | 'tags' | 'all';

  /** 引用树分组域标识 */
  export type RefTreeGroupKind = 'local' | 'remote' | 'tag';

  /** 引用树可见节点类别 */
  export type RefTreeNodeKind = 'section' | 'remote_group' | 'folder' | 'ref';

  /** 引用树分区标题映射（用于 mode === 'all' 全量模式） */
  export const REF_TREE_GROUP_TITLES: Readonly<Record<RefTreeGroupKind, string>> = {
    local: 'BRANCHES',
    remote: 'REMOTES',
    tag: 'TAGS',
  };

  /** 引用树文件夹节点（按 `/` 路径层级自动聚合） */
  export interface RefTreeFolderNode {
    kind: 'folder';
    id: string;
    group: RefTreeGroupKind;
    name: string;
    /** 当前组内的相对目录路径（例如 feat 或 feat/ui） */
    path: string;
    remoteName: string | null;
    depth: number;
    refCount: number;
    hasHead: boolean;
    children: RefTreeNode[];
  }

  /** 远端分组节点（按 remoteName 聚合远端分支） */
  export interface RefTreeRemoteGroupNode {
    kind: 'remote_group';
    id: string;
    group: 'remote';
    remoteName: string;
    name: string;
    depth: number;
    refCount: number;
    hasHead: boolean;
    children: RefTreeNode[];
  }

  /** 引用树叶子节点（对应真实 Git 引用条目） */
  export interface RefTreeLeafNode {
    kind: 'ref';
    id: string;
    group: RefTreeGroupKind;
    /** 叶子短名（路径最后一段；不折叠标签路径时为完整 shortName） */
    name: string;
    /** 用于提示与展示的相对引用路径（例如 feat/ui/tree 或 origin/feat/ui/tree） */
    displayPath: string;
    /** 完整 Git 引用名（例如 refs/heads/feat/ui/tree） */
    fullName: string;
    remoteName: string | null;
    depth: number;
    entry: RefEntry;
  }

  /** 引用树静态层级节点联合类型 */
  export type RefTreeNode =
    | RefTreeFolderNode
    | RefTreeRemoteGroupNode
    | RefTreeLeafNode;

  /** 展平后的单个可见引用树节点 */
  export interface RefTreeVisibleNode {
    id: string;
    kind: RefTreeNodeKind;
    group: RefTreeGroupKind;
    label: string;
    /** 用于展示完整路径的显示名（例如 feat/ui/tree 或 origin/main） */
    displayPath: string;
    /** 完整 Git 引用名或节点语义标识 */
    fullName: string;
    /** 悬停 title 提示文本（确保长分支名截断后仍可完整查看） */
    title: string;
    depth: number;
    parentId: string | null;
    expandable: boolean;
    expanded: boolean;
    selectable: boolean;
    refCount?: number;
    hasHead?: boolean;
    remoteName?: string | null;
    entry?: RefEntry;
  }

  /** 引用选择意图回调载荷（严格区分 BrowseHistory 与 Checkout） */
  export interface RefTreeSelectPayload {
    entry: RefEntry;
    node: RefTreeVisibleNode;
    intent: RefSelectionIntent;
    source: 'click' | 'double_click' | 'keyboard';
  }

  /** 引用右键/上下文菜单触发载荷 */
  export interface RefTreeContextMenuPayload {
    entry: RefEntry;
    node: RefTreeVisibleNode;
    clientX: number;
    clientY: number;
  }

  /** 领先/落后/分叉差值展示摘要 */
  export interface RefSyncDeltaView {
    ahead: number;
    behind: number;
    diverged: boolean;
    hasDelta: boolean;
    ariaLabel: string;
  }

  /** 引用树键盘导航裁决结果 */
  export type RefTreeKeyAction =
    | { type: 'focus'; nodeId: string }
    | { type: 'expand'; nodeId: string }
    | { type: 'collapse'; nodeId: string }
    | { type: 'toggle'; nodeId: string }
    | {
        type: 'select';
        node: RefTreeVisibleNode;
        entry: RefEntry;
        intent: RefSelectionIntent;
      }
    | { type: 'context_menu'; node: RefTreeVisibleNode; entry: RefEntry }
    | { type: 'none' };

  /** 构建展平可见引用树节点的输入参数 */
  export interface BuildVisibleRefTreeInput {
    mode?: RefTreeMode;
    snapshot?: RefTreeSnapshot | null;
    entries?: readonly RefEntry[];
    collapsedIds?: ReadonlySet<string> | readonly string[];
    collapseTagPaths?: boolean;
  }

  /** RefTree.svelte 对外公开的 Svelte 5 $props() 接口 */
  export interface RefTreeProps {
    /** 展示模式：local / remote / tags / all（默认 'local'） */
    mode?: RefTreeMode;
    /** 完整仓库引用树快照（提供分支、远端、标签、dirty 与 lastFetchTimestampMs） */
    snapshot?: RefTreeSnapshot | null;
    /** 可选直接传入的引用条目列表（传入时优先于 snapshot 内对应列表） */
    entries?: readonly RefEntry[];
    /** 工作区脏标记覆盖（省略时取 snapshot.dirty） */
    dirty?: boolean;
    /** 上次 Fetch 时间戳毫秒数覆盖（省略时取 snapshot.lastFetchTimestampMs） */
    lastFetchTimestampMs?: number | null;
    /** 当前时间戳覆盖（用于测试确定性相对时间文案） */
    nowMs?: number;
    /** 受控选中引用标识（支持 fullName、shortName 或节点 ID） */
    selectedRef?: string | null;
    /** 非受控模式默认选中引用标识 */
    defaultSelectedRef?: string | null;
    /** 初始折叠节点 ID 列表 */
    initialCollapsedIds?: readonly string[];
    /** 标签是否按 `/` 路径层级折叠（默认 true） */
    collapseTagPaths?: boolean;
    /** 是否展示顶部状态元信息条（上次 Fetch 时间与工作区脏状态；默认按是否存在快照/状态自动显示） */
    showMetaBar?: boolean;
    /** 是否在双击当前 HEAD 分支时抑制 Checkout 回调（默认 false） */
    disableHeadCheckout?: boolean;
    /** 树容器的无障碍标签 */
    ariaLabel?: string;
    /** 空列表提示文案 */
    emptyText?: string;
    /** data-testid 前缀（默认 'ref-tree'） */
    testIdPrefix?: string;
    /** 折叠或展开任意节点回调 */
    onToggleCollapse?: (nodeId: string, collapsed: boolean) => void;
    /** 统一引用选择意图回调（单击/Enter 为 BrowseHistory，双击为 Checkout） */
    onSelect?: (payload: RefTreeSelectPayload) => void;
    /** 仅历史浏览回调（单击或 Enter，intent 恒为 'BrowseHistory'） */
    onBrowseRef?: (payload: RefTreeSelectPayload) => void;
    /** 检出引用回调（双击触发，intent 恒为 'Checkout'） */
    onCheckoutRef?: (payload: RefTreeSelectPayload) => void;
    /** 右键菜单或键盘菜单键回调（仅引用叶子节点触发） */
    onContextMenu?: (payload: RefTreeContextMenuPayload) => void;
  }

  interface InternalFolderBuilder {
    folders: Map<string, InternalFolderBuilder>;
    leaves: Map<string, { entry: RefEntry; relativeSegments: string[]; displayPath: string }>;
    path: string;
    name: string;
  }

  /** 确定性名称比较：优先不区分大小写字典序，再按原字符串稳定决胜 */
  function compareRefNames(a: string, b: string): number {
    const lowerA = a.toLowerCase();
    const lowerB = b.toLowerCase();
    if (lowerA < lowerB) {
      return -1;
    }
    if (lowerA > lowerB) {
      return 1;
    }
    if (a < b) {
      return -1;
    }
    if (a > b) {
      return 1;
    }
    return 0;
  }

  /** 将 RefKind 映射为内部引用分组类型 */
  export function mapRefKindToGroup(kind: RefKind): RefTreeGroupKind {
    if (kind === 'RemoteBranch') {
      return 'remote';
    }
    if (kind === 'Tag') {
      return 'tag';
    }
    return 'local';
  }

  /** 规范化引用叶子节点 ID（优先采用全局唯一的 fullName） */
  export function resolveRefLeafNodeId(entry: RefEntry): string {
    const full = entry.fullName.trim();
    if (full.length > 0) {
      return full;
    }
    return `${entry.kind}:${entry.shortName.trim()}`;
  }

  /** 解析本地分支或标签用于展示与路径拆分的规范路径 */
  function resolveNormalizedLocalOrTagPath(entry: RefEntry): string {
    const shortName = entry.shortName.trim();
    if (shortName.length > 0) {
      return shortName;
    }
    const full = entry.fullName.trim();
    if (full.startsWith('refs/heads/')) {
      return full.slice('refs/heads/'.length);
    }
    if (full.startsWith('refs/tags/')) {
      return full.slice('refs/tags/'.length);
    }
    return full;
  }

  /** 解析远端分支所属远端名称与远端内相对路径（自动剥除 refs/remotes/<remote>/ 或 <remote>/ 前缀） */
  export function resolveRemoteBranchParts(entry: RefEntry): {
    remoteName: string;
    relativePath: string;
    displayPath: string;
  } | null {
    let rawPath = entry.shortName.trim();
    if (rawPath.length === 0) {
      const full = entry.fullName.trim();
      rawPath = full.startsWith('refs/remotes/')
        ? full.slice('refs/remotes/'.length)
        : full;
    } else if (rawPath.startsWith('refs/remotes/')) {
      rawPath = rawPath.slice('refs/remotes/'.length);
    }

    const explicitRemote = entry.remoteName?.trim() ?? '';
    let remoteName = explicitRemote;
    let relativeRaw = rawPath;

    if (remoteName.length > 0) {
      const prefix = `${remoteName}/`;
      if (relativeRaw.startsWith(prefix)) {
        relativeRaw = relativeRaw.slice(prefix.length);
      }
    } else {
      const slashIdx = relativeRaw.indexOf('/');
      if (slashIdx > 0) {
        remoteName = relativeRaw.slice(0, slashIdx).trim();
        relativeRaw = relativeRaw.slice(slashIdx + 1);
      } else {
        remoteName = 'origin';
      }
    }

    const segments = relativeRaw
      .split('/')
      .map((seg) => seg.trim())
      .filter((seg) => seg.length > 0);
    if (remoteName.length === 0 || segments.length === 0) {
      return null;
    }

    const relativePath = segments.join('/');
    return {
      remoteName,
      relativePath,
      displayPath: `${remoteName}/${relativePath}`,
    };
  }

  /** 按 `/` 路径层级构建文件夹与叶子混合树（同层叶子在前、文件夹在后） */
  function buildSlashHierarchyNodes(
    items: readonly {
      entry: RefEntry;
      relativePath: string;
      displayPath: string;
      remoteName: string | null;
    }[],
    options: {
      group: RefTreeGroupKind;
      remoteName: string | null;
      baseDepth: number;
      collapsePaths: boolean;
    },
  ): { nodes: RefTreeNode[]; count: number; hasHead: boolean } {
    if (!options.collapsePaths) {
      const deduped = new Map<
        string,
        { entry: RefEntry; displayPath: string; remoteName: string | null }
      >();
      for (const item of items) {
        const nodeId = resolveRefLeafNodeId(item.entry);
        if (!deduped.has(nodeId)) {
          deduped.set(nodeId, {
            entry: item.entry,
            displayPath: item.displayPath,
            remoteName: item.remoteName,
          });
        }
      }
      const sorted = [...deduped.entries()].sort((left, right) =>
        compareRefNames(left[1].displayPath, right[1].displayPath),
      );
      let hasHead = false;
      const leaves: RefTreeLeafNode[] = sorted.map(([nodeId, item]) => {
        if (item.entry.isHead) {
          hasHead = true;
        }
        return {
          kind: 'ref',
          id: nodeId,
          group: options.group,
          name: item.displayPath,
          displayPath: item.displayPath,
          fullName: item.entry.fullName,
          remoteName: item.remoteName,
          depth: options.baseDepth,
          entry: item.entry,
        };
      });
      return { nodes: leaves, count: leaves.length, hasHead };
    }

    const root: InternalFolderBuilder = {
      folders: new Map(),
      leaves: new Map(),
      path: '',
      name: '',
    };

    for (const item of items) {
      const segments = item.relativePath
        .split('/')
        .map((seg) => seg.trim())
        .filter((seg) => seg.length > 0);
      if (segments.length === 0) {
        continue;
      }
      let current = root;
      for (let i = 0; i < segments.length - 1; i += 1) {
        const seg = segments[i];
        const nextPath = current.path.length > 0 ? `${current.path}/${seg}` : seg;
        let folder = current.folders.get(seg);
        if (!folder) {
          folder = {
            folders: new Map(),
            leaves: new Map(),
            path: nextPath,
            name: seg,
          };
          current.folders.set(seg, folder);
        }
        current = folder;
      }

      const leafId = resolveRefLeafNodeId(item.entry);
      if (!current.leaves.has(leafId)) {
        current.leaves.set(leafId, {
          entry: item.entry,
          relativeSegments: segments,
          displayPath: item.displayPath,
        });
      }
    }

    const folderIdPrefix =
      options.group === 'remote' && options.remoteName !== null
        ? `folder:remote:${options.remoteName}:`
        : `folder:${options.group}:`;

    function finalize(
      builder: InternalFolderBuilder,
      depth: number,
    ): { nodes: RefTreeNode[]; count: number; hasHead: boolean } {
      const leafNodes: RefTreeLeafNode[] = [...builder.leaves.entries()]
        .sort((left, right) => {
          const leftLabel =
            left[1].relativeSegments.at(-1) ?? left[1].displayPath;
          const rightLabel =
            right[1].relativeSegments.at(-1) ?? right[1].displayPath;
          return compareRefNames(leftLabel, rightLabel);
        })
        .map(([leafId, leaf]) => ({
          kind: 'ref',
          id: leafId,
          group: options.group,
          name: leaf.relativeSegments.at(-1) ?? leaf.displayPath,
          displayPath: leaf.displayPath,
          fullName: leaf.entry.fullName,
          remoteName: options.remoteName,
          depth,
          entry: leaf.entry,
        }));

      let hasHead = leafNodes.some((node) => node.entry.isHead);
      let totalCount = leafNodes.length;

      const sortedFolders = [...builder.folders.values()].sort((left, right) =>
        compareRefNames(left.name, right.name),
      );
      const folderNodes: RefTreeFolderNode[] = [];

      for (const folder of sortedFolders) {
        const sub = finalize(folder, depth + 1);
        totalCount += sub.count;
        if (sub.hasHead) {
          hasHead = true;
        }
        folderNodes.push({
          kind: 'folder',
          id: `${folderIdPrefix}${folder.path}`,
          group: options.group,
          name: folder.name,
          path: folder.path,
          remoteName: options.remoteName,
          depth,
          refCount: sub.count,
          hasHead: sub.hasHead,
          children: sub.nodes,
        });
      }

      return {
        nodes: [...leafNodes, ...folderNodes],
        count: totalCount,
        hasHead,
      };
    }

    return finalize(root, options.baseDepth);
  }

  /** 构建本地分支层级树（按 `/` 自动折叠多级目录） */
  export function buildLocalBranchRefTree(
    entries: readonly RefEntry[],
    baseDepth = 0,
  ): RefTreeNode[] {
    const normalized = entries
      .map((entry) => {
        const relPath = resolveNormalizedLocalOrTagPath(entry);
        if (relPath.length === 0) {
          return null;
        }
        return {
          entry,
          relativePath: relPath,
          displayPath: relPath,
          remoteName: null,
        };
      })
      .filter(
        (
          item,
        ): item is {
          entry: RefEntry;
          relativePath: string;
          displayPath: string;
          remoteName: null;
        } => item !== null,
      );

    return buildSlashHierarchyNodes(normalized, {
      group: 'local',
      remoteName: null,
      baseDepth,
      collapsePaths: true,
    }).nodes;
  }

  /** 构建远端分支层级树（先按 remoteName 分组，再在每个远端下按 `/` 折叠多级目录） */
  export function buildRemoteBranchRefTree(
    entries: readonly RefEntry[],
    baseDepth = 0,
  ): RefTreeRemoteGroupNode[] {
    const byRemote = new Map<
      string,
      {
        entry: RefEntry;
        relativePath: string;
        displayPath: string;
        remoteName: string;
      }[]
    >();

    for (const entry of entries) {
      const parts = resolveRemoteBranchParts(entry);
      if (!parts) {
        continue;
      }
      const list = byRemote.get(parts.remoteName) ?? [];
      list.push({
        entry,
        relativePath: parts.relativePath,
        displayPath: parts.displayPath,
        remoteName: parts.remoteName,
      });
      byRemote.set(parts.remoteName, list);
    }

    const sortedRemoteNames = [...byRemote.keys()].sort(compareRefNames);
    return sortedRemoteNames.map((remoteName) => {
      const remoteEntries = byRemote.get(remoteName) ?? [];
      const built = buildSlashHierarchyNodes(remoteEntries, {
        group: 'remote',
        remoteName,
        baseDepth: baseDepth + 1,
        collapsePaths: true,
      });
      return {
        kind: 'remote_group',
        id: `remote:${remoteName}`,
        group: 'remote',
        remoteName,
        name: remoteName,
        depth: baseDepth,
        refCount: built.count,
        hasHead: built.hasHead,
        children: built.nodes,
      };
    });
  }

  /** 构建标签树（支持通过 collapsePaths 控制是否按 `/` 折叠路径） */
  export function buildTagRefTree(
    entries: readonly RefEntry[],
    options?: { collapsePaths?: boolean; baseDepth?: number },
  ): RefTreeNode[] {
    const collapsePaths = options?.collapsePaths ?? true;
    const baseDepth = options?.baseDepth ?? 0;
    const normalized = entries
      .map((entry) => {
        const relPath = resolveNormalizedLocalOrTagPath(entry);
        if (relPath.length === 0) {
          return null;
        }
        return {
          entry,
          relativePath: relPath,
          displayPath: relPath,
          remoteName: null,
        };
      })
      .filter(
        (
          item,
        ): item is {
          entry: RefEntry;
          relativePath: string;
          displayPath: string;
          remoteName: null;
        } => item !== null,
      );

    return buildSlashHierarchyNodes(normalized, {
      group: 'tag',
      remoteName: null,
      baseDepth,
      collapsePaths,
    }).nodes;
  }

  /** 按模式与折叠状态展平全部可见引用树节点 */
  export function flattenVisibleRefTreeNodes(
    input: BuildVisibleRefTreeInput,
  ): RefTreeVisibleNode[] {
    const mode: RefTreeMode = input.mode ?? 'local';
    const collapsed = new Set<string>(input.collapsedIds ?? []);
    const collapseTagPaths = input.collapseTagPaths ?? true;
    const visible: RefTreeVisibleNode[] = [];
    const seenIds = new Set<string>();

    const pushUnique = (node: RefTreeVisibleNode): void => {
      if (seenIds.has(node.id)) {
        return;
      }
      seenIds.add(node.id);
      visible.push(node);
    };

    const appendNodes = (
      nodes: readonly RefTreeNode[],
      parentId: string | null,
    ): void => {
      for (const node of nodes) {
        if (node.kind === 'remote_group') {
          const expanded = !collapsed.has(node.id);
          pushUnique({
            id: node.id,
            kind: 'remote_group',
            group: 'remote',
            label: node.name,
            displayPath: node.remoteName,
            fullName: node.remoteName,
            title: `远端仓库 ${node.remoteName}（${node.refCount} 个分支）`,
            depth: node.depth,
            parentId,
            expandable: node.children.length > 0,
            expanded,
            selectable: false,
            refCount: node.refCount,
            hasHead: node.hasHead,
            remoteName: node.remoteName,
          });
          if (expanded && node.children.length > 0) {
            appendNodes(node.children, node.id);
          }
        } else if (node.kind === 'folder') {
          const expanded = !collapsed.has(node.id);
          const fullFolderDisplay =
            node.remoteName !== null ? `${node.remoteName}/${node.path}` : node.path;
          pushUnique({
            id: node.id,
            kind: 'folder',
            group: node.group,
            label: node.name,
            displayPath: fullFolderDisplay,
            fullName: fullFolderDisplay,
            title: fullFolderDisplay,
            depth: node.depth,
            parentId,
            expandable: node.children.length > 0,
            expanded,
            selectable: false,
            refCount: node.refCount,
            hasHead: node.hasHead,
            remoteName: node.remoteName,
          });
          if (expanded && node.children.length > 0) {
            appendNodes(node.children, node.id);
          }
        } else {
          const titleParts = [node.displayPath];
          if (node.entry.isHead) {
            titleParts.push('当前 HEAD');
          }
          if (node.entry.upstreamFullName) {
            titleParts.push(`上游: ${node.entry.upstreamFullName}`);
          }
          pushUnique({
            id: node.id,
            kind: 'ref',
            group: node.group,
            label: node.name,
            displayPath: node.displayPath,
            fullName: node.fullName,
            title: titleParts.join(' · '),
            depth: node.depth,
            parentId,
            expandable: false,
            expanded: false,
            selectable: true,
            hasHead: node.entry.isHead,
            remoteName: node.remoteName,
            entry: node.entry,
          });
        }
      }
    };

    if (mode === 'all') {
      const allEntries = input.entries;
      const localEntries = allEntries
        ? allEntries.filter((entry) => entry.kind === 'LocalBranch')
        : (input.snapshot?.localBranches ?? []);
      const remoteEntries = allEntries
        ? allEntries.filter((entry) => entry.kind === 'RemoteBranch')
        : (input.snapshot?.remoteBranches ?? []);
      const tagEntries = allEntries
        ? allEntries.filter((entry) => entry.kind === 'Tag')
        : (input.snapshot?.tags ?? []);

      const groups: {
        group: RefTreeGroupKind;
        nodes: RefTreeNode[];
        count: number;
      }[] = [
        {
          group: 'local',
          nodes: buildLocalBranchRefTree(localEntries, 1),
          count: localEntries.length,
        },
        {
          group: 'remote',
          nodes: buildRemoteBranchRefTree(remoteEntries, 1),
          count: remoteEntries.length,
        },
        {
          group: 'tag',
          nodes: buildTagRefTree(tagEntries, {
            collapsePaths: collapseTagPaths,
            baseDepth: 1,
          }),
          count: tagEntries.length,
        },
      ];

      for (const item of groups) {
        // 标签分组沿用既有折叠 ID 约定 section:tags（与 focus store / 10B.3 一致）
        const sectionId = item.group === 'tag' ? 'section:tags' : `section:${item.group}`;
        const expanded = !collapsed.has(sectionId);
        pushUnique({
          id: sectionId,
          kind: 'section',
          group: item.group,
          label: REF_TREE_GROUP_TITLES[item.group],
          displayPath: REF_TREE_GROUP_TITLES[item.group],
          fullName: REF_TREE_GROUP_TITLES[item.group],
          title: REF_TREE_GROUP_TITLES[item.group],
          depth: 0,
          parentId: null,
          expandable: true,
          expanded,
          selectable: false,
          refCount: item.count,
        });
        if (expanded) {
          appendNodes(item.nodes, sectionId);
        }
      }
      return visible;
    }

    if (mode === 'local') {
      const localEntries = input.entries ?? input.snapshot?.localBranches ?? [];
      appendNodes(buildLocalBranchRefTree(localEntries, 0), null);
      return visible;
    }

    if (mode === 'remote') {
      const remoteEntries = input.entries ?? input.snapshot?.remoteBranches ?? [];
      appendNodes(buildRemoteBranchRefTree(remoteEntries, 0), null);
      return visible;
    }

    const tagEntries = input.entries ?? input.snapshot?.tags ?? [];
    appendNodes(
      buildTagRefTree(tagEntries, {
        collapsePaths: collapseTagPaths,
        baseDepth: 0,
      }),
      null,
    );
    return visible;
  }

  /** 解析当前选中引用标识对应的可见节点 ID（同时支持 fullName、shortName 与节点 ID 匹配） */
  export function resolveEffectiveRefTreeSelectedId(params: {
    controlledSelectedRef: string | null | undefined;
    uncontrolledSelectedRef: string | null;
    visibleNodes: readonly RefTreeVisibleNode[];
  }): string | null {
    const candidate =
      params.controlledSelectedRef !== undefined
        ? params.controlledSelectedRef
        : params.uncontrolledSelectedRef;
    if (candidate === null) {
      return null;
    }
    const trimmed = candidate.trim();
    if (trimmed.length === 0) {
      return null;
    }

    const exact = params.visibleNodes.find(
      (node) =>
        node.selectable &&
        (node.id === trimmed || node.fullName === trimmed),
    );
    if (exact) {
      return exact.id;
    }

    const byShortName = params.visibleNodes.find(
      (node) =>
        node.selectable &&
        (node.displayPath === trimmed || node.entry?.shortName === trimmed),
    );
    return byShortName?.id ?? null;
  }

  /** 计算单个引用条目的领先/落后/分叉差值展示摘要 */
  export function formatRefAheadBehind(
    aheadBehind: RefAheadBehind | null | undefined,
  ): RefSyncDeltaView {
    if (aheadBehind === null || aheadBehind === undefined) {
      return {
        ahead: 0,
        behind: 0,
        diverged: false,
        hasDelta: false,
        ariaLabel: '与上游已同步',
      };
    }
    const ahead = Math.max(0, Math.floor(aheadBehind.ahead));
    const behind = Math.max(0, Math.floor(aheadBehind.behind));
    const diverged = aheadBehind.diverged || (ahead > 0 && behind > 0);
    const hasDelta = ahead > 0 || behind > 0 || diverged;

    const parts: string[] = [];
    if (diverged) {
      parts.push('与上游已分叉');
    }
    if (ahead > 0) {
      parts.push(`领先 ${ahead} 个提交`);
    }
    if (behind > 0) {
      parts.push(`落后 ${behind} 个提交`);
    }
    return {
      ahead,
      behind,
      diverged,
      hasDelta,
      ariaLabel: parts.length > 0 ? parts.join('，') : '与上游已同步',
    };
  }

  /** 将上次 Fetch 毫秒时间戳格式化为直观的中文相对时间文案 */
  export function formatRefTreeLastFetchTime(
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

  /** 裁决引用树完整键盘导航动作（ArrowUp/Down/Left/Right、Home/End、Enter 与上下文菜单键，严禁劫持 Cmd/Ctrl 组合键） */
  export function resolveRefTreeKeyAction(
    nodes: readonly RefTreeVisibleNode[],
    focusedId: string | null,
    event: KeyboardEventLike,
  ): RefTreeKeyAction {
    if (event.defaultPrevented === true || nodes.length === 0) {
      return { type: 'none' };
    }

    // 绝不拦截 Cmd / Ctrl / Alt 快捷键（例如 Cmd/Ctrl+C）
    if (event.metaKey || event.ctrlKey || event.altKey) {
      return { type: 'none' };
    }

    const currentIndex =
      focusedId === null ? -1 : nodes.findIndex((node) => node.id === focusedId);
    const currentNode = currentIndex >= 0 ? nodes[currentIndex] : null;

    if (event.key === 'ArrowDown') {
      const nextIndex =
        currentIndex < 0 ? 0 : Math.min(nodes.length - 1, currentIndex + 1);
      return { type: 'focus', nodeId: nodes[nextIndex].id };
    }

    if (event.key === 'ArrowUp') {
      const prevIndex =
        currentIndex < 0
          ? nodes.length - 1
          : Math.max(0, currentIndex - 1);
      return { type: 'focus', nodeId: nodes[prevIndex].id };
    }

    if (event.key === 'Home') {
      return { type: 'focus', nodeId: nodes[0].id };
    }

    if (event.key === 'End') {
      return { type: 'focus', nodeId: nodes[nodes.length - 1].id };
    }

    if (currentNode === null) {
      return { type: 'none' };
    }

    if (event.key === 'ArrowRight') {
      if (currentNode.expandable && !currentNode.expanded) {
        return { type: 'expand', nodeId: currentNode.id };
      }
      if (currentNode.expandable && currentNode.expanded) {
        const firstChild = nodes[currentIndex + 1];
        if (firstChild && firstChild.parentId === currentNode.id) {
          return { type: 'focus', nodeId: firstChild.id };
        }
      }
      return { type: 'none' };
    }

    if (event.key === 'ArrowLeft') {
      if (currentNode.expandable && currentNode.expanded) {
        return { type: 'collapse', nodeId: currentNode.id };
      }
      if (currentNode.parentId !== null) {
        const parentNode = nodes.find((node) => node.id === currentNode.parentId);
        if (parentNode) {
          return { type: 'focus', nodeId: parentNode.id };
        }
      }
      return { type: 'none' };
    }

    if (event.key === 'Enter') {
      if (currentNode.kind === 'ref' && currentNode.entry) {
        return {
          type: 'select',
          node: currentNode,
          entry: currentNode.entry,
          intent: 'BrowseHistory',
        };
      }
      if (currentNode.expandable) {
        return { type: 'toggle', nodeId: currentNode.id };
      }
      return { type: 'none' };
    }

    if (
      (event.key === 'ContextMenu' ||
        ((event.key === 'F10' || event.code === 'F10') && event.shiftKey === true)) &&
      currentNode.kind === 'ref' &&
      currentNode.entry
    ) {
      return {
        type: 'context_menu',
        node: currentNode,
        entry: currentNode.entry,
      };
    }

    return { type: 'none' };
  }

  /** 解析引用树内指定节点的上下文菜单锚点坐标（优先使用 DOM getBoundingClientRect() 节点附近位置，不可用时兜底 0, 0） */
  export function resolveRefTreeNodeContextMenuAnchor(
    root: SidebarTreeDomRoot | null,
    nodeId: string | null,
    fallbackTarget?: unknown,
  ): { clientX: number; clientY: number } {
    let target: unknown = null;
    if (root && nodeId !== null && nodeId.length > 0) {
      const escaped = nodeId.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
      target = root.querySelector(`[data-node-id="${escaped}"]`);
    }
    if (
      (target === null || target === undefined || typeof target !== 'object') &&
      fallbackTarget !== null &&
      fallbackTarget !== undefined &&
      typeof fallbackTarget === 'object'
    ) {
      target = fallbackTarget;
    }
    if (target === null || target === undefined || typeof target !== 'object') {
      return { clientX: 0, clientY: 0 };
    }
    const getRect: unknown = Reflect.get(target, 'getBoundingClientRect');
    if (typeof getRect !== 'function') {
      return { clientX: 0, clientY: 0 };
    }
    try {
      const rect: unknown = (getRect as () => unknown).call(target);
      if (rect === null || rect === undefined || typeof rect !== 'object') {
        return { clientX: 0, clientY: 0 };
      }
      const left: unknown = Reflect.get(rect, 'left');
      const top: unknown = Reflect.get(rect, 'top');
      const right: unknown = Reflect.get(rect, 'right');
      const bottom: unknown = Reflect.get(rect, 'bottom');
      const width: unknown = Reflect.get(rect, 'width');
      const height: unknown = Reflect.get(rect, 'height');
      if (
        typeof left !== 'number' ||
        typeof top !== 'number' ||
        !Number.isFinite(left) ||
        !Number.isFinite(top)
      ) {
        return { clientX: 0, clientY: 0 };
      }
      const resolvedWidth =
        typeof width === 'number' && Number.isFinite(width) && width >= 0
          ? width
          : typeof right === 'number' && Number.isFinite(right)
            ? Math.max(0, right - left)
            : 0;
      const resolvedHeight =
        typeof height === 'number' && Number.isFinite(height) && height >= 0
          ? height
          : typeof bottom === 'number' && Number.isFinite(bottom)
            ? Math.max(0, bottom - top)
            : 0;
      // 未完成几何布局（原点且宽高为 0）时安全兜底 (0, 0)
      if (left === 0 && top === 0 && resolvedWidth === 0 && resolvedHeight === 0) {
        return { clientX: 0, clientY: 0 };
      }
      const rawX =
        resolvedWidth > 0 ? left + Math.min(resolvedWidth * 0.5, 48) : left;
      const rawY =
        resolvedHeight > 0
          ? typeof bottom === 'number' && Number.isFinite(bottom)
            ? bottom
            : top + resolvedHeight
          : top;
      return {
        clientX: Math.max(0, Math.round(rawX)),
        clientY: Math.max(0, Math.round(rawY)),
      };
    } catch {
      return { clientX: 0, clientY: 0 };
    }
  }

  /** 将真实 DOM 焦点移动到引用树内指定 data-node-id 节点 */
  export function focusRefTreeNode(
    root: SidebarTreeDomRoot | null,
    nodeId: string | null,
  ): boolean {
    if (!root || nodeId === null || nodeId.length === 0) {
      return false;
    }
    const escaped = nodeId.replace(/\\/g, '\\\\').replace(/"/g, '\\"');
    const target = root.querySelector(`[data-node-id="${escaped}"]`);
    if (
      target !== null &&
      typeof target === 'object' &&
      typeof Reflect.get(target, 'focus') === 'function'
    ) {
      (Reflect.get(target, 'focus') as () => void).call(target);
      return true;
    }
    return false;
  }

  /** 为引用树节点生成稳定、语义化的 data-testid */
  export function getRefTreeNodeTestId(
    node: RefTreeVisibleNode,
    prefix = 'ref-tree',
  ): string {
    if (node.kind === 'section') {
      return `${prefix}-section-${node.group}`;
    }
    if (node.kind === 'remote_group') {
      return `${prefix}-remote-${node.remoteName ?? node.label}`;
    }
    if (node.kind === 'folder') {
      if (node.group === 'remote') {
        return `${prefix}-remote-folder-${node.displayPath}`;
      }
      if (node.group === 'tag') {
        return `${prefix}-tag-folder-${node.displayPath}`;
      }
      return `${prefix}-folder-${node.displayPath}`;
    }
    if (node.group === 'remote') {
      return `${prefix}-remote-branch-${node.displayPath}`;
    }
    if (node.group === 'tag') {
      return `${prefix}-tag-${node.displayPath}`;
    }
    return `${prefix}-branch-${node.displayPath}`;
  }
</script>

<script lang="ts">
  // 通用 Git 引用树组件：消费 src/app.css Token，提供 `/` 路径折叠、HEAD/差值/分叉/脏状态/Fetch 时间展示与完整键盘导航
  let {
    mode = 'local',
    snapshot = null,
    entries = undefined,
    dirty = undefined,
    lastFetchTimestampMs = undefined,
    nowMs = undefined,
    selectedRef = undefined,
    defaultSelectedRef = null,
    initialCollapsedIds = [],
    collapseTagPaths = true,
    showMetaBar = undefined,
    disableHeadCheckout = false,
    ariaLabel = 'Git 引用导航树',
    emptyText = undefined,
    testIdPrefix = 'ref-tree',
    onToggleCollapse = undefined,
    onSelect = undefined,
    onBrowseRef = undefined,
    onCheckoutRef = undefined,
    onContextMenu = undefined,
  }: RefTreeProps = $props();

  let internalSelectedRef = $state<string | null | undefined>(undefined);
  let userFocusedId = $state<string | null>(null);
  let toggledCollapseMap = $state<Record<string, boolean>>({});
  let treeElement = $state<HTMLDivElement | null>(null);

  const isControlled = $derived<boolean>(selectedRef !== undefined);
  const uncontrolledSelectedRef = $derived<string | null>(
    internalSelectedRef !== undefined ? internalSelectedRef : defaultSelectedRef,
  );

  const effectiveDirty = $derived<boolean>(
    dirty !== undefined ? dirty : (snapshot?.dirty ?? false),
  );

  const effectiveLastFetchMs = $derived<number | null>(
    lastFetchTimestampMs !== undefined
      ? lastFetchTimestampMs
      : (snapshot?.lastFetchTimestampMs ?? null),
  );

  const shouldShowMetaBar = $derived<boolean>(
    showMetaBar !== undefined
      ? showMetaBar
      : snapshot !== null ||
          dirty !== undefined ||
          lastFetchTimestampMs !== undefined,
  );

  const lastFetchText = $derived<string>(
    formatRefTreeLastFetchTime(effectiveLastFetchMs, nowMs),
  );

  const lastFetchFullTitle = $derived.by<string>(() => {
    if (
      effectiveLastFetchMs === null ||
      !Number.isFinite(effectiveLastFetchMs) ||
      effectiveLastFetchMs <= 0
    ) {
      return '尚未执行远程 Fetch';
    }
    return `上次 Fetch 时间：${new Date(effectiveLastFetchMs).toISOString()}`;
  });

  const resolvedEmptyText = $derived.by<string>(() => {
    if (emptyText !== undefined) {
      return emptyText;
    }
    if (mode === 'remote') {
      return 'No remote branches';
    }
    if (mode === 'tags') {
      return 'No tags';
    }
    if (mode === 'all') {
      return 'No refs';
    }
    return 'No local branches';
  });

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

  const visibleNodes = $derived<RefTreeVisibleNode[]>(
    flattenVisibleRefTreeNodes({
      mode,
      snapshot,
      entries,
      collapsedIds: collapsedSet,
      collapseTagPaths,
    }),
  );

  const activeSelectedId = $derived<string | null>(
    resolveEffectiveRefTreeSelectedId({
      controlledSelectedRef: selectedRef,
      uncontrolledSelectedRef,
      visibleNodes,
    }),
  );

  const effectiveFocusedId = $derived.by<string | null>(() => {
    if (
      userFocusedId !== null &&
      visibleNodes.some((node) => node.id === userFocusedId)
    ) {
      return userFocusedId;
    }
    if (
      activeSelectedId !== null &&
      visibleNodes.some((node) => node.id === activeSelectedId)
    ) {
      return activeSelectedId;
    }
    return visibleNodes[0]?.id ?? null;
  });

  // 外部受控 selectedRef 变更时同步游标聚焦，避免旧游标停留在历史位置
  let lastExternalSelectedRef: string | null | undefined = undefined;
  $effect(() => {
    const nextExternal = selectedRef;
    if (nextExternal !== lastExternalSelectedRef) {
      lastExternalSelectedRef = nextExternal;
      if (nextExternal !== undefined) {
        userFocusedId = null;
      }
    }
  });

  function setNodeCollapsed(nodeId: string, collapsed: boolean): void {
    toggledCollapseMap = {
      ...toggledCollapseMap,
      [nodeId]: collapsed,
    };
    onToggleCollapse?.(nodeId, collapsed);
  }

  function toggleNodeCollapse(nodeId: string): void {
    setNodeCollapsed(nodeId, !collapsedSet.has(nodeId));
  }

  function focusNode(nodeId: string): void {
    userFocusedId = nodeId;
    focusRefTreeNode(treeElement, nodeId);
  }

  function handleTreeContainerFocus(event: FocusEvent): void {
    if (event.target === event.currentTarget && effectiveFocusedId !== null) {
      focusNode(effectiveFocusedId);
    }
  }

  function emitBrowseSelection(
    node: RefTreeVisibleNode,
    source: 'click' | 'keyboard',
  ): void {
    if (!node.entry) {
      return;
    }
    userFocusedId = node.id;
    if (!isControlled) {
      internalSelectedRef = node.id;
    }
    const payload: RefTreeSelectPayload = {
      entry: node.entry,
      node,
      intent: 'BrowseHistory',
      source,
    };
    onBrowseRef?.(payload);
    onSelect?.(payload);
  }

  function handleNodeClick(node: RefTreeVisibleNode): void {
    userFocusedId = node.id;
    if (node.expandable) {
      toggleNodeCollapse(node.id);
      return;
    }
    if (node.kind === 'ref' && node.entry) {
      // 单击引用严格仅触发 BrowseHistory 意图，绝不隐式检出或修改 HEAD
      emitBrowseSelection(node, 'click');
    }
  }

  function handleNodeDoubleClick(node: RefTreeVisibleNode): void {
    if (node.kind !== 'ref' || !node.entry) {
      return;
    }
    userFocusedId = node.id;
    if (disableHeadCheckout && node.entry.isHead) {
      return;
    }
    const payload: RefTreeSelectPayload = {
      entry: node.entry,
      node,
      intent: 'Checkout',
      source: 'double_click',
    };
    onCheckoutRef?.(payload);
    onSelect?.(payload);
  }

  function handleNodeContextMenu(
    node: RefTreeVisibleNode,
    event: MouseEvent,
  ): void {
    if (node.kind !== 'ref' || !node.entry || !onContextMenu) {
      return;
    }
    event.preventDefault?.();
    userFocusedId = node.id;
    onContextMenu({
      entry: node.entry,
      node,
      clientX:
        typeof event.clientX === 'number' && Number.isFinite(event.clientX)
          ? event.clientX
          : 0,
      clientY:
        typeof event.clientY === 'number' && Number.isFinite(event.clientY)
          ? event.clientY
          : 0,
    });
  }

  function executeTreeKeyDown(
    focusedNodeId: string | null,
    event: KeyboardEvent,
    fallbackTarget?: unknown,
  ): void {
    const action = resolveRefTreeKeyAction(
      visibleNodes,
      focusedNodeId,
      event,
    );
    switch (action.type) {
      case 'focus':
        event.preventDefault?.();
        event.stopPropagation?.();
        focusNode(action.nodeId);
        break;
      case 'expand':
        event.preventDefault?.();
        event.stopPropagation?.();
        userFocusedId = action.nodeId;
        setNodeCollapsed(action.nodeId, false);
        break;
      case 'collapse':
        event.preventDefault?.();
        event.stopPropagation?.();
        userFocusedId = action.nodeId;
        setNodeCollapsed(action.nodeId, true);
        break;
      case 'toggle':
        event.preventDefault?.();
        event.stopPropagation?.();
        userFocusedId = action.nodeId;
        toggleNodeCollapse(action.nodeId);
        break;
      case 'select':
        event.preventDefault?.();
        event.stopPropagation?.();
        emitBrowseSelection(action.node, 'keyboard');
        break;
      case 'context_menu':
        if (onContextMenu) {
          event.preventDefault?.();
          event.stopPropagation?.();
          userFocusedId = action.node.id;
          const anchor = resolveRefTreeNodeContextMenuAnchor(
            treeElement,
            action.node.id,
            fallbackTarget,
          );
          onContextMenu({
            entry: action.entry,
            node: action.node,
            clientX: anchor.clientX,
            clientY: anchor.clientY,
          });
        }
        break;
      case 'none':
        break;
    }
  }

  function handleTreeKeyDown(event: KeyboardEvent): void {
    executeTreeKeyDown(effectiveFocusedId, event);
  }

  function handleNodeKeyDown(
    node: RefTreeVisibleNode,
    event: KeyboardEvent,
  ): void {
    executeTreeKeyDown(node.id, event, event.currentTarget);
  }
</script>

<div
  class="ref-tree-root"
  data-testid={testIdPrefix}
  data-mode={mode}
  data-dirty={effectiveDirty ? 'true' : 'false'}
>
  {#if shouldShowMetaBar}
    <div
      class="ref-tree-meta"
      data-testid={`${testIdPrefix}-meta`}
    >
      <span
        class="ref-tree-last-fetch"
        data-testid={`${testIdPrefix}-last-fetch`}
        title={lastFetchFullTitle}
      >
        {lastFetchText}
      </span>

      {#if effectiveDirty}
        <span
          class="ref-tree-dirty-pill"
          data-testid={`${testIdPrefix}-status-dirty`}
          title="工作区存在未提交改动"
        >
          Dirty
        </span>
      {/if}
    </div>
  {/if}

  <div
    {@attach (node) => { treeElement = node; return () => { treeElement = null; }; }}
    class="ref-tree-list"
    role="tree"
    tabindex={-1}
    aria-label={ariaLabel}
    data-testid={`${testIdPrefix}-tree`}
    onfocus={handleTreeContainerFocus}
    onkeydown={handleTreeKeyDown}
  >
    {#if visibleNodes.length > 0}
      {#each visibleNodes as node (node.id)}
        {@const delta = node.entry ? formatRefAheadBehind(node.entry.aheadBehind) : null}
        {@const isSelected = node.selectable && activeSelectedId === node.id}
        <button
          type="button"
          class={[
            'ref-row',
            isSelected && 'ref-row-selected',
            node.kind === 'section' && 'ref-row-section',
            node.kind === 'remote_group' && 'ref-row-remote-group',
            node.kind === 'folder' && 'ref-row-folder',
            node.entry?.isHead && 'ref-row-head',
          ]}
          style={`--tree-depth: ${node.depth}`}
          role="treeitem"
          aria-level={node.depth + 1}
          aria-selected={isSelected}
          aria-expanded={node.expandable ? node.expanded : undefined}
          data-node-id={node.id}
          data-node-kind={node.kind}
          data-ref-group={node.group}
          data-full-name={node.fullName}
          data-short-name={node.entry?.shortName}
          data-depth={node.depth}
          data-head={node.entry?.isHead ? 'true' : undefined}
          data-contains-head={node.kind !== 'ref' && node.hasHead ? 'true' : undefined}
          data-testid={getRefTreeNodeTestId(node, testIdPrefix)}
          title={node.title}
          tabindex={effectiveFocusedId === node.id ? 0 : -1}
          onclick={() => handleNodeClick(node)}
          ondblclick={() => handleNodeDoubleClick(node)}
          oncontextmenu={(event) => handleNodeContextMenu(node, event)}
          onkeydown={(event) => handleNodeKeyDown(node, event)}
          onfocus={() => {
            userFocusedId = node.id;
          }}
        >
          <span class="ref-prefix">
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

            {#if node.kind === 'folder'}
              <svg
                class="ref-icon"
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
            {:else if node.kind === 'remote_group'}
              <svg
                class="ref-icon"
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
            {:else if node.kind === 'ref' && node.group === 'tag'}
              <svg
                class="ref-icon"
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
            {:else if node.kind === 'ref'}
              <svg
                class="ref-icon"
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
            {/if}
          </span>

          <span class="ref-label" title={node.title}>{node.label}</span>

          <span class="ref-trailing">
            {#if node.kind === 'ref' && node.entry?.isHead}
              <span
                class="head-pill"
                data-testid={`${testIdPrefix}-head-indicator`}
                title="当前检出分支 (HEAD)"
              >
                HEAD
              </span>
              {#if effectiveDirty}
                <span
                  class="dirty-dot"
                  data-testid={`${testIdPrefix}-dirty-indicator`}
                  title="当前工作区存在未提交改动"
                  aria-label="当前工作区存在未提交改动"
                >
                  *
                </span>
              {/if}
            {/if}

            {#if delta && delta.hasDelta}
              <span
                class={['ref-sync-badge', delta.diverged && 'ref-sync-badge-diverged']}
                data-testid={`${testIdPrefix}-sync-badge`}
                data-ahead={delta.ahead}
                data-behind={delta.behind}
                data-diverged={delta.diverged ? 'true' : 'false'}
                title={delta.ariaLabel}
                aria-label={delta.ariaLabel}
              >
                {#if delta.diverged}
                  <span
                    class="sync-diverged-mark"
                    data-testid={`${testIdPrefix}-diverged-badge`}
                  >
                    ⇅
                  </span>
                {/if}
                {#if delta.ahead > 0}
                  <span
                    class="sync-ahead"
                    data-testid={`${testIdPrefix}-ahead-badge`}
                  >
                    ↑{delta.ahead}
                  </span>
                {/if}
                {#if delta.behind > 0}
                  <span
                    class="sync-behind"
                    data-testid={`${testIdPrefix}-behind-badge`}
                  >
                    ↓{delta.behind}
                  </span>
                {/if}
              </span>
            {/if}

            {#if (node.kind === 'folder' || node.kind === 'remote_group' || node.kind === 'section') && (node.refCount ?? 0) > 0}
              {#if node.kind !== 'section' && node.hasHead && !node.expanded}
                <span
                  class="folder-head-dot"
                  title="此折叠目录包含当前 HEAD 分支"
                  aria-hidden="true"
                ></span>
              {/if}
              <span
                class="folder-count"
                data-testid={`${testIdPrefix}-folder-count`}
              >
                {node.refCount}
              </span>
            {/if}
          </span>
        </button>
      {/each}
    {:else}
      <p
        class="ref-tree-empty"
        data-testid={`${testIdPrefix}-empty`}
      >
        {resolvedEmptyText}
      </p>
    {/if}
  </div>
</div>

<style>
  .ref-tree-root {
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

  .ref-tree-meta {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    min-width: 0;
  }

  .ref-tree-last-fetch {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .ref-tree-dirty-pill {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .ref-tree-list {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    outline: none;
    min-width: 0;
  }

  .ref-row {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    width: 100%;
    min-width: 0;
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
    box-sizing: border-box;
  }

  .ref-row:hover {
    background: var(--bg-surface-hover);
  }

  .ref-row:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .ref-row-selected {
    background: var(--bg-selected);
    font-weight: 500;
  }

  .ref-row-selected:hover {
    background: var(--bg-selected);
  }

  .ref-row-section {
    color: var(--text-muted);
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
  }

  .ref-row-remote-group,
  .ref-row-folder {
    color: var(--text-secondary);
  }

  .ref-row-head .ref-label {
    font-weight: 600;
  }

  .ref-prefix {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
    color: var(--text-muted);
  }

  .ref-row-selected .ref-prefix,
  .ref-row-head .ref-prefix {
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

  .ref-icon {
    flex-shrink: 0;
  }

  .ref-label {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .ref-trailing {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .head-pill {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--accent-primary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .dirty-dot {
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 700;
    white-space: nowrap;
  }

  .ref-sync-badge {
    display: inline-flex;
    align-items: center;
    gap: var(--space-half);
    flex-shrink: 0;
    padding: 0 var(--space-1);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    white-space: nowrap;
  }

  .ref-sync-badge-diverged {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    font-weight: 600;
  }

  .sync-diverged-mark,
  .sync-ahead,
  .sync-behind {
    white-space: nowrap;
  }

  .folder-head-dot {
    display: inline-block;
    width: var(--space-1);
    height: var(--space-1);
    border-radius: var(--radius-pill);
    background: var(--accent-primary);
    flex-shrink: 0;
  }

  .folder-count {
    flex-shrink: 0;
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    white-space: nowrap;
  }

  .ref-tree-empty {
    margin: 0;
    padding: var(--space-half) var(--space-2);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }
</style>
