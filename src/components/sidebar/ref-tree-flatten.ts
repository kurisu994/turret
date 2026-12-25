
// 引用树可见节点展平纯逻辑（按模式与折叠状态展开层级）
import {
  REF_TREE_GROUP_TITLES,
  type BuildVisibleRefTreeInput,
  type RefTreeGroupKind,
  type RefTreeMode,
  type RefTreeNode,
  type RefTreeVisibleNode,
} from './ref-tree-types';
import {
  buildLocalBranchRefTree,
  buildRemoteBranchRefTree,
  buildTagRefTree,
} from './ref-tree-build';
import {
  resolveSidebarDetachedHeadInfo,
  sanitizeRefEntriesForDisplay,
} from './detached-head-model';

/** 按模式与折叠状态展平全部可见引用树节点 */
export function flattenVisibleRefTreeNodes(
  input: BuildVisibleRefTreeInput,
): RefTreeVisibleNode[] {
  const mode: RefTreeMode = input.mode ?? 'local';
  const collapsed = new Set<string>(input.collapsedIds ?? []);
  const collapseTagPaths = input.collapseTagPaths ?? true;
  const isDetachedHead =
    input.isDetachedHead !== undefined
      ? input.isDetachedHead
      : resolveSidebarDetachedHeadInfo({ snapshot: input.snapshot ?? null }) !== null;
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
        const folderTitle =
          !expanded && node.hasHead
            ? `${fullFolderDisplay} · 包含当前 HEAD 分支`
            : fullFolderDisplay;
        pushUnique({
          id: node.id,
          kind: 'folder',
          group: node.group,
          label: node.name,
          displayPath: fullFolderDisplay,
          fullName: fullFolderDisplay,
          title: folderTitle,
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
        const titleParts: string[] = [];
        if (node.group === 'remote') {
          titleParts.push(`远端分支 · ${node.displayPath}`);
        } else if (node.group === 'tag') {
          titleParts.push(`标签 · ${node.displayPath}`);
        } else {
          titleParts.push(node.displayPath);
        }
        if (node.group === 'local' && node.entry.isHead) {
          titleParts.push('当前 HEAD');
        }
        if (node.group === 'local' && node.entry.upstreamFullName) {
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
          hasHead: node.group === 'local' && node.entry.isHead,
          remoteName: node.remoteName,
          entry: node.entry,
        });
      }
    }
  };

  if (mode === 'all') {
    const allEntries = input.entries
      ? sanitizeRefEntriesForDisplay(input.entries, isDetachedHead)
      : null;
    const localEntries = allEntries
      ? allEntries.filter((entry) => entry.kind === 'LocalBranch')
      : sanitizeRefEntriesForDisplay(input.snapshot?.localBranches ?? [], isDetachedHead);
    const remoteEntries = allEntries
      ? allEntries.filter((entry) => entry.kind === 'RemoteBranch')
      : sanitizeRefEntriesForDisplay(input.snapshot?.remoteBranches ?? [], isDetachedHead);
    const tagEntries = allEntries
      ? allEntries.filter((entry) => entry.kind === 'Tag')
      : sanitizeRefEntriesForDisplay(input.snapshot?.tags ?? [], isDetachedHead);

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
    const localEntries = sanitizeRefEntriesForDisplay(
      input.entries ?? input.snapshot?.localBranches ?? [],
      isDetachedHead,
    );
    appendNodes(buildLocalBranchRefTree(localEntries, 0), null);
    return visible;
  }

  if (mode === 'remote') {
    const remoteEntries = sanitizeRefEntriesForDisplay(
      input.entries ?? input.snapshot?.remoteBranches ?? [],
      isDetachedHead,
    );
    appendNodes(buildRemoteBranchRefTree(remoteEntries, 0), null);
    return visible;
  }

  const tagEntries = sanitizeRefEntriesForDisplay(
    input.entries ?? input.snapshot?.tags ?? [],
    isDetachedHead,
  );
  appendNodes(
    buildTagRefTree(tagEntries, {
      collapsePaths: collapseTagPaths,
      baseDepth: 0,
    }),
    null,
  );
  return visible;
}
