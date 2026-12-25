// 侧边栏五分区层级树构建与可见节点展平

import { CURRENT_DELIVERED_WAVES } from '$stores/actions.svelte';
import { normalizeRemoteBranchRef } from './copy-target';
import { SIDEBAR_SECTION_TITLES } from './types';
import type {
  SidebarBranchFolderNode,
  SidebarBranchInput,
  SidebarBranchLeafNode,
  SidebarBranchTreeNode,
  SidebarTreeInput,
  SidebarVisibleNode,
} from './types';
import { toWaveSet } from './wave-filter';

interface InternalBranchBuilderNode {
  folders: Map<string, InternalBranchBuilderNode>;
  leaves: Map<string, SidebarBranchInput>;
  path: string;
  name: string;
}

function compareNamesDeterministically(a: string, b: string): number {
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

/**
 * 将扁平本地分支列表按 `/` 分隔符聚合成可折叠的层级文件夹树。
 * 同层按叶子分支在前、文件夹在后，且各自按名称确定性排序。
 */
export function buildBranchTree(
  branches: readonly SidebarBranchInput[],
): SidebarBranchTreeNode[] {
  const root: InternalBranchBuilderNode = {
    folders: new Map(),
    leaves: new Map(),
    path: '',
    name: '',
  };

  for (const branch of branches) {
    const trimmed = branch.name.trim();
    if (trimmed.length === 0) {
      continue;
    }

    const segments = trimmed.split('/').filter((segment) => segment.length > 0);
    if (segments.length === 0) {
      continue;
    }

    const normalizedFullName = segments.join('/');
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

    const existing = current.leaves.get(normalizedFullName);
    current.leaves.set(normalizedFullName, {
      name: normalizedFullName,
      isHead: Boolean(existing?.isHead || branch.isHead),
      ahead: Math.max(existing?.ahead ?? 0, Math.max(0, branch.ahead ?? 0)),
      behind: Math.max(existing?.behind ?? 0, Math.max(0, branch.behind ?? 0)),
    });
  }

  function finalize(
    node: InternalBranchBuilderNode,
    depth: number,
  ): { items: SidebarBranchTreeNode[]; count: number; hasHead: boolean } {
    const leafItems: SidebarBranchLeafNode[] = [...node.leaves.values()]
      .sort((left, right) => {
        const leftSeg = left.name.split('/').at(-1) ?? left.name;
        const rightSeg = right.name.split('/').at(-1) ?? right.name;
        return compareNamesDeterministically(leftSeg, rightSeg);
      })
      .map((branch) => {
        const leafSeg = branch.name.split('/').at(-1) ?? branch.name;
        return {
          kind: 'branch',
          id: `branch:${branch.name}`,
          name: leafSeg,
          fullName: branch.name,
          depth,
          isHead: Boolean(branch.isHead),
          ahead: Math.max(0, branch.ahead ?? 0),
          behind: Math.max(0, branch.behind ?? 0),
        };
      });

    const folderEntries = [...node.folders.values()].sort((left, right) =>
      compareNamesDeterministically(left.name, right.name),
    );

    const folderItems: SidebarBranchFolderNode[] = [];
    let nestedCount = 0;
    let hasHead = leafItems.some((item) => item.isHead);

    for (const folder of folderEntries) {
      const childResult = finalize(folder, depth + 1);
      nestedCount += childResult.count;
      if (childResult.hasHead) {
        hasHead = true;
      }
      folderItems.push({
        kind: 'folder',
        id: `branch-folder:${folder.path}`,
        name: folder.name,
        path: folder.path,
        depth,
        children: childResult.items,
        branchCount: childResult.count,
        hasHead: childResult.hasHead,
      });
    }

    return {
      items: [...leafItems, ...folderItems],
      count: leafItems.length + nestedCount,
      hasHead,
    };
  }

  return finalize(root, 0).items;
}

/**
 * 按 Tower 严格五分区顺序（WORKSPACE → BRANCHES → REMOTES → TAGS → SUBMODULES）与折叠状态展平全部可见侧边栏节点。
 * - WORKSPACE 固定包含 Working Copy、History（11B.2 未交付前禁用）、Stashes（12B.4 未交付前禁用）；
 * - SUBMODULES（30B.4）在未交付前以明确禁用占位呈现；
 * - 所有远端分支、标签、子模块均经规范化与去重，确保全树节点 ID 全局唯一。
 */
export function flattenVisibleSidebarNodes(input: SidebarTreeInput): SidebarVisibleNode[] {
  const collapsed = new Set<string>(input.collapsedIds ?? []);
  const allowedWaves = toWaveSet(input.deliveredWaves, CURRENT_DELIVERED_WAVES);
  const isWaveDelivered = (wave: string): boolean =>
    allowedWaves === null || allowedWaves.has(wave);

  const historyDelivered = isWaveDelivered('11B.2');
  const stashesDelivered = isWaveDelivered('12B.4');
  const submodulesDelivered = isWaveDelivered('30B.4');

  const workingCopyCount = Math.max(0, input.workingCopyChangeCount ?? 0);
  const branches = input.branches ?? [];
  const remotes = input.remotes ?? [];
  const tags = input.tags ?? [];
  const submodules = input.submodules ?? [];

  const nodes: SidebarVisibleNode[] = [];
  const seenIds = new Set<string>();

  const pushUniqueNode = (node: SidebarVisibleNode): void => {
    if (seenIds.has(node.id)) {
      return;
    }
    seenIds.add(node.id);
    nodes.push(node);
  };

  // 1. WORKSPACE（严格包含 Working Copy / History / Stashes 三项）
  const workspaceSectionId = 'section:workspace';
  const workspaceExpanded = !collapsed.has(workspaceSectionId);
  pushUniqueNode({
    id: workspaceSectionId,
    section: 'workspace',
    kind: 'section',
    label: SIDEBAR_SECTION_TITLES.workspace,
    fullName: SIDEBAR_SECTION_TITLES.workspace,
    copyText: '',
    depth: 0,
    parentId: null,
    expandable: true,
    expanded: workspaceExpanded,
    selectable: false,
    disabled: false,
  });

  if (workspaceExpanded) {
    pushUniqueNode({
      id: 'workspace:working_copy',
      section: 'workspace',
      kind: 'workspace',
      label: 'Working Copy',
      fullName: 'Working Copy',
      copyText: '',
      depth: 0,
      parentId: workspaceSectionId,
      expandable: false,
      expanded: false,
      selectable: true,
      disabled: false,
      plannedWave: '10P',
      badgeCount: workingCopyCount,
    });
    pushUniqueNode({
      id: 'workspace:history',
      section: 'workspace',
      kind: 'workspace',
      label: 'History',
      fullName: 'History',
      copyText: '',
      depth: 0,
      parentId: workspaceSectionId,
      expandable: false,
      expanded: false,
      selectable: historyDelivered,
      disabled: !historyDelivered,
      plannedWave: '11B.2',
    });
    pushUniqueNode({
      id: 'workspace:stashes',
      section: 'workspace',
      kind: 'workspace',
      label: 'Stashes',
      fullName: 'Stashes',
      copyText: '',
      depth: 0,
      parentId: workspaceSectionId,
      expandable: false,
      expanded: false,
      selectable: stashesDelivered,
      disabled: !stashesDelivered,
      plannedWave: '12B.4',
    });
  }

  // 2. BRANCHES
  const branchTree = buildBranchTree(branches);
  const countBranchLeaves = (items: readonly SidebarBranchTreeNode[]): number =>
    items.reduce(
      (sum, item) => sum + (item.kind === 'branch' ? 1 : item.branchCount),
      0,
    );
  const totalBranchCount = countBranchLeaves(branchTree);

  const branchesSectionId = 'section:branches';
  const branchesExpanded = !collapsed.has(branchesSectionId);
  pushUniqueNode({
    id: branchesSectionId,
    section: 'branches',
    kind: 'section',
    label: SIDEBAR_SECTION_TITLES.branches,
    fullName: SIDEBAR_SECTION_TITLES.branches,
    copyText: '',
    depth: 0,
    parentId: null,
    expandable: true,
    expanded: branchesExpanded,
    selectable: false,
    disabled: false,
    badgeCount: totalBranchCount,
  });

  if (branchesExpanded) {
    const appendBranchNodes = (
      treeNodes: readonly SidebarBranchTreeNode[],
      parentId: string,
    ): void => {
      for (const treeNode of treeNodes) {
        if (treeNode.kind === 'folder') {
          const folderExpanded = !collapsed.has(treeNode.id);
          pushUniqueNode({
            id: treeNode.id,
            section: 'branches',
            kind: 'branch_folder',
            label: treeNode.name,
            fullName: treeNode.path,
            copyText: '',
            depth: treeNode.depth,
            parentId,
            expandable: true,
            expanded: folderExpanded,
            selectable: false,
            disabled: false,
            badgeCount: treeNode.branchCount,
            hasHead: treeNode.hasHead === true,
          });
          if (folderExpanded) {
            appendBranchNodes(treeNode.children, treeNode.id);
          }
        } else {
          pushUniqueNode({
            id: treeNode.id,
            section: 'branches',
            kind: 'branch',
            label: treeNode.name,
            fullName: treeNode.fullName,
            copyText: treeNode.fullName,
            depth: treeNode.depth,
            parentId,
            expandable: false,
            expanded: false,
            selectable: true,
            disabled: false,
            isHead: treeNode.isHead,
            ahead: treeNode.ahead,
            behind: treeNode.behind,
          });
        }
      }
    };
    appendBranchNodes(branchTree, branchesSectionId);
  }

  // 3. REMOTES（按远端名合并去重，远端分支按规范化引用去重以防键冲突）
  const mergedRemotes = new Map<string, string[]>();
  for (const remote of remotes) {
    const remoteName = remote.name.trim();
    if (remoteName.length === 0) {
      continue;
    }
    const existing = mergedRemotes.get(remoteName) ?? [];
    if (remote.branches) {
      existing.push(...remote.branches);
    }
    mergedRemotes.set(remoteName, existing);
  }
  const sortedRemoteNames = [...mergedRemotes.keys()].sort(compareNamesDeterministically);

  const remotesSectionId = 'section:remotes';
  const remotesExpanded = !collapsed.has(remotesSectionId);
  pushUniqueNode({
    id: remotesSectionId,
    section: 'remotes',
    kind: 'section',
    label: SIDEBAR_SECTION_TITLES.remotes,
    fullName: SIDEBAR_SECTION_TITLES.remotes,
    copyText: '',
    depth: 0,
    parentId: null,
    expandable: true,
    expanded: remotesExpanded,
    selectable: false,
    disabled: false,
    badgeCount: sortedRemoteNames.length,
  });

  if (remotesExpanded) {
    for (const remoteName of sortedRemoteNames) {
      const remoteId = `remote:${remoteName}`;
      const rawBranches = mergedRemotes.get(remoteName) ?? [];
      const dedupedBranches = new Map<string, { displayLabel: string; fullRef: string }>();

      for (const rawBranch of rawBranches) {
        const normalized = normalizeRemoteBranchRef(remoteName, rawBranch);
        if (!normalized) {
          continue;
        }
        if (!dedupedBranches.has(normalized.fullRef)) {
          dedupedBranches.set(normalized.fullRef, normalized);
        }
      }

      const sortedRemoteBranches = [...dedupedBranches.values()].sort((left, right) =>
        compareNamesDeterministically(left.displayLabel, right.displayLabel),
      );
      const hasChildren = sortedRemoteBranches.length > 0;
      const remoteExpanded = hasChildren && !collapsed.has(remoteId);

      pushUniqueNode({
        id: remoteId,
        section: 'remotes',
        kind: 'remote',
        label: remoteName,
        fullName: remoteName,
        copyText: remoteName,
        depth: 0,
        parentId: remotesSectionId,
        expandable: hasChildren,
        expanded: remoteExpanded,
        selectable: true,
        disabled: false,
        badgeCount: hasChildren ? sortedRemoteBranches.length : undefined,
      });

      if (remoteExpanded) {
        for (const branchInfo of sortedRemoteBranches) {
          const baseId = `remote-branch:${branchInfo.fullRef}`;
          const nodeId = seenIds.has(baseId)
            ? `remote-branch:${remoteName}::${branchInfo.displayLabel}`
            : baseId;
          pushUniqueNode({
            id: nodeId,
            section: 'remotes',
            kind: 'remote_branch',
            label: branchInfo.displayLabel,
            fullName: branchInfo.fullRef,
            copyText: branchInfo.fullRef,
            depth: 1,
            parentId: remoteId,
            expandable: false,
            expanded: false,
            selectable: true,
            disabled: false,
          });
        }
      }
    }
  }

  // 4. TAGS（去重后按名称排序）
  const dedupedTagNames = new Set<string>();
  for (const tag of tags) {
    const tagName = tag.name.trim();
    if (tagName.length > 0) {
      dedupedTagNames.add(tagName);
    }
  }
  const sortedTagNames = [...dedupedTagNames].sort(compareNamesDeterministically);

  const tagsSectionId = 'section:tags';
  const tagsExpanded = !collapsed.has(tagsSectionId);
  pushUniqueNode({
    id: tagsSectionId,
    section: 'tags',
    kind: 'section',
    label: SIDEBAR_SECTION_TITLES.tags,
    fullName: SIDEBAR_SECTION_TITLES.tags,
    copyText: '',
    depth: 0,
    parentId: null,
    expandable: true,
    expanded: tagsExpanded,
    selectable: false,
    disabled: false,
    badgeCount: sortedTagNames.length,
  });

  if (tagsExpanded) {
    for (const tagName of sortedTagNames) {
      pushUniqueNode({
        id: `tag:${tagName}`,
        section: 'tags',
        kind: 'tag',
        label: tagName,
        fullName: tagName,
        copyText: tagName,
        depth: 0,
        parentId: tagsSectionId,
        expandable: false,
        expanded: false,
        selectable: true,
        disabled: false,
      });
    }
  }

  // 5. SUBMODULES（按规格 40 行完整保留；30B.4 未交付前以明确禁用占位呈现且不可选中）
  const dedupedSubmodules = new Map<string, { name: string; path: string }>();
  for (const sub of submodules) {
    const name = sub.name.trim();
    const subPath = (sub.path ?? sub.name).trim();
    const key = subPath.length > 0 ? subPath : name;
    if (key.length === 0) {
      continue;
    }
    if (!dedupedSubmodules.has(key)) {
      dedupedSubmodules.set(key, {
        name: name.length > 0 ? name : key,
        path: subPath.length > 0 ? subPath : key,
      });
    }
  }
  const sortedSubmodules = [...dedupedSubmodules.entries()].sort((left, right) =>
    compareNamesDeterministically(left[1].name, right[1].name),
  );

  const submodulesSectionId = 'section:submodules';
  const submodulesExpanded = !collapsed.has(submodulesSectionId);
  pushUniqueNode({
    id: submodulesSectionId,
    section: 'submodules',
    kind: 'section',
    label: SIDEBAR_SECTION_TITLES.submodules,
    fullName: SIDEBAR_SECTION_TITLES.submodules,
    copyText: '',
    depth: 0,
    parentId: null,
    expandable: true,
    expanded: submodulesExpanded,
    selectable: false,
    disabled: false,
    plannedWave: '30B.4',
    badgeCount: sortedSubmodules.length,
  });

  if (submodulesExpanded) {
    if (sortedSubmodules.length > 0) {
      for (const [key, sub] of sortedSubmodules) {
        pushUniqueNode({
          id: `submodule:${key}`,
          section: 'submodules',
          kind: 'submodule',
          label: sub.name,
          fullName: sub.path,
          copyText: '',
          depth: 0,
          parentId: submodulesSectionId,
          expandable: false,
          expanded: false,
          selectable: submodulesDelivered,
          disabled: !submodulesDelivered,
          plannedWave: '30B.4',
        });
      }
    } else if (!submodulesDelivered) {
      pushUniqueNode({
        id: 'submodules:placeholder',
        section: 'submodules',
        kind: 'placeholder',
        label: 'No submodules',
        fullName: 'Submodules (Planned: 30B.4)',
        copyText: '',
        depth: 0,
        parentId: submodulesSectionId,
        expandable: false,
        expanded: false,
        selectable: false,
        disabled: true,
        plannedWave: '30B.4',
      });
    }
  }

  return nodes;
}
