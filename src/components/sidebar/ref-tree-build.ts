
// 引用树纯构建逻辑：按斜杠路径折叠、远端分组与标签可选路径折叠
import type { RefEntry, RefKind } from '$lib/ipc_m11';
import type {
  RefTreeFolderNode,
  RefTreeGroupKind,
  RefTreeLeafNode,
  RefTreeNode,
  RefTreeRemoteGroupNode,
} from './ref-tree-types';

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

/** 规范化引用叶子节点 ID（优先采用全局唯一且未裁剪的原始 fullName，防止含尾部 Unicode 空白的引用与合法引用碰撞，R3-P1-06） */
export function resolveRefLeafNodeId(entry: RefEntry): string {
  if (entry.fullName.length > 0 && entry.fullName.trim().length > 0) {
    return entry.fullName;
  }
  return `${entry.kind}:${entry.shortName}`;
}

/** 解析本地分支或标签用于展示与路径拆分的原始路径（不裁剪尾部 Unicode 空白，R3-P1-06） */
function resolveNormalizedLocalOrTagPath(entry: RefEntry): string {
  if (entry.shortName.length > 0 && entry.shortName.trim().length > 0) {
    return entry.shortName;
  }
  const full = entry.fullName;
  if (full.startsWith('refs/heads/')) {
    return full.slice('refs/heads/'.length);
  }
  if (full.startsWith('refs/tags/')) {
    return full.slice('refs/tags/'.length);
  }
  return full;
}

/** 解析远端分支所属远端名称与远端内相对路径（剥除 refs/remotes/<remote>/ 或 <remote>/ 前缀，保留相对路径原始字符不裁剪空白，R3-P1-06） */
export function resolveRemoteBranchParts(entry: RefEntry): {
  remoteName: string;
  relativePath: string;
  displayPath: string;
} | null {
  let rawPath = entry.shortName;
  if (rawPath.length === 0 || rawPath.trim().length === 0) {
    const full = entry.fullName;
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
