import type { CommandError } from '$lib/ipc';
import type {
  BookmarkEntry,
  BookmarkFolder,
  BookmarkRepoSummary,
  BookmarkStoreSnapshot,
  RefTreeSnapshot,
} from '$lib/ipc_m11';
import {
  detectOpenQuicklyPlatform,
  normalizeOpenQuicklyPathKey,
} from './OpenQuickly.search';
import type {
  BookmarksGroupedView,
  BookmarkFolderTreeGroup,
  OpenWindowMatchState,
  RepoOpenWindowStatus,
} from './Bookmarks.types';

/** 书签路径归一化使用的宿主平台标识（与 OpenQuickly 宿主语义同源） */
export type BookmarkHostPlatform = 'macos' | 'windows' | 'linux';

/** 克隆一份独立的书签存储快照，避免外部对象引用被意外就地修改 */
export function cloneBookmarkStoreSnapshot(
  snapshot: BookmarkStoreSnapshot,
): BookmarkStoreSnapshot {
  return {
    schemaVersion: snapshot.schemaVersion,
    folders: snapshot.folders.map((folder) => ({ ...folder })),
    bookmarks: snapshot.bookmarks.map((entry) => ({
      ...entry,
      summary: entry.summary ? { ...entry.summary } : null,
    })),
    recents: snapshot.recents.map((recent) => ({ ...recent })),
  };
}

/**
 * 按宿主路径语义归一化比较用的路径键（复用 OpenQuickly 宿主语义，并执行 `.` 与冗余斜杠词法规范化，P2-06 / P2-R4-02 / P2-R4-03）：
 * - POSIX（macOS / Linux）下反斜杠 `\` 为合法文件名字符，绝不将单个前导反斜杠（如 `\tmp\repo`）或中间反斜杠误归一为 `/`；
 * - 仅在 Windows 宿主或明确 Windows 路径形态（盘符 `C:\...` / UNC `\\server\share`）下将 `\` 规范为 `/`；
 * - 对目录分隔符折叠冗余 `/` 与 `.` 当前目录段（如 `/tmp/repo/.` -> `/tmp/repo`），不词法折叠 `..`（避免符号链接语义偏差），亦不盲目 trim 尾随空格。
 */
export function normalizeBookmarkPathKey(
  rawPath: string,
  platform?: BookmarkHostPlatform,
): string {
  const resolvedPlatform = platform ?? detectOpenQuicklyPlatform();
  const hostNormalized = normalizeOpenQuicklyPathKey(rawPath, resolvedPlatform);
  if (hostNormalized.length === 0) {
    return '';
  }

  // 1. UNC 路径（Windows 宿主下 //server/... 或跨平台显式 \\server\...）
  const isUnc =
    hostNormalized.startsWith('//') &&
    (resolvedPlatform === 'windows' || rawPath.startsWith('\\\\'));
  if (isUnc) {
    const segments = hostNormalized
      .slice(2)
      .split('/')
      .filter((part) => part.length > 0 && part !== '.');
    return segments.length === 0 ? '//' : `//${segments.join('/')}`;
  }

  // 2. Windows 盘符绝对路径（C:/... 跨平台按 Windows 语义归一）与 Windows 宿主盘符相对路径（C: / C:rel/... 仅在 Windows 宿主下解析，POSIX 保留冒号相对路径，P2-03）
  const isExplicitWindowsDriveAbs = /^[A-Z]:\//.test(hostNormalized);
  const isWindowsHostDrivePath =
    resolvedPlatform === 'windows' && /^[A-Z]:/.test(hostNormalized);
  if (isExplicitWindowsDriveAbs || isWindowsHostDrivePath) {
    const drive = hostNormalized.slice(0, 2);
    const rest = hostNormalized.slice(2);
    if (rest.length === 0) {
      return drive;
    }
    if (rest.startsWith('/')) {
      const segments = rest
        .split('/')
        .filter((part) => part.length > 0 && part !== '.');
      return segments.length === 0
        ? `${drive}/`
        : `${drive}/${segments.join('/')}`;
    }
    const segments = rest
      .split('/')
      .filter((part) => part.length > 0 && part !== '.');
    return segments.length === 0 ? `${drive}.` : `${drive}${segments.join('/')}`;
  }

  // 3. 根绝对路径（POSIX `/` 或 Windows 宿主下的盘根相对路径 `\tmp\repo` -> `/tmp/repo`）
  if (hostNormalized.startsWith('/')) {
    const segments = hostNormalized
      .split('/')
      .filter((part) => part.length > 0 && part !== '.');
    return segments.length === 0 ? '/' : `/${segments.join('/')}`;
  }

  // 4. 相对路径（POSIX 下单个前导反斜杠如 `\tmp\repo` 不含 `/` 时保持原样，不与 `/tmp/repo` 碰撞）
  if (!hostNormalized.includes('/')) {
    return hostNormalized;
  }
  const segments = hostNormalized
    .split('/')
    .filter((part) => part.length > 0 && part !== '.');
  return segments.length === 0 ? '.' : segments.join('/');
}

/** 从本地仓库工作区路径提取默认展示名称 */
export function deriveDefaultBookmarkName(
  worktreePath: string,
  platform?: BookmarkHostPlatform,
): string {
  const normalized = normalizeBookmarkPathKey(worktreePath.trim(), platform);
  if (normalized.length === 0) {
    return 'Repository';
  }
  const segments = normalized.split('/').filter((part) => part.length > 0);
  return segments[segments.length - 1] ?? normalized;
}

/** 脱敏书签错误消息中可能携带的 URL 内嵌凭据或令牌片段 */
export function sanitizeBookmarkError(error: CommandError): CommandError {
  const redactedMessage = error.message
    .replace(/([a-zA-Z][a-zA-Z0-9+.-]*:\/\/[^/\s:@]+):[^@\s/]+@/g, '$1:***@')
    .replace(/\b(Bearer\s+)[A-Za-z0-9._~+/=-]{8,}/gi, '$1***');
  if (redactedMessage === error.message) {
    return error;
  }
  return {
    ...error,
    message: redactedMessage,
  };
}

/** 检查字符串是否包含 ASCII 控制字符（0x00..=0x1F 与 0x7F） */
export function containsControlChar(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || code === 0x7f) {
      return true;
    }
  }
  return false;
}

/** 将 `refs/heads/main` 等完整引用名格式化为直观的分支短名 */
export function formatHeadRefLabel(headRef: string | null): string {
  if (headRef === null) {
    return 'Detached / Unborn';
  }
  const trimmed = headRef.trim();
  if (trimmed.length === 0) {
    return 'Detached / Unborn';
  }
  if (trimmed.startsWith('refs/heads/')) {
    return trimmed.slice('refs/heads/'.length);
  }
  if (trimmed.startsWith('refs/remotes/')) {
    return trimmed.slice('refs/remotes/'.length);
  }
  if (trimmed.startsWith('refs/tags/')) {
    return trimmed.slice('refs/tags/'.length);
  }
  return trimmed;
}

/** 格式化通用相对时间戳（毫秒）为易读中文文案 */
function formatRelativeTime(
  timestampMs: number | null,
  labels: { empty: string; justNow: string },
  nowMs: number = Date.now(),
): string {
  if (
    timestampMs === null ||
    typeof timestampMs !== 'number' ||
    !Number.isFinite(timestampMs) ||
    timestampMs <= 0
  ) {
    return labels.empty;
  }
  const diffMs = Math.max(0, nowMs - timestampMs);
  if (diffMs < 60_000) {
    return labels.justNow;
  }
  const minutes = Math.floor(diffMs / 60_000);
  if (minutes < 60) {
    return `${minutes} 分钟前`;
  }
  const hours = Math.floor(minutes / 60);
  if (hours < 24) {
    return `${hours} 小时前`;
  }
  const days = Math.floor(hours / 24);
  if (days < 30) {
    return `${days} 天前`;
  }
  const date = new Date(timestampMs);
  const yyyy = date.getUTCFullYear();
  const mm = String(date.getUTCMonth() + 1).padStart(2, '0');
  const dd = String(date.getUTCDate()).padStart(2, '0');
  return `${yyyy}-${mm}-${dd}`;
}

/** 格式化上次 Fetch 时间戳（毫秒）为易读中文文案 */
export function formatLastFetchTime(
  timestampMs: number | null,
  nowMs: number = Date.now(),
): string {
  return formatRelativeTime(
    timestampMs,
    { empty: '尚未 Fetch', justNow: '刚刚 Fetch' },
    nowMs,
  );
}

/** 格式化最近打开时间戳（毫秒）为易读中文文案 */
export function formatLastOpenedTime(
  timestampMs: number | null,
  nowMs: number = Date.now(),
): string {
  return formatRelativeTime(
    timestampMs,
    { empty: '未知时间', justNow: '刚刚打开' },
    nowMs,
  );
}

/** 提取书签领先/落后差值结构，供徽标与无障碍描述复用 */
export function formatSyncDeltaSummary(summary: BookmarkRepoSummary | null): {
  ahead: number;
  behind: number;
  diverged: boolean;
  hasDelta: boolean;
  ariaLabel: string;
} {
  if (summary === null) {
    return {
      ahead: 0,
      behind: 0,
      diverged: false,
      hasDelta: false,
      ariaLabel: '摘要暂不可用',
    };
  }
  const ahead = Math.max(0, summary.ahead);
  const behind = Math.max(0, summary.behind);
  const diverged = summary.diverged || (ahead > 0 && behind > 0);
  const hasDelta = ahead > 0 || behind > 0;
  const parts: string[] = [];
  if (ahead > 0) {
    parts.push(`领先 ${ahead} 个提交`);
  }
  if (behind > 0) {
    parts.push(`落后 ${behind} 个提交`);
  }
  if (diverged) {
    parts.push('与上游已分叉');
  }
  return {
    ahead,
    behind,
    diverged,
    hasDelta,
    ariaLabel: parts.length > 0 ? parts.join('，') : '与上游已同步',
  };
}

/** 将 `repoListRefs` 返回的 `RefTreeSnapshot` 归约转换为 `BookmarkRepoSummary` */
export function buildBookmarkSummaryFromRefTree(
  refTree: RefTreeSnapshot,
): BookmarkRepoSummary {
  const headLocalBranch =
    refTree.localBranches.find((entry) => entry.isHead) ??
    (refTree.headRef !== null
      ? refTree.localBranches.find(
          (entry) =>
            entry.fullName === refTree.headRef ||
            entry.shortName === refTree.headRef,
        )
      : undefined);

  const ahead = headLocalBranch?.aheadBehind?.ahead ?? 0;
  const behind = headLocalBranch?.aheadBehind?.behind ?? 0;
  const diverged =
    headLocalBranch?.aheadBehind?.diverged ?? (ahead > 0 && behind > 0);

  return {
    repoId: refTree.repoId,
    headRef: refTree.headRef,
    ahead,
    behind,
    diverged,
    dirty: refTree.dirty,
    lastFetchTimestampMs: refTree.lastFetchTimestampMs,
  };
}

/** 计算将指定书签置顶后的完整 `bookmarkIds` 排序列表（保持其余书签既有相对顺序） */
export function buildPinnedBookmarkOrder(
  bookmarks: readonly BookmarkEntry[],
  bookmarkId: string,
): string[] | null {
  const sorted = [...bookmarks].sort((a, b) => a.sortOrder - b.sortOrder);
  const targetIdx = sorted.findIndex((item) => item.id === bookmarkId);
  if (targetIdx === -1) {
    return null;
  }
  const rest = sorted
    .filter((item) => item.id !== bookmarkId)
    .map((item) => item.id);
  return [bookmarkId, ...rest];
}

/** 按文件夹树结构与 `sortOrder` 组织书签分组（防御父节点环路与悬空引用） */
export function groupBookmarksByFolder(
  snapshot: BookmarkStoreSnapshot,
  collapsedFolderIds: ReadonlySet<string> | readonly string[] = [],
): BookmarksGroupedView {
  const collapsedSet =
    collapsedFolderIds instanceof Set
      ? collapsedFolderIds
      : new Set<string>(collapsedFolderIds);

  const sortedFolders = [...snapshot.folders].sort(
    (a, b) => a.sortOrder - b.sortOrder,
  );
  const sortedBookmarks = [...snapshot.bookmarks].sort(
    (a, b) => a.sortOrder - b.sortOrder,
  );

  const folderById = new Map<string, BookmarkFolder>();
  for (const folder of sortedFolders) {
    folderById.set(folder.id, folder);
  }

  const bookmarksByFolderId = new Map<string, BookmarkEntry[]>();
  const ungrouped: BookmarkEntry[] = [];
  for (const entry of sortedBookmarks) {
    if (entry.folderId !== null && folderById.has(entry.folderId)) {
      const list = bookmarksByFolderId.get(entry.folderId);
      if (list) {
        list.push(entry);
      } else {
        bookmarksByFolderId.set(entry.folderId, [entry]);
      }
    } else {
      ungrouped.push(entry);
    }
  }

  // 构造父子邻接表并跳过非法自环/缺失父节点
  const childrenByParent = new Map<string | null, BookmarkFolder[]>();
  for (const folder of sortedFolders) {
    const effectiveParent =
      folder.parentId !== null &&
      folder.parentId !== folder.id &&
      folderById.has(folder.parentId)
        ? folder.parentId
        : null;
    const siblings = childrenByParent.get(effectiveParent);
    if (siblings) {
      siblings.push(folder);
    } else {
      childrenByParent.set(effectiveParent, [folder]);
    }
  }

  const subtreeCountMemo = new Map<string, number>();
  const countSubtreeBookmarks = (
    folderId: string,
    ancestors: Set<string>,
  ): number => {
    const cached = subtreeCountMemo.get(folderId);
    if (cached !== undefined) {
      return cached;
    }
    if (ancestors.has(folderId)) {
      return 0;
    }
    ancestors.add(folderId);
    let count = bookmarksByFolderId.get(folderId)?.length ?? 0;
    const children = childrenByParent.get(folderId) ?? [];
    for (const child of children) {
      count += countSubtreeBookmarks(child.id, ancestors);
    }
    ancestors.delete(folderId);
    subtreeCountMemo.set(folderId, count);
    return count;
  };

  const groups: BookmarkFolderTreeGroup[] = [];
  const visited = new Set<string>();

  const visit = (parentId: string | null, depth: number): void => {
    const children = childrenByParent.get(parentId) ?? [];
    for (const folder of children) {
      if (visited.has(folder.id)) {
        continue;
      }
      visited.add(folder.id);
      const collapsed = collapsedSet.has(folder.id);
      const ownBookmarks = bookmarksByFolderId.get(folder.id) ?? [];
      const totalBookmarkCount = countSubtreeBookmarks(folder.id, new Set());
      groups.push({
        folder,
        depth,
        collapsed,
        bookmarks: ownBookmarks,
        totalBookmarkCount,
      });
      if (!collapsed) {
        visit(folder.id, depth + 1);
      } else {
        // 折叠文件夹的后代已归属当前可见父树，标记为已访问，避免被下方环路兜底误抬升到根层级
        const markCollapsedDescendants = (pid: string): void => {
          const sub = childrenByParent.get(pid) ?? [];
          for (const child of sub) {
            if (!visited.has(child.id)) {
              visited.add(child.id);
              markCollapsedDescendants(child.id);
            }
          }
        };
        markCollapsedDescendants(folder.id);
      }
    }
  };

  visit(null, 0);

  // 兜底：若存在互成环的孤立文件夹，仍在根层级可见展示而不静默丢失
  for (const folder of sortedFolders) {
    if (!visited.has(folder.id)) {
      visited.add(folder.id);
      const collapsed = collapsedSet.has(folder.id);
      const ownBookmarks = bookmarksByFolderId.get(folder.id) ?? [];
      groups.push({
        folder,
        depth: 0,
        collapsed,
        bookmarks: ownBookmarks,
        totalBookmarkCount: ownBookmarks.length,
      });
    }
  }

  return {
    ungrouped,
    folders: groups,
  };
}

/** 判断指定仓库当前是否已在任意窗口打开，并解析其窗口标签 */
export function isRepoMarkedOpen(
  target: {
    repoId?: string | null;
    worktreePath?: string | null;
    canonicalGitDirPath?: string | null;
  },
  openState: OpenWindowMatchState,
  platform?: BookmarkHostPlatform,
): RepoOpenWindowStatus {
  const repoId = target.repoId?.trim() ?? '';
  const windowMap = openState.openWindowsByRepoId;

  if (repoId.length > 0) {
    if (windowMap && Object.prototype.hasOwnProperty.call(windowMap, repoId)) {
      const label = windowMap[repoId];
      return {
        isOpen: true,
        windowLabel:
          typeof label === 'string' && label.trim().length > 0 ? label : null,
      };
    }
    if (openState.activeRepoId && openState.activeRepoId === repoId) {
      return { isOpen: true, windowLabel: null };
    }
    if (openState.openRepoIds) {
      const idSet =
        openState.openRepoIds instanceof Set
          ? openState.openRepoIds
          : new Set<string>(openState.openRepoIds);
      if (idSet.has(repoId)) {
        return { isOpen: true, windowLabel: null };
      }
    }
  }

  const candidateKeys: string[] = [];
  if (target.worktreePath && target.worktreePath.trim().length > 0) {
    candidateKeys.push(normalizeBookmarkPathKey(target.worktreePath, platform));
  }
  if (
    target.canonicalGitDirPath &&
    target.canonicalGitDirPath.trim().length > 0
  ) {
    candidateKeys.push(
      normalizeBookmarkPathKey(target.canonicalGitDirPath, platform),
    );
  }

  if (candidateKeys.length > 0) {
    if (
      openState.activeWorktreePath &&
      openState.activeWorktreePath.trim().length > 0
    ) {
      const activeKey = normalizeBookmarkPathKey(
        openState.activeWorktreePath,
        platform,
      );
      if (candidateKeys.includes(activeKey)) {
        return { isOpen: true, windowLabel: null };
      }
    }
    if (openState.openRepoPaths) {
      const pathKeys = new Set<string>();
      for (const p of openState.openRepoPaths) {
        if (p.trim().length > 0) {
          pathKeys.add(normalizeBookmarkPathKey(p, platform));
        }
      }
      for (const key of candidateKeys) {
        if (pathKeys.has(key)) {
          return { isOpen: true, windowLabel: null };
        }
      }
    }
  }

  return { isOpen: false, windowLabel: null };
}
