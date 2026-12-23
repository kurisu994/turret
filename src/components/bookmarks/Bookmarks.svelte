<script module lang="ts">
  // 书签管理器纯逻辑模型、分组构建、摘要转换、IPC 控制器与防假书签护栏（供 Bookmarks.svelte 与单元测试共用）
  import {
    getIpcTransportAdapter,
    isTauriRuntime,
    normalizeCommandError,
    type CommandError,
  } from '$lib/ipc';
  import {
    bookmarksList,
    bookmarksMutate,
    repoInit,
    repoListRefs,
    validateBookmarkMutationRequest,
    validateInitRepoRequest,
    windowFocusOrOpenRepo,
    type BookmarkEntry,
    type BookmarkFolder,
    type BookmarkMutationRequest,
    type BookmarkRepoSummary,
    type BookmarkStoreSnapshot,
    type InitRepoRequest,
    type InitRepoResponse,
    type ListRefsRequest,
    type RecentRepoEntry,
    type RefTreeSnapshot,
    type WindowFocusRequest,
    type WindowFocusResponse,
  } from '$lib/ipc_m11';

  /** 默认空书签存储快照常量（不可变结构参考） */
  export const EMPTY_BOOKMARK_STORE_SNAPSHOT: Readonly<BookmarkStoreSnapshot> =
    Object.freeze({
      schemaVersion: 1,
      folders: [],
      bookmarks: [],
      recents: [],
    });

  /** 触发 Clone 入口时向外部（如 11D.1 CloneDialog）传递的上下文载荷 */
  export interface BookmarksCloneRequest {
    folderId: string | null;
    suggestedTargetPath: string | null;
  }

  /** 打开或聚焦仓库的结构化执行结果（明确区分聚焦已有原窗与新开窗口） */
  export interface BookmarksOpenRepoResult {
    ok: boolean;
    response: WindowFocusResponse | null;
    /** 是否命中已打开的同仓窗口并仅聚焦原窗（outcome === 'FocusedExisting'） */
    focusedExistingWindow: boolean;
    /** 是否新开了独立仓库窗口（outcome === 'OpenedNew'） */
    openedNewWindow: boolean;
    /** 是否因同仓正在并发打开中被保留位合并（outcome === 'ReservedConcurrent'） */
    reservedConcurrent: boolean;
    error: CommandError | null;
  }

  /** 初始化新仓库表单入参 */
  export interface BookmarksInitRepoInput {
    targetPath: string;
    defaultBranch?: string | null;
    bookmarkName?: string | null;
    folderId?: string | null;
    /** 初始化成功后是否自动登记为书签（默认 true） */
    addToBookmarks?: boolean;
    /** 初始化成功后是否立即聚焦或打开仓库窗口（默认 false） */
    openAfterInit?: boolean;
  }

  /** 初始化新仓库结构化执行结果 */
  export interface BookmarksInitRepoResult {
    ok: boolean;
    initResponse: InitRepoResponse | null;
    bookmarkAdded: boolean;
    openResult: BookmarksOpenRepoResult | null;
    snapshot: BookmarkStoreSnapshot | null;
    error: CommandError | null;
  }

  /** 书签读写或刷新通用结果 */
  export interface BookmarksActionResult<T = BookmarkStoreSnapshot> {
    ok: boolean;
    data: T | null;
    error: CommandError | null;
    stale?: boolean;
  }

  /** 折叠态与层级展开后的单个文件夹分组视图 */
  export interface BookmarkFolderTreeGroup {
    folder: BookmarkFolder;
    depth: number;
    collapsed: boolean;
    bookmarks: BookmarkEntry[];
    totalBookmarkCount: number;
  }

  /** 书签按文件夹分组后的完整展示结构 */
  export interface BookmarksGroupedView {
    ungrouped: BookmarkEntry[];
    folders: BookmarkFolderTreeGroup[];
  }

  /** 书签摘要刷新选项 */
  export interface BookmarksRefreshSummaryOptions {
    /** 仅刷新指定书签 ID；省略时刷新全部书签 */
    bookmarkIds?: readonly string[];
    /** 对指定书签且已知 repoId 时优先调用 repoListRefs 按需刷新（默认 true） */
    preferListRefs?: boolean;
  }

  /** 可注入的书签与窗口 IPC 依赖接口（默认直连 $lib/ipc_m11 冻结命令） */
  export interface BookmarksIpcDeps {
    listBookmarks?: () => Promise<BookmarkStoreSnapshot>;
    mutateBookmarks?: (
      request: BookmarkMutationRequest,
    ) => Promise<BookmarkStoreSnapshot>;
    focusOrOpenRepo?: (
      request: WindowFocusRequest,
    ) => Promise<WindowFocusResponse>;
    initRepo?: (request: InitRepoRequest) => Promise<InitRepoResponse>;
    listRefs?: (request: ListRefsRequest) => Promise<RefTreeSnapshot>;
  }

  /** 窗口打开态匹配输入（用于标记「已打开 · 聚焦窗口」） */
  export interface OpenWindowMatchState {
    activeRepoId?: string | null;
    activeWorktreePath?: string | null;
    openRepoIds?: readonly string[] | ReadonlySet<string>;
    openRepoPaths?: readonly string[] | ReadonlySet<string>;
    openWindowsByRepoId?: Readonly<Record<string, string>>;
  }

  /** 仓库窗口打开态判定结果 */
  export interface RepoOpenWindowStatus {
    isOpen: boolean;
    windowLabel: string | null;
  }

  /** 书签管理器控制器状态快照 */
  export interface BookmarksControllerState {
    snapshot: BookmarkStoreSnapshot;
    loaded: boolean;
    loading: boolean;
    refreshingSummaries: boolean;
    mutating: boolean;
    openingPath: string | null;
    initializing: boolean;
    collapsedFolderIds: readonly string[];
    lastError: CommandError | null;
    lastNotice: string | null;
    lastFocusedResult: BookmarksOpenRepoResult | null;
    knownOpenRepoIds: readonly string[];
    knownOpenPaths: readonly string[];
    knownWindowsByRepoId: Readonly<Record<string, string>>;
    disposed: boolean;
  }

  /** 创建书签管理器控制器的选项 */
  export interface BookmarksControllerOptions extends BookmarksIpcDeps {
    initialSnapshot?: BookmarkStoreSnapshot | null;
    initialCollapsedFolderIds?: readonly string[];
    openRepoIds?: readonly string[] | ReadonlySet<string>;
    openRepoPaths?: readonly string[] | ReadonlySet<string>;
    openWindowsByRepoId?: Readonly<Record<string, string>>;
    preferredWindowLabel?: string | null;
    now?: () => number;
    onSnapshotChange?: (snapshot: BookmarkStoreSnapshot) => void;
    onRepoOpened?: (result: BookmarksOpenRepoResult) => void;
    onRepoInitialized?: (response: InitRepoResponse) => void;
    onRequestClone?: (request: BookmarksCloneRequest) => void;
  }

  /** 书签管理器无头控制器接口（供 Bookmarks.svelte 生产运行与 11B.1 单测共用） */
  export interface BookmarksController {
    getState(): BookmarksControllerState;
    subscribe(listener: (state: BookmarksControllerState) => void): () => void;
    setExternalSnapshot(snapshot: BookmarkStoreSnapshot): void;
    setOpenWindowInfo(info: OpenWindowMatchState): void;
    isFolderCollapsed(folderId: string): boolean;
    toggleFolderCollapsed(folderId: string): boolean;
    setFolderCollapsed(folderId: string, collapsed: boolean): void;
    refreshBookmarks(): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
    refreshSummaries(
      options?: BookmarksRefreshSummaryOptions,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
    createFolder(
      name: string,
      parentId?: string | null,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
    renameFolder(
      folderId: string,
      name: string,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
    removeFolder(
      folderId: string,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
    addBookmark(input: {
      name?: string;
      worktreePath: string;
      folderId?: string | null;
    }): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
    updateBookmark(input: {
      bookmarkId: string;
      name: string;
      folderId: string | null;
    }): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
    removeBookmark(
      bookmarkId: string,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
    pinBookmark(
      bookmarkId: string,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
    reorderBookmarks(
      folderIds: string[],
      bookmarkIds: string[],
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>>;
    openRepo(
      path: string,
      preferredWindowLabel?: string | null,
    ): Promise<BookmarksOpenRepoResult>;
    initRepo(input: BookmarksInitRepoInput): Promise<BookmarksInitRepoResult>;
    requestClone(request?: Partial<BookmarksCloneRequest>): void;
    clearFeedback(): void;
    dispose(): void;
  }

  /** Bookmarks.svelte 对外公开的 Svelte 5 $props() 接口 */
  export interface BookmarksProps extends BookmarksIpcDeps {
    /** 外部受控书签存储快照（省略时由组件内部状态与 IPC 管理） */
    snapshot?: BookmarkStoreSnapshot | null;
    /** 可注入外部控制器实例，便于父组件或测试共享生命周期 */
    controller?: BookmarksController;
    /** 挂载后是否自动拉取书签列表（默认 true；激活时始终刷新权威快照，外部初始快照仅作首帧过渡） */
    autoLoad?: boolean;
    /** 面板当前是否处于激活可见态（默认 true；每次激活且 autoLoad=true 时主动刷新权威快照） */
    active?: boolean;
    /** 控件 ID 前缀（避免同页多实例 ID 冲突） */
    idPrefix?: string;
    /** 当前活动窗口绑定的仓库 ID */
    activeRepoId?: string | null;
    /** 当前活动窗口绑定的工作区路径 */
    activeWorktreePath?: string | null;
    /** 所有已打开窗口的仓库 ID 集合 */
    openRepoIds?: readonly string[] | ReadonlySet<string>;
    /** 所有已打开窗口的规范工作区或 gitdir 路径集合 */
    openRepoPaths?: readonly string[] | ReadonlySet<string>;
    /** 已打开仓库 ID 到窗口标签的映射表 */
    openWindowsByRepoId?: Readonly<Record<string, string>>;
    /** 传递给 windowFocusOrOpenRepo 的偏好窗口标签（默认 null，交由后端自动聚焦或新开窗口） */
    preferredWindowLabel?: string | null;
    /** 初始折叠的文件夹 ID 列表 */
    initialCollapsedFolderIds?: readonly string[];
    /** 书签快照更新后的回调 */
    onSnapshotChange?: (snapshot: BookmarkStoreSnapshot) => void;
    /** 点击仓库并完成 windowFocusOrOpenRepo 后的回调 */
    onOpenRepo?: (result: BookmarksOpenRepoResult) => void;
    /** Init 新仓库完成后的回调 */
    onRepoInitialized?: (response: InitRepoResponse) => void;
    /** 点击 Clone 仓库入口时的回调（为 11D.1 CloneDialog 预留接点） */
    onRequestClone?: (request: BookmarksCloneRequest) => void;
  }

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

  /** 统一归一化比较用的路径键（统一 `/` 分隔符并剥除非根目录尾随斜杠，绝不改动传给后端的原始路径） */
  export function normalizeBookmarkPathKey(rawPath: string): string {
    const replaced = rawPath.replace(/\\/g, '/');
    if (replaced === '/' || /^[A-Za-z]:\/$/.test(replaced)) {
      return replaced;
    }
    return replaced.replace(/\/+$/, '');
  }

  /** 从本地仓库工作区路径提取默认展示名称 */
  export function deriveDefaultBookmarkName(worktreePath: string): string {
    const normalized = normalizeBookmarkPathKey(worktreePath.trim());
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
  function containsControlChar(value: string): boolean {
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
      candidateKeys.push(normalizeBookmarkPathKey(target.worktreePath));
    }
    if (
      target.canonicalGitDirPath &&
      target.canonicalGitDirPath.trim().length > 0
    ) {
      candidateKeys.push(normalizeBookmarkPathKey(target.canonicalGitDirPath));
    }

    if (candidateKeys.length > 0) {
      if (
        openState.activeWorktreePath &&
        openState.activeWorktreePath.trim().length > 0
      ) {
        const activeKey = normalizeBookmarkPathKey(openState.activeWorktreePath);
        if (candidateKeys.includes(activeKey)) {
          return { isOpen: true, windowLabel: null };
        }
      }
      if (openState.openRepoPaths) {
        const pathKeys = new Set<string>();
        for (const p of openState.openRepoPaths) {
          if (p.trim().length > 0) {
            pathKeys.add(normalizeBookmarkPathKey(p));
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

  /**
   * 创建书签与多仓管理无头控制器：
   * - 全部书签/文件夹 CRUD 仅在后端 `bookmarksMutate` 成功后落定状态，失败绝不写入假书签；
   * - 维护单调刷新与变更版本号，自动丢弃迟到旧刷新响应，防止覆盖更新后的书签列表；
   * - 点击打开仓库经 `windowFocusOrOpenRepo` 聚焦已有原窗或新开窗口，并发点击同路径自动合并防重；
   * - 支持全量 `refreshBookmarks()` 与按需 `refreshSummaries()`（可针对已打开仓库经 `repoListRefs` 刷新差值与脏状态）。
   */
  export function createBookmarksController(
    options: BookmarksControllerOptions = {},
  ): BookmarksController {
    const listBookmarksFn = options.listBookmarks ?? bookmarksList;
    const mutateBookmarksFn = options.mutateBookmarks ?? bookmarksMutate;
    const focusOrOpenRepoFn = options.focusOrOpenRepo ?? windowFocusOrOpenRepo;
    const initRepoFn = options.initRepo ?? repoInit;
    const listRefsFn = options.listRefs ?? repoListRefs;
    const nowFn = options.now ?? (() => Date.now());
    const defaultPreferredWindowLabel = options.preferredWindowLabel ?? null;

    let snapshot: BookmarkStoreSnapshot = options.initialSnapshot
      ? cloneBookmarkStoreSnapshot(options.initialSnapshot)
      : cloneBookmarkStoreSnapshot(EMPTY_BOOKMARK_STORE_SNAPSHOT);
    let loaded = options.initialSnapshot !== undefined && options.initialSnapshot !== null;
    let loading = false;
    let refreshingSummaries = false;
    let mutating = false;
    let openingPath: string | null = null;
    let initializing = false;
    let lastError: CommandError | null = null;
    let lastNotice: string | null = null;
    let lastFocusedResult: BookmarksOpenRepoResult | null = null;
    let disposed = false;

    const collapsedFolderIds = new Set<string>(
      options.initialCollapsedFolderIds ?? [],
    );
    const knownOpenRepoIds = new Set<string>(options.openRepoIds ?? []);
    const knownOpenPaths = new Set<string>();
    for (const p of options.openRepoPaths ?? []) {
      if (p.trim().length > 0) {
        knownOpenPaths.add(normalizeBookmarkPathKey(p));
      }
    }
    const knownWindowsByRepoId = new Map<string, string>(
      Object.entries(options.openWindowsByRepoId ?? {}),
    );

    const inFlightOpenKeys = new Set<string>();
    const listeners = new Set<(state: BookmarksControllerState) => void>();

    let mutationVersion = 0;
    let readOrderSeq = 0;
    let lastCommittedReadSeq = 0;
    let loadBookmarksSeq = 0;
    let activeLoadBookmarksToken: number | null = null;
    let summaryRefreshSeq = 0;
    let activeSummaryRefreshToken: number | null = null;
    let inFlightMutations = 0;
    let requestCounter = 0;

    /** 作废此前在途的列表加载与摘要刷新并立即释放忙碌态，防止刷新后立刻置顶/编辑导致按钮永久禁用（R1-P2-01） */
    function invalidateInFlightRefreshes(): void {
      activeLoadBookmarksToken = null;
      activeSummaryRefreshToken = null;
      loading = false;
      refreshingSummaries = false;
    }

    function nextRequestId(prefix: string): string {
      requestCounter += 1;
      return `${prefix}-${nowFn()}-${requestCounter}`;
    }

    function getState(): BookmarksControllerState {
      const windowsRecord: Record<string, string> = {};
      for (const [repoId, label] of knownWindowsByRepoId.entries()) {
        windowsRecord[repoId] = label;
      }
      return {
        snapshot: cloneBookmarkStoreSnapshot(snapshot),
        loaded,
        loading,
        refreshingSummaries,
        mutating,
        openingPath,
        initializing,
        collapsedFolderIds: Array.from(collapsedFolderIds),
        lastError,
        lastNotice,
        lastFocusedResult,
        knownOpenRepoIds: Array.from(knownOpenRepoIds),
        knownOpenPaths: Array.from(knownOpenPaths),
        knownWindowsByRepoId: windowsRecord,
        disposed,
      };
    }

    function emit(): void {
      if (disposed) {
        return;
      }
      const current = getState();
      for (const listener of listeners) {
        listener(current);
      }
    }

    function commitSnapshot(next: BookmarkStoreSnapshot): void {
      snapshot = cloneBookmarkStoreSnapshot(next);
      loaded = true;
      // 自动清理已不存在文件夹的折叠记录
      const validFolderIds = new Set(snapshot.folders.map((f) => f.id));
      for (const id of Array.from(collapsedFolderIds)) {
        if (!validFolderIds.has(id)) {
          collapsedFolderIds.delete(id);
        }
      }
      options.onSnapshotChange?.(cloneBookmarkStoreSnapshot(snapshot));
    }

    function subscribe(
      listener: (state: BookmarksControllerState) => void,
    ): () => void {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    }

    function setExternalSnapshot(next: BookmarkStoreSnapshot): void {
      if (disposed) {
        return;
      }
      mutationVersion += 1;
      readOrderSeq += 1;
      lastCommittedReadSeq = readOrderSeq;
      invalidateInFlightRefreshes();
      snapshot = cloneBookmarkStoreSnapshot(next);
      loaded = true;
      emit();
    }

    function setOpenWindowInfo(info: OpenWindowMatchState): void {
      if (disposed) {
        return;
      }
      const hasExternalIds = info.openRepoIds !== undefined;
      const hasExternalWindows = info.openWindowsByRepoId !== undefined;
      if (hasExternalIds || hasExternalWindows) {
        knownOpenRepoIds.clear();
      }
      if (info.openRepoIds !== undefined) {
        for (const id of info.openRepoIds) {
          if (id.trim().length > 0) {
            knownOpenRepoIds.add(id.trim());
          }
        }
      }
      if (info.openWindowsByRepoId !== undefined) {
        knownWindowsByRepoId.clear();
        for (const [repoId, label] of Object.entries(info.openWindowsByRepoId)) {
          if (repoId.trim().length > 0 && label.trim().length > 0) {
            knownWindowsByRepoId.set(repoId.trim(), label.trim());
            knownOpenRepoIds.add(repoId.trim());
          }
        }
      }
      if (info.activeRepoId && info.activeRepoId.trim().length > 0) {
        knownOpenRepoIds.add(info.activeRepoId.trim());
      }
      if (info.openRepoPaths !== undefined) {
        knownOpenPaths.clear();
        for (const p of info.openRepoPaths) {
          if (p.trim().length > 0) {
            knownOpenPaths.add(normalizeBookmarkPathKey(p));
          }
        }
      }
      if (info.activeWorktreePath && info.activeWorktreePath.trim().length > 0) {
        knownOpenPaths.add(normalizeBookmarkPathKey(info.activeWorktreePath));
      }
      emit();
    }

    function isFolderCollapsed(folderId: string): boolean {
      return collapsedFolderIds.has(folderId);
    }

    function setFolderCollapsed(folderId: string, collapsed: boolean): void {
      if (disposed) {
        return;
      }
      if (collapsed) {
        collapsedFolderIds.add(folderId);
      } else {
        collapsedFolderIds.delete(folderId);
      }
      emit();
    }

    function toggleFolderCollapsed(folderId: string): boolean {
      const next = !collapsedFolderIds.has(folderId);
      setFolderCollapsed(folderId, next);
      return next;
    }

    async function refreshBookmarks(): Promise<
      BookmarksActionResult<BookmarkStoreSnapshot>
    > {
      if (disposed) {
        return { ok: false, data: null, error: null, stale: true };
      }
      const myLoadToken = ++loadBookmarksSeq;
      const myReadSeq = ++readOrderSeq;
      const startMutationVer = mutationVersion;
      activeLoadBookmarksToken = myLoadToken;
      loading = true;
      lastError = null;
      emit();

      const releaseLoadOwnership = (): boolean => {
        if (activeLoadBookmarksToken === myLoadToken) {
          activeLoadBookmarksToken = null;
          loading = false;
          return true;
        }
        return false;
      };

      const isLoadStale = (): boolean =>
        activeLoadBookmarksToken !== myLoadToken ||
        mutationVersion !== startMutationVer ||
        myReadSeq < lastCommittedReadSeq;

      try {
        const fresh = await listBookmarksFn();
        if (disposed) {
          releaseLoadOwnership();
          return { ok: false, data: null, error: null, stale: true };
        }
        if (isLoadStale()) {
          if (releaseLoadOwnership()) {
            emit();
          }
          return { ok: false, data: null, error: null, stale: true };
        }
        lastCommittedReadSeq = myReadSeq;
        releaseLoadOwnership();
        commitSnapshot(fresh);
        emit();
        return {
          ok: true,
          data: cloneBookmarkStoreSnapshot(snapshot),
          error: null,
        };
      } catch (err) {
        if (disposed) {
          releaseLoadOwnership();
          return { ok: false, data: null, error: null, stale: true };
        }
        if (isLoadStale()) {
          if (releaseLoadOwnership()) {
            emit();
          }
          return { ok: false, data: null, error: null, stale: true };
        }
        const normalized = sanitizeBookmarkError(normalizeCommandError(err));
        releaseLoadOwnership();
        lastError = normalized;
        emit();
        return { ok: false, data: null, error: normalized };
      }
    }

    async function refreshSummaries(
      refreshOptions?: BookmarksRefreshSummaryOptions,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
      if (disposed) {
        return { ok: false, data: null, error: null, stale: true };
      }
      const mySummaryToken = ++summaryRefreshSeq;
      const myReadSeq = ++readOrderSeq;
      const startMutationVer = mutationVersion;
      const targetIds =
        refreshOptions?.bookmarkIds && refreshOptions.bookmarkIds.length > 0
          ? Array.from(new Set(refreshOptions.bookmarkIds))
          : null;
      const preferListRefs = refreshOptions?.preferListRefs ?? true;

      activeSummaryRefreshToken = mySummaryToken;
      refreshingSummaries = true;
      lastError = null;
      emit();

      const releaseSummaryOwnership = (): boolean => {
        if (activeSummaryRefreshToken === mySummaryToken) {
          activeSummaryRefreshToken = null;
          refreshingSummaries = false;
          return true;
        }
        return false;
      };

      const isSummaryStale = (): boolean =>
        activeSummaryRefreshToken !== mySummaryToken ||
        mutationVersion !== startMutationVer ||
        myReadSeq < lastCommittedReadSeq;

      try {
        // 针对特定书签按需刷新：优先使用 repoListRefs（存在 repoId 时），缺省或未打开时回退 bookmarksList
        if (targetIds !== null && preferListRefs) {
          const targetSet = new Set(targetIds);
          const targetedEntries = snapshot.bookmarks.filter((entry) =>
            targetSet.has(entry.id),
          );
          if (targetedEntries.length === 0) {
            releaseSummaryOwnership();
            emit();
            return {
              ok: true,
              data: cloneBookmarkStoreSnapshot(snapshot),
              error: null,
            };
          }

          const updatedSummaryByBookmarkId = new Map<
            string,
            BookmarkRepoSummary | null
          >();
          const needsFallbackIds = new Set<string>();
          let firstRefError: CommandError | null = null;

          const refQueries: Array<
            Promise<{
              bookmarkId: string;
              summary: BookmarkRepoSummary | null;
              error: CommandError | null;
            }>
          > = [];

          for (const entry of targetedEntries) {
            const repoId = entry.summary?.repoId ?? null;
            if (repoId !== null && repoId.trim().length > 0) {
              refQueries.push(
                listRefsFn({ repoId })
                  .then((refTree) => ({
                    bookmarkId: entry.id,
                    summary: buildBookmarkSummaryFromRefTree(refTree),
                    error: null,
                  }))
                  .catch((err) => ({
                    bookmarkId: entry.id,
                    summary: null,
                    error: sanitizeBookmarkError(normalizeCommandError(err)),
                  })),
              );
            } else {
              needsFallbackIds.add(entry.id);
            }
          }

          if (refQueries.length > 0) {
            const refResults = await Promise.all(refQueries);
            for (const item of refResults) {
              if (item.error === null && item.summary !== null) {
                updatedSummaryByBookmarkId.set(item.bookmarkId, item.summary);
              } else {
                if (firstRefError === null && item.error !== null) {
                  firstRefError = item.error;
                }
                needsFallbackIds.add(item.bookmarkId);
              }
            }
          }

          let fallbackError: CommandError | null = null;
          if (needsFallbackIds.size > 0) {
            try {
              const fresh = await listBookmarksFn();
              for (const freshBm of fresh.bookmarks) {
                if (needsFallbackIds.has(freshBm.id)) {
                  updatedSummaryByBookmarkId.set(
                    freshBm.id,
                    freshBm.summary ? { ...freshBm.summary } : null,
                  );
                }
              }
            } catch (err) {
              fallbackError = sanitizeBookmarkError(normalizeCommandError(err));
            }
          }

          if (disposed) {
            releaseSummaryOwnership();
            return { ok: false, data: null, error: null, stale: true };
          }

          if (isSummaryStale()) {
            if (releaseSummaryOwnership()) {
              emit();
            }
            return { ok: false, data: null, error: null, stale: true };
          }

          if (updatedSummaryByBookmarkId.size === 0) {
            const finalErr = fallbackError ?? firstRefError;
            releaseSummaryOwnership();
            lastError = finalErr;
            emit();
            return { ok: false, data: null, error: finalErr };
          }

          // 仅更新既有书签的 summary，绝不凭空写入假书签
          const nextSnapshot: BookmarkStoreSnapshot = {
            ...cloneBookmarkStoreSnapshot(snapshot),
            bookmarks: snapshot.bookmarks.map((entry) => {
              if (!updatedSummaryByBookmarkId.has(entry.id)) {
                return {
                  ...entry,
                  summary: entry.summary ? { ...entry.summary } : null,
                };
              }
              const nextSummary = updatedSummaryByBookmarkId.get(entry.id) ?? null;
              return {
                ...entry,
                summary: nextSummary ? { ...nextSummary } : null,
              };
            }),
          };

          lastCommittedReadSeq = myReadSeq;
          releaseSummaryOwnership();
          commitSnapshot(nextSnapshot);
          lastError = fallbackError;
          lastNotice = '书签工作区摘要与差值已刷新。';
          emit();
          return {
            ok: fallbackError === null,
            data: cloneBookmarkStoreSnapshot(snapshot),
            error: fallbackError,
          };
        }

        // 全量刷新：经 bookmarksList 统一重算全部书签的分支、差值、脏状态与上次 Fetch 时间
        const fresh = await listBookmarksFn();
        if (disposed) {
          releaseSummaryOwnership();
          return { ok: false, data: null, error: null, stale: true };
        }
        if (isSummaryStale()) {
          if (releaseSummaryOwnership()) {
            emit();
          }
          return { ok: false, data: null, error: null, stale: true };
        }
        lastCommittedReadSeq = myReadSeq;
        releaseSummaryOwnership();
        commitSnapshot(fresh);
        lastNotice = '全部书签差值与状态摘要已刷新。';
        emit();
        return {
          ok: true,
          data: cloneBookmarkStoreSnapshot(snapshot),
          error: null,
        };
      } catch (err) {
        if (disposed) {
          releaseSummaryOwnership();
          return { ok: false, data: null, error: null, stale: true };
        }
        if (isSummaryStale()) {
          if (releaseSummaryOwnership()) {
            emit();
          }
          return { ok: false, data: null, error: null, stale: true };
        }
        const normalized = sanitizeBookmarkError(normalizeCommandError(err));
        releaseSummaryOwnership();
        lastError = normalized;
        emit();
        return { ok: false, data: null, error: normalized };
      }
    }

    async function runMutation(
      request: BookmarkMutationRequest,
      successNotice?: string,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
      if (disposed) {
        return { ok: false, data: null, error: null, stale: true };
      }
      const validation = validateBookmarkMutationRequest(request);
      if (!validation.ok) {
        const err: CommandError = {
          code: 'InvalidInput',
          message: validation.errors.join('；'),
          retryable: false,
          details: { errors: validation.errors, kind: request.kind },
        };
        lastError = err;
        emit();
        return { ok: false, data: null, error: err };
      }

      // 写前绝不做乐观插入假书签，严格等待后端持久化成功返回权威快照；
      // 立即作废并释放此前在途的列表加载与摘要刷新忙碌态（R1-P2-01）
      mutationVersion += 1;
      invalidateInFlightRefreshes();
      inFlightMutations += 1;
      mutating = true;
      lastError = null;
      emit();

      let mutationSettled = false;
      const settleMutation = (): void => {
        if (mutationSettled) {
          return;
        }
        mutationSettled = true;
        inFlightMutations = Math.max(0, inFlightMutations - 1);
        mutating = inFlightMutations > 0;
      };

      try {
        const next = await mutateBookmarksFn(request);
        if (disposed) {
          settleMutation();
          return { ok: false, data: null, error: null, stale: true };
        }
        mutationVersion += 1;
        readOrderSeq += 1;
        lastCommittedReadSeq = readOrderSeq;
        invalidateInFlightRefreshes();
        settleMutation();
        commitSnapshot(next);
        if (successNotice) {
          lastNotice = successNotice;
        }
        emit();
        return {
          ok: true,
          data: cloneBookmarkStoreSnapshot(snapshot),
          error: null,
        };
      } catch (err) {
        if (disposed) {
          settleMutation();
          return { ok: false, data: null, error: null, stale: true };
        }
        const normalized = sanitizeBookmarkError(normalizeCommandError(err));
        settleMutation();
        lastError = normalized;
        emit();
        return { ok: false, data: null, error: normalized };
      } finally {
        settleMutation();
      }
    }

    async function createFolder(
      name: string,
      parentId: string | null = null,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
      return await runMutation(
        {
          kind: 'createFolder',
          name: name.trim(),
          parentId: parentId && parentId.trim().length > 0 ? parentId.trim() : null,
        },
        `已创建书签文件夹「${name.trim()}」。`,
      );
    }

    async function renameFolder(
      folderId: string,
      name: string,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
      return await runMutation(
        {
          kind: 'renameFolder',
          folderId: folderId.trim(),
          name: name.trim(),
        },
        `已重命名文件夹为「${name.trim()}」。`,
      );
    }

    async function removeFolder(
      folderId: string,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
      return await runMutation(
        {
          kind: 'removeFolder',
          folderId: folderId.trim(),
        },
        '已删除书签文件夹（原有子书签已自动移至上级）。',
      );
    }

    async function addBookmark(input: {
      name?: string;
      worktreePath: string;
      folderId?: string | null;
    }): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
      const rawPath = input.worktreePath;
      if (rawPath.trim().length === 0 || containsControlChar(rawPath)) {
        const err: CommandError = {
          code: 'InvalidInput',
          message: '请输入有效的本地 Git 仓库路径（非空且不含控制字符）。',
          retryable: false,
          details: { field: 'worktreePath' },
        };
        lastError = err;
        emit();
        return { ok: false, data: null, error: err };
      }

      const resolvedName =
        input.name !== undefined && input.name.trim().length > 0
          ? input.name.trim()
          : deriveDefaultBookmarkName(rawPath);

      return await runMutation(
        {
          kind: 'addBookmark',
          name: resolvedName,
          worktreePath: rawPath,
          folderId:
            input.folderId && input.folderId.trim().length > 0
              ? input.folderId.trim()
              : null,
        },
        `已添加书签「${resolvedName}」。`,
      );
    }

    async function updateBookmark(input: {
      bookmarkId: string;
      name: string;
      folderId: string | null;
    }): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
      return await runMutation(
        {
          kind: 'updateBookmark',
          bookmarkId: input.bookmarkId.trim(),
          name: input.name.trim(),
          folderId:
            input.folderId && input.folderId.trim().length > 0
              ? input.folderId.trim()
              : null,
        },
        `已更新书签「${input.name.trim()}」。`,
      );
    }

    async function removeBookmark(
      bookmarkId: string,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
      return await runMutation(
        {
          kind: 'removeBookmark',
          bookmarkId: bookmarkId.trim(),
        },
        '已移除书签。',
      );
    }

    async function pinBookmark(
      bookmarkId: string,
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
      const nextOrder = buildPinnedBookmarkOrder(snapshot.bookmarks, bookmarkId);
      if (nextOrder === null) {
        const err: CommandError = {
          code: 'InvalidInput',
          message: `未找到需要置顶的书签：${bookmarkId}`,
          retryable: false,
          details: { bookmarkId },
        };
        lastError = err;
        emit();
        return { ok: false, data: null, error: err };
      }
      return await runMutation(
        {
          kind: 'reorder',
          folderIds: [],
          bookmarkIds: nextOrder,
        },
        '已将书签置顶。',
      );
    }

    async function reorderBookmarks(
      folderIds: string[],
      bookmarkIds: string[],
    ): Promise<BookmarksActionResult<BookmarkStoreSnapshot>> {
      return await runMutation({
        kind: 'reorder',
        folderIds,
        bookmarkIds,
      });
    }

    async function openRepo(
      path: string,
      preferredWindowLabel: string | null = defaultPreferredWindowLabel,
    ): Promise<BookmarksOpenRepoResult> {
      if (disposed) {
        return {
          ok: false,
          response: null,
          focusedExistingWindow: false,
          openedNewWindow: false,
          reservedConcurrent: false,
          error: null,
        };
      }
      if (path.trim().length === 0 || containsControlChar(path)) {
        const err: CommandError = {
          code: 'InvalidInput',
          message: '仓库路径无效：路径不能为空且不得包含控制字符。',
          retryable: false,
          details: { field: 'path' },
        };
        lastError = err;
        emit();
        return {
          ok: false,
          response: null,
          focusedExistingWindow: false,
          openedNewWindow: false,
          reservedConcurrent: false,
          error: err,
        };
      }

      const dedupKey = normalizeBookmarkPathKey(path);
      if (inFlightOpenKeys.has(dedupKey)) {
        return {
          ok: true,
          response: null,
          focusedExistingWindow: false,
          openedNewWindow: false,
          reservedConcurrent: true,
          error: null,
        };
      }

      inFlightOpenKeys.add(dedupKey);
      openingPath = path;
      lastError = null;
      emit();

      try {
        const response = await focusOrOpenRepoFn({
          path,
          preferredWindowLabel,
          requestId: nextRequestId('bookmarks-open'),
        });
        if (disposed) {
          return {
            ok: false,
            response: null,
            focusedExistingWindow: false,
            openedNewWindow: false,
            reservedConcurrent: false,
            error: null,
          };
        }

        const focusedExistingWindow = response.outcome === 'FocusedExisting';
        const openedNewWindow = response.outcome === 'OpenedNew';
        const reservedConcurrent = response.outcome === 'ReservedConcurrent';

        // 仅确认已打开或聚焦既有窗口时记录本地打开映射，严格排除 ReservedConcurrent（R1-P2-03）
        if (focusedExistingWindow || openedNewWindow) {
          if (response.repoId.trim().length > 0) {
            knownOpenRepoIds.add(response.repoId.trim());
            if (response.windowLabel.trim().length > 0) {
              knownWindowsByRepoId.set(
                response.repoId.trim(),
                response.windowLabel.trim(),
              );
            }
          }
          if (response.canonicalWorktreePath.trim().length > 0) {
            knownOpenPaths.add(
              normalizeBookmarkPathKey(response.canonicalWorktreePath),
            );
          }
          if (response.canonicalGitDirPath.trim().length > 0) {
            knownOpenPaths.add(
              normalizeBookmarkPathKey(response.canonicalGitDirPath),
            );
          }
        }

        const result: BookmarksOpenRepoResult = {
          ok: true,
          response,
          focusedExistingWindow,
          openedNewWindow,
          reservedConcurrent,
          error: null,
        };
        lastFocusedResult = result;
        if (focusedExistingWindow) {
          lastNotice = `已聚焦已有仓库窗口（${response.windowLabel}）：${response.canonicalWorktreePath}`;
        } else if (openedNewWindow) {
          lastNotice = `已在新窗口（${response.windowLabel}）打开仓库：${response.canonicalWorktreePath}`;
        } else {
          lastNotice = `仓库正在窗口（${response.windowLabel}）打开中，已合并本次请求。`;
        }
        emit();
        options.onRepoOpened?.(result);
        return result;
      } catch (err) {
        if (disposed) {
          return {
            ok: false,
            response: null,
            focusedExistingWindow: false,
            openedNewWindow: false,
            reservedConcurrent: false,
            error: null,
          };
        }
        const normalized = sanitizeBookmarkError(normalizeCommandError(err));
        lastError = normalized;
        emit();
        return {
          ok: false,
          response: null,
          focusedExistingWindow: false,
          openedNewWindow: false,
          reservedConcurrent: false,
          error: normalized,
        };
      } finally {
        inFlightOpenKeys.delete(dedupKey);
        if (openingPath === path) {
          openingPath = null;
        }
        emit();
      }
    }

    async function initRepo(
      input: BookmarksInitRepoInput,
    ): Promise<BookmarksInitRepoResult> {
      if (disposed) {
        return {
          ok: false,
          initResponse: null,
          bookmarkAdded: false,
          openResult: null,
          snapshot: null,
          error: null,
        };
      }

      const normalizedBranch =
        input.defaultBranch !== undefined &&
        input.defaultBranch !== null &&
        input.defaultBranch.trim().length > 0
          ? input.defaultBranch.trim()
          : null;

      const initRequest: InitRepoRequest = {
        targetPath: input.targetPath,
        defaultBranch: normalizedBranch,
        operationId: nextRequestId('bookmarks-init'),
      };

      const validation = validateInitRepoRequest(initRequest);
      if (!validation.ok) {
        const err: CommandError = {
          code: 'InvalidInput',
          message: validation.errors.join('；'),
          retryable: false,
          details: { errors: validation.errors },
        };
        lastError = err;
        emit();
        return {
          ok: false,
          initResponse: null,
          bookmarkAdded: false,
          openResult: null,
          snapshot: null,
          error: err,
        };
      }

      initializing = true;
      lastError = null;
      emit();

      let initResponse: InitRepoResponse;
      try {
        initResponse = await initRepoFn(initRequest);
      } catch (err) {
        // Init 失败时严禁登记假书签或尝试打开仓库
        if (disposed) {
          return {
            ok: false,
            initResponse: null,
            bookmarkAdded: false,
            openResult: null,
            snapshot: null,
            error: null,
          };
        }
        const normalized = sanitizeBookmarkError(normalizeCommandError(err));
        initializing = false;
        lastError = normalized;
        emit();
        return {
          ok: false,
          initResponse: null,
          bookmarkAdded: false,
          openResult: null,
          snapshot: null,
          error: normalized,
        };
      }

      if (disposed) {
        return {
          ok: false,
          initResponse: null,
          bookmarkAdded: false,
          openResult: null,
          snapshot: null,
          error: null,
        };
      }

      initializing = false;
      options.onRepoInitialized?.(initResponse);

      let bookmarkAdded = false;
      let secondaryError: CommandError | null = null;
      const shouldAddBookmark = input.addToBookmarks ?? true;
      if (shouldAddBookmark) {
        const addRes = await addBookmark({
          name:
            input.bookmarkName && input.bookmarkName.trim().length > 0
              ? input.bookmarkName.trim()
              : deriveDefaultBookmarkName(initResponse.worktreePath),
          worktreePath: initResponse.worktreePath,
          folderId: input.folderId ?? null,
        });
        bookmarkAdded = addRes.ok;
        if (!addRes.ok) {
          secondaryError = addRes.error;
        }
      }

      let openResult: BookmarksOpenRepoResult | null = null;
      if (input.openAfterInit === true) {
        openResult = await openRepo(initResponse.worktreePath);
        if (!openResult.ok && secondaryError === null) {
          secondaryError = openResult.error;
        }
      }

      if (secondaryError === null) {
        lastNotice = `已初始化新仓库（默认分支 ${initResponse.defaultBranch}）：${initResponse.worktreePath}`;
      }
      emit();

      return {
        ok: true,
        initResponse,
        bookmarkAdded,
        openResult,
        snapshot: cloneBookmarkStoreSnapshot(snapshot),
        error: secondaryError,
      };
    }

    function requestClone(request?: Partial<BookmarksCloneRequest>): void {
      if (disposed) {
        return;
      }
      options.onRequestClone?.({
        folderId: request?.folderId ?? null,
        suggestedTargetPath: request?.suggestedTargetPath ?? null,
      });
    }

    function clearFeedback(): void {
      if (disposed) {
        return;
      }
      lastError = null;
      lastNotice = null;
      emit();
    }

    function dispose(): void {
      disposed = true;
      invalidateInFlightRefreshes();
      inFlightMutations = 0;
      mutating = false;
      initializing = false;
      openingPath = null;
      listeners.clear();
      inFlightOpenKeys.clear();
    }

    return {
      getState,
      subscribe,
      setExternalSnapshot,
      setOpenWindowInfo,
      isFolderCollapsed,
      toggleFolderCollapsed,
      setFolderCollapsed,
      refreshBookmarks,
      refreshSummaries,
      createFolder,
      renameFolder,
      removeFolder,
      addBookmark,
      updateBookmark,
      removeBookmark,
      pinBookmark,
      reorderBookmarks,
      openRepo,
      initRepo,
      requestClone,
      clearFeedback,
      dispose,
    };
  }
</script>

<script lang="ts">
  // 仓库书签启动台：支持文件夹分组管理、工作区状态摘要与差值刷新、最近仓库、添加/Init/Clone 入口与单仓单窗聚焦防重
  import { untrack } from 'svelte';

  let {
    snapshot = undefined,
    controller = undefined,
    autoLoad = true,
    active = true,
    idPrefix = 'bookmarks',
    activeRepoId = null,
    activeWorktreePath = null,
    openRepoIds = undefined,
    openRepoPaths = undefined,
    openWindowsByRepoId = undefined,
    preferredWindowLabel = null,
    initialCollapsedFolderIds = [],
    listBookmarks = undefined,
    mutateBookmarks = undefined,
    focusOrOpenRepo = undefined,
    initRepo = undefined,
    listRefs = undefined,
    onSnapshotChange = undefined,
    onOpenRepo = undefined,
    onRepoInitialized = undefined,
    onRequestClone = undefined,
  }: BookmarksProps = $props();

  const internalController = createBookmarksController({
    initialSnapshot: untrack(() => snapshot ?? null),
    initialCollapsedFolderIds: untrack(() => initialCollapsedFolderIds),
    openRepoIds: untrack(() => openRepoIds),
    openRepoPaths: untrack(() => openRepoPaths),
    openWindowsByRepoId: untrack(() => openWindowsByRepoId),
    preferredWindowLabel: untrack(() => preferredWindowLabel),
    listBookmarks: () => (listBookmarks ?? bookmarksList)(),
    mutateBookmarks: (req) => (mutateBookmarks ?? bookmarksMutate)(req),
    focusOrOpenRepo: (req) => (focusOrOpenRepo ?? windowFocusOrOpenRepo)(req),
    initRepo: (req) => (initRepo ?? repoInit)(req),
    listRefs: (req) => (listRefs ?? repoListRefs)(req),
    onSnapshotChange: (next) => onSnapshotChange?.(next),
    onRepoOpened: (res) => onOpenRepo?.(res),
    onRepoInitialized: (res) => onRepoInitialized?.(res),
    onRequestClone: (req) => onRequestClone?.(req),
  });

  const activeController = $derived<BookmarksController>(
    controller ?? internalController,
  );

  let stateTick = $state<number>(0);
  let filterQuery = $state<string>('');
  let activePanel = $state<'none' | 'add' | 'init' | 'folder'>('none');

  // 添加已有仓库表单状态
  let addPath = $state<string>('');
  let addName = $state<string>('');
  let addFolderId = $state<string>('');

  // Init 新仓库表单状态
  let initPath = $state<string>('');
  let initDefaultBranch = $state<string>('main');
  let initBookmarkName = $state<string>('');
  let initFolderId = $state<string>('');
  let initAddToBookmarks = $state<boolean>(true);
  let initOpenAfter = $state<boolean>(true);

  // 新建文件夹表单状态
  let newFolderName = $state<string>('');
  let newFolderParentId = $state<string>('');

  // 行内编辑文件夹状态
  let editingFolderId = $state<string | null>(null);
  let editingFolderName = $state<string>('');

  // 行内编辑书签状态（重命名 + 移动文件夹）
  let editingBookmarkId = $state<string | null>(null);
  let editingBookmarkName = $state<string>('');
  let editingBookmarkFolderId = $state<string>('');

  // 订阅控制器状态变化以驱动视图同步，并在组件卸载时回收内部控制器
  $effect(() => {
    const ctrl = activeController;
    const unsubscribe = ctrl.subscribe(() => {
      untrack(() => {
        stateTick += 1;
      });
    });
    return () => {
      unsubscribe();
    };
  });

  $effect(() => {
    return () => {
      internalController.dispose();
    };
  });

  // 同步外部受控快照到控制器
  let lastSyncedExternalSnapshot: BookmarkStoreSnapshot | null | undefined =
    untrack(() => snapshot);
  $effect(() => {
    const ext = snapshot;
    if (ext !== undefined && ext !== null && ext !== lastSyncedExternalSnapshot) {
      lastSyncedExternalSnapshot = ext;
      untrack(() => {
        activeController.setExternalSnapshot(ext);
      });
    }
  });

  // 同步外部已知打开窗口集合到控制器
  $effect(() => {
    const nextOpenIds = openRepoIds;
    const nextOpenPaths = openRepoPaths;
    const nextWindows = openWindowsByRepoId;
    const nextActiveId = activeRepoId;
    const nextActivePath = activeWorktreePath;
    untrack(() => {
      activeController.setOpenWindowInfo({
        activeRepoId: nextActiveId,
        activeWorktreePath: nextActivePath,
        openRepoIds: nextOpenIds,
        openRepoPaths: nextOpenPaths,
        openWindowsByRepoId: nextWindows,
      });
    });
  });

  // 面板每次挂载或重新激活时刷新权威书签与最近记录快照（即使外部曾传入初始 snapshot 也不长期跳过刷新，R1-P2-03）
  let wasActive = false;
  let lastRefreshedController: BookmarksController | null = null;
  $effect(() => {
    const ctrl = activeController;
    const shouldAutoLoad = autoLoad;
    const isNowActive = active;
    if (!isNowActive) {
      wasActive = false;
      return;
    }
    if (!shouldAutoLoad) {
      wasActive = true;
      return;
    }
    const activatedNow = !wasActive || lastRefreshedController !== ctrl;
    if (!activatedNow) {
      return;
    }
    wasActive = true;
    lastRefreshedController = ctrl;

    const canFetchAuthoritative =
      listBookmarks !== undefined ||
      controller !== undefined ||
      isTauriRuntime() ||
      getIpcTransportAdapter() !== null;
    const shouldFetch = untrack(() => {
      if (canFetchAuthoritative) {
        return true;
      }
      return !ctrl.getState().loaded;
    });
    if (shouldFetch) {
      void ctrl.refreshBookmarks();
    }
  });

  const controllerState = $derived.by<BookmarksControllerState>(() => {
    void stateTick;
    return activeController.getState();
  });

  const currentSnapshot = $derived<BookmarkStoreSnapshot>(
    controllerState.snapshot,
  );

  // 当父壳传入外部窗口打开映射时以其为权威来源，不将陈旧本地累积记录合并回来（R1-P2-03）
  const hasExternalOpenWindowAuthority = $derived(
    openRepoIds !== undefined ||
      openRepoPaths !== undefined ||
      openWindowsByRepoId !== undefined,
  );

  const openWindowState = $derived.by<OpenWindowMatchState>(() => {
    const mergedRepoIds = new Set<string>(
      hasExternalOpenWindowAuthority ? [] : controllerState.knownOpenRepoIds,
    );
    if (activeRepoId && activeRepoId.trim().length > 0) {
      mergedRepoIds.add(activeRepoId.trim());
    }
    if (openRepoIds) {
      for (const id of openRepoIds) {
        if (id.trim().length > 0) {
          mergedRepoIds.add(id.trim());
        }
      }
    }
    if (openWindowsByRepoId) {
      for (const [id, label] of Object.entries(openWindowsByRepoId)) {
        if (id.trim().length > 0 && label.trim().length > 0) {
          mergedRepoIds.add(id.trim());
        }
      }
    }

    const mergedPaths = new Set<string>(
      hasExternalOpenWindowAuthority ? [] : controllerState.knownOpenPaths,
    );
    if (activeWorktreePath && activeWorktreePath.trim().length > 0) {
      mergedPaths.add(normalizeBookmarkPathKey(activeWorktreePath));
    }
    if (openRepoPaths) {
      for (const p of openRepoPaths) {
        if (p.trim().length > 0) {
          mergedPaths.add(normalizeBookmarkPathKey(p));
        }
      }
    }

    const mergedWindows: Record<string, string> = hasExternalOpenWindowAuthority
      ? { ...(openWindowsByRepoId ?? {}) }
      : { ...controllerState.knownWindowsByRepoId };

    return {
      activeRepoId,
      activeWorktreePath,
      openRepoIds: mergedRepoIds,
      openRepoPaths: mergedPaths,
      openWindowsByRepoId: mergedWindows,
    };
  });

  const filteredSnapshot = $derived.by<BookmarkStoreSnapshot>(() => {
    const q = filterQuery.trim().toLowerCase();
    if (q.length === 0) {
      return currentSnapshot;
    }
    return {
      ...currentSnapshot,
      bookmarks: currentSnapshot.bookmarks.filter((entry) => {
        const branch = formatHeadRefLabel(entry.summary?.headRef ?? null).toLowerCase();
        return (
          entry.name.toLowerCase().includes(q) ||
          entry.worktreePath.toLowerCase().includes(q) ||
          branch.includes(q)
        );
      }),
      recents: currentSnapshot.recents.filter(
        (recent) =>
          recent.displayName.toLowerCase().includes(q) ||
          recent.worktreePath.toLowerCase().includes(q),
      ),
    };
  });

  const groupedView = $derived<BookmarksGroupedView>(
    groupBookmarksByFolder(
      filteredSnapshot,
      controllerState.collapsedFolderIds,
    ),
  );

  const bookmarkedPathKeys = $derived.by<ReadonlySet<string>>(() => {
    const keys = new Set<string>();
    for (const entry of currentSnapshot.bookmarks) {
      keys.add(normalizeBookmarkPathKey(entry.canonicalGitDirPath));
      keys.add(normalizeBookmarkPathKey(entry.worktreePath));
    }
    return keys;
  });

  const sortedFolders = $derived<BookmarkFolder[]>(
    [...currentSnapshot.folders].sort((a, b) => a.sortOrder - b.sortOrder),
  );

  const filterInputId = $derived(`${idPrefix}-filter-input`);
  const addPathInputId = $derived(`${idPrefix}-add-path`);
  const addNameInputId = $derived(`${idPrefix}-add-name`);
  const addFolderSelectId = $derived(`${idPrefix}-add-folder`);
  const initPathInputId = $derived(`${idPrefix}-init-path`);
  const initBranchInputId = $derived(`${idPrefix}-init-branch`);
  const initNameInputId = $derived(`${idPrefix}-init-name`);
  const initFolderSelectId = $derived(`${idPrefix}-init-folder`);
  const initAddBookmarkId = $derived(`${idPrefix}-init-add-bookmark`);
  const initOpenAfterId = $derived(`${idPrefix}-init-open-after`);
  const newFolderNameInputId = $derived(`${idPrefix}-new-folder-name`);
  const newFolderParentSelectId = $derived(`${idPrefix}-new-folder-parent`);

  function togglePanel(panel: 'add' | 'init' | 'folder'): void {
    const nextPanel = activePanel === panel ? 'none' : panel;
    if (activePanel === 'add' && nextPanel !== 'add') {
      addPath = '';
      addName = '';
      addFolderId = '';
    }
    activePanel = nextPanel;
    activeController.clearFeedback();
  }

  async function handleAddBookmarkSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const res = await activeController.addBookmark({
      name: addName,
      worktreePath: addPath,
      folderId: addFolderId.length > 0 ? addFolderId : null,
    });
    if (res.ok) {
      addPath = '';
      addName = '';
      addFolderId = '';
      activePanel = 'none';
    }
  }

  async function handleInitRepoSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const res = await activeController.initRepo({
      targetPath: initPath,
      defaultBranch: initDefaultBranch.trim().length > 0 ? initDefaultBranch.trim() : null,
      bookmarkName: initBookmarkName.trim().length > 0 ? initBookmarkName.trim() : null,
      folderId: initFolderId.length > 0 ? initFolderId : null,
      addToBookmarks: initAddToBookmarks,
      openAfterInit: initOpenAfter,
    });
    if (res.ok) {
      initPath = '';
      initBookmarkName = '';
      activePanel = 'none';
    }
  }

  async function handleCreateFolderSubmit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    const res = await activeController.createFolder(
      newFolderName,
      newFolderParentId.length > 0 ? newFolderParentId : null,
    );
    if (res.ok) {
      newFolderName = '';
      newFolderParentId = '';
      activePanel = 'none';
    }
  }

  function startEditFolder(folder: BookmarkFolder): void {
    editingFolderId = folder.id;
    editingFolderName = folder.name;
  }

  function cancelEditFolder(): void {
    editingFolderId = null;
    editingFolderName = '';
  }

  async function handleSaveFolderRename(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (editingFolderId === null) {
      return;
    }
    const res = await activeController.renameFolder(
      editingFolderId,
      editingFolderName,
    );
    if (res.ok) {
      cancelEditFolder();
    }
  }

  function startEditBookmark(entry: BookmarkEntry): void {
    editingBookmarkId = entry.id;
    editingBookmarkName = entry.name;
    editingBookmarkFolderId = entry.folderId ?? '';
  }

  function cancelEditBookmark(): void {
    editingBookmarkId = null;
    editingBookmarkName = '';
    editingBookmarkFolderId = '';
  }

  async function handleSaveBookmarkEdit(event: SubmitEvent): Promise<void> {
    event.preventDefault();
    if (editingBookmarkId === null) {
      return;
    }
    const res = await activeController.updateBookmark({
      bookmarkId: editingBookmarkId,
      name: editingBookmarkName,
      folderId:
        editingBookmarkFolderId.length > 0 ? editingBookmarkFolderId : null,
    });
    if (res.ok) {
      cancelEditBookmark();
    }
  }

  function handleRequestCloneClick(): void {
    // Clone 分组选择由 CloneDialog 自身独立管理，绝不隐式沿用「添加已有仓库」表单中已取消或未提交的 addFolderId
    activeController.requestClone({
      folderId: null,
      suggestedTargetPath: null,
    });
  }

  function getBookmarkOpenStatus(entry: BookmarkEntry): RepoOpenWindowStatus {
    return isRepoMarkedOpen(
      {
        repoId: entry.summary?.repoId ?? null,
        worktreePath: entry.worktreePath,
        canonicalGitDirPath: entry.canonicalGitDirPath,
      },
      openWindowState,
    );
  }

  function getRecentOpenStatus(recent: RecentRepoEntry): RepoOpenWindowStatus {
    return isRepoMarkedOpen(
      {
        worktreePath: recent.worktreePath,
        canonicalGitDirPath: recent.canonicalGitDirPath,
      },
      openWindowState,
    );
  }

  function isRecentBookmarked(recent: RecentRepoEntry): boolean {
    return (
      bookmarkedPathKeys.has(
        normalizeBookmarkPathKey(recent.canonicalGitDirPath),
      ) || bookmarkedPathKeys.has(normalizeBookmarkPathKey(recent.worktreePath))
    );
  }
</script>

{#snippet bookmarkRow(entry: BookmarkEntry)}
  {@const openStatus = getBookmarkOpenStatus(entry)}
  {@const delta = formatSyncDeltaSummary(entry.summary)}
  {@const branchLabel = entry.summary
    ? formatHeadRefLabel(entry.summary.headRef)
    : null}
  {@const fetchLabel = entry.summary
    ? formatLastFetchTime(entry.summary.lastFetchTimestampMs)
    : '摘要不可用'}
  <li
    class="bookmark-item"
    data-testid={`bookmark-item-${entry.id}`}
    data-bookmark-id={entry.id}
    data-open={openStatus.isOpen ? 'true' : 'false'}
    data-dirty={entry.summary?.dirty ? 'true' : 'false'}
  >
    {#if editingBookmarkId === entry.id}
      <form
        class="inline-edit-form"
        data-testid={`bookmark-edit-form-${entry.id}`}
        onsubmit={handleSaveBookmarkEdit}
      >
        <input
          type="text"
          class="bm-input"
          aria-label="书签显示名称"
          data-testid={`bookmark-edit-name-${entry.id}`}
          value={editingBookmarkName}
          oninput={(event) => {
            editingBookmarkName = event.currentTarget.value;
          }}
        />
        <select
          class="bm-select"
          aria-label="所属书签文件夹"
          data-testid={`bookmark-edit-folder-${entry.id}`}
          value={editingBookmarkFolderId}
          onchange={(event) => {
            editingBookmarkFolderId = event.currentTarget.value;
          }}
        >
          <option value="">未分组</option>
          {#each sortedFolders as folder (folder.id)}
            <option value={folder.id}>{folder.name}</option>
          {/each}
        </select>
        <button
          type="submit"
          class="bm-btn bm-btn-primary bm-btn-compact"
          data-testid={`bookmark-edit-save-${entry.id}`}
          disabled={controllerState.mutating || editingBookmarkName.trim().length === 0}
        >
          保存
        </button>
        <button
          type="button"
          class="bm-btn bm-btn-compact"
          data-testid={`bookmark-edit-cancel-${entry.id}`}
          onclick={cancelEditBookmark}
        >
          取消
        </button>
      </form>
    {:else}
      <div class="bookmark-row">
        <button
          type="button"
          class={[
            'bookmark-open-btn',
            openStatus.isOpen && 'bookmark-open-btn-active',
          ]}
          data-testid={`bookmark-open-${entry.id}`}
          disabled={controllerState.openingPath === entry.worktreePath}
          onclick={() =>
            void activeController.openRepo(
              entry.worktreePath,
              preferredWindowLabel,
            )}
        >
          <span class="bookmark-icon" aria-hidden="true">
            <svg
              width="14"
              height="14"
              viewBox="0 0 16 16"
              fill="none"
              stroke="currentColor"
              stroke-width="1.5"
              stroke-linecap="round"
              stroke-linejoin="round"
            >
              <path d="M3.5 2.5h9v11l-4.5-2.8-4.5 2.8z" />
            </svg>
          </span>
          <span class="bookmark-main">
            <span class="bookmark-title-line">
              <span class="bookmark-name">{entry.name}</span>
              {#if openStatus.isOpen}
                <span
                  class="bm-badge bm-badge-open"
                  data-testid={`bookmark-open-badge-${entry.id}`}
                  title={openStatus.windowLabel
                    ? `已在窗口 ${openStatus.windowLabel} 打开，点击聚焦原窗`
                    : '已在窗口中打开，点击聚焦原窗'}
                >
                  已打开 · 聚焦窗口
                </span>
              {/if}
              {#if branchLabel}
                <span
                  class="bm-badge bm-badge-branch"
                  data-testid={`bookmark-branch-${entry.id}`}
                >
                  {branchLabel}
                </span>
              {:else}
                <span
                  class="bm-badge bm-badge-warning"
                  data-testid={`bookmark-unavailable-${entry.id}`}
                >
                  仓库不可访问
                </span>
              {/if}
              {#if entry.summary?.dirty}
                <span
                  class="bm-badge bm-badge-dirty"
                  data-testid={`bookmark-dirty-${entry.id}`}
                  title="存在未提交的工作区或暂存区变更"
                >
                  未提交变更
                </span>
              {/if}
            </span>

            <span class="bookmark-meta-line">
              <span class="bookmark-path" title={entry.worktreePath}>
                {entry.worktreePath}
              </span>
              {#if entry.summary}
                <span
                  class="bookmark-summary-strip"
                  aria-label={delta.ariaLabel}
                >
                  {#if delta.ahead > 0}
                    <span
                      class="delta-ahead"
                      data-testid={`bookmark-ahead-${entry.id}`}
                    >
                      ↑{delta.ahead}
                    </span>
                  {/if}
                  {#if delta.behind > 0}
                    <span
                      class="delta-behind"
                      data-testid={`bookmark-behind-${entry.id}`}
                    >
                      ↓{delta.behind}
                    </span>
                  {/if}
                  {#if delta.diverged}
                    <span
                      class="bm-badge bm-badge-diverged"
                      data-testid={`bookmark-diverged-${entry.id}`}
                    >
                      分叉
                    </span>
                  {/if}
                  <span
                    class="fetch-time"
                    data-testid={`bookmark-fetch-time-${entry.id}`}
                  >
                    {fetchLabel}
                  </span>
                </span>
              {/if}
            </span>
          </span>
        </button>

        <div class="bookmark-actions" role="group" aria-label={`书签 ${entry.name} 操作`}>
          <button
            type="button"
            class="bm-btn bm-btn-compact"
            data-testid={`bookmark-refresh-${entry.id}`}
            title="刷新该仓库的分支、差值与脏状态"
            disabled={controllerState.refreshingSummaries}
            onclick={() =>
              void activeController.refreshSummaries({
                bookmarkIds: [entry.id],
                preferListRefs: true,
              })}
          >
            刷新
          </button>
          <button
            type="button"
            class="bm-btn bm-btn-compact"
            data-testid={`bookmark-pin-${entry.id}`}
            title="将此书签置顶"
            disabled={controllerState.mutating}
            onclick={() => void activeController.pinBookmark(entry.id)}
          >
            置顶
          </button>
          <button
            type="button"
            class="bm-btn bm-btn-compact"
            data-testid={`bookmark-edit-${entry.id}`}
            title="重命名或移动所属文件夹"
            disabled={controllerState.mutating}
            onclick={() => startEditBookmark(entry)}
          >
            编辑
          </button>
          <button
            type="button"
            class="bm-btn bm-btn-danger bm-btn-compact"
            data-testid={`bookmark-remove-${entry.id}`}
            title="从书签列表移除（不删除磁盘文件）"
            disabled={controllerState.mutating}
            onclick={() => void activeController.removeBookmark(entry.id)}
          >
            移除
          </button>
        </div>
      </div>
    {/if}
  </li>
{/snippet}

<section
  class="bookmarks-root"
  data-testid="bookmarks-manager"
  data-focus-scope="bookmarks"
  data-loaded={controllerState.loaded ? 'true' : 'false'}
  data-loading={controllerState.loading ? 'true' : 'false'}
  data-refreshing={controllerState.refreshingSummaries ? 'true' : 'false'}
  aria-label="仓库书签管理器"
>
  <header class="bookmarks-header">
    <div class="header-heading">
      <h2 class="bookmarks-title">Bookmarks</h2>
      <span class="bookmarks-counts" data-testid="bookmarks-counts">
        {currentSnapshot.bookmarks.length} 个书签 · {currentSnapshot.recents.length} 个最近仓库
      </span>
    </div>

    <div class="header-actions" role="toolbar" aria-label="仓库书签操作">
      <button
        type="button"
        class={['bm-btn', activePanel === 'add' && 'bm-btn-active']}
        data-testid="bookmarks-toggle-add-btn"
        onclick={() => togglePanel('add')}
      >
        添加已有仓库
      </button>
      <button
        type="button"
        class={['bm-btn', activePanel === 'init' && 'bm-btn-active']}
        data-testid="bookmarks-toggle-init-btn"
        onclick={() => togglePanel('init')}
      >
        Init 新仓库
      </button>
      <button
        type="button"
        class="bm-btn bm-btn-primary"
        data-testid="bookmarks-clone-btn"
        onclick={handleRequestCloneClick}
      >
        Clone 仓库
      </button>
      <button
        type="button"
        class={['bm-btn', activePanel === 'folder' && 'bm-btn-active']}
        data-testid="bookmarks-toggle-folder-btn"
        onclick={() => togglePanel('folder')}
      >
        新建文件夹
      </button>
      <button
        type="button"
        class="bm-btn"
        data-testid="bookmarks-refresh-btn"
        disabled={controllerState.loading || controllerState.refreshingSummaries}
        onclick={() => void activeController.refreshSummaries()}
      >
        {controllerState.refreshingSummaries || controllerState.loading
          ? '刷新中…'
          : '刷新差值'}
      </button>
    </div>
  </header>

  <div class="bookmarks-search-bar">
    <label class="sr-only" for={filterInputId}>筛选书签与最近仓库</label>
    <input
      id={filterInputId}
      type="text"
      class="bm-input"
      data-testid="bookmarks-filter-input"
      placeholder="筛选书签名称、路径或当前分支…"
      value={filterQuery}
      oninput={(event) => {
        filterQuery = event.currentTarget.value;
      }}
    />
  </div>

  {#if controllerState.lastError}
    <div
      class="bm-banner bm-banner-error"
      role="alert"
      data-testid="bookmarks-error-banner"
      data-error-code={controllerState.lastError.code}
    >
      <span>
        [{controllerState.lastError.code}] {controllerState.lastError.message}
      </span>
      <button
        type="button"
        class="bm-btn bm-btn-compact"
        data-testid="bookmarks-error-dismiss"
        onclick={() => activeController.clearFeedback()}
      >
        关闭
      </button>
    </div>
  {/if}

  {#if controllerState.lastNotice}
    <div
      class="bm-banner bm-banner-notice"
      role="status"
      data-testid="bookmarks-notice-banner"
    >
      <span>{controllerState.lastNotice}</span>
      <button
        type="button"
        class="bm-btn bm-btn-compact"
        onclick={() => activeController.clearFeedback()}
      >
        关闭
      </button>
    </div>
  {/if}

  {#if activePanel === 'add'}
    <form
      class="bm-panel-form"
      data-testid="bookmarks-add-form"
      onsubmit={handleAddBookmarkSubmit}
    >
      <div class="form-title">添加已有本地 Git 仓库</div>
      <div class="form-grid">
        <div class="form-field">
          <label class="form-label" for={addPathInputId}>本地仓库路径</label>
          <input
            id={addPathInputId}
            type="text"
            class="bm-input bm-input-mono"
            data-testid="bookmarks-add-path-input"
            placeholder="/path/to/local/repo"
            value={addPath}
            disabled={controllerState.mutating}
            oninput={(event) => {
              addPath = event.currentTarget.value;
            }}
          />
        </div>
        <div class="form-field">
          <label class="form-label" for={addNameInputId}>显示别名（可选）</label>
          <input
            id={addNameInputId}
            type="text"
            class="bm-input"
            data-testid="bookmarks-add-name-input"
            placeholder="留空时自动取目录名"
            value={addName}
            disabled={controllerState.mutating}
            oninput={(event) => {
              addName = event.currentTarget.value;
            }}
          />
        </div>
        <div class="form-field">
          <label class="form-label" for={addFolderSelectId}>归属文件夹</label>
          <select
            id={addFolderSelectId}
            class="bm-select"
            data-testid="bookmarks-add-folder-select"
            value={addFolderId}
            disabled={controllerState.mutating}
            onchange={(event) => {
              addFolderId = event.currentTarget.value;
            }}
          >
            <option value="">未分组</option>
            {#each sortedFolders as folder (folder.id)}
              <option value={folder.id}>{folder.name}</option>
            {/each}
          </select>
        </div>
      </div>
      <div class="form-footer">
        <button
          type="button"
          class="bm-btn"
          onclick={() => {
            addPath = '';
            addName = '';
            addFolderId = '';
            activePanel = 'none';
          }}
        >
          取消
        </button>
        <button
          type="submit"
          class="bm-btn bm-btn-primary"
          data-testid="bookmarks-add-submit"
          disabled={controllerState.mutating || addPath.trim().length === 0}
        >
          {controllerState.mutating ? '校验并添加中…' : '确认添加'}
        </button>
      </div>
    </form>
  {/if}

  {#if activePanel === 'init'}
    <form
      class="bm-panel-form"
      data-testid="bookmarks-init-form"
      onsubmit={handleInitRepoSubmit}
    >
      <div class="form-title">初始化新的本地 Git 仓库 (git init)</div>
      <div class="form-grid">
        <div class="form-field">
          <label class="form-label" for={initPathInputId}>目标目录路径</label>
          <input
            id={initPathInputId}
            type="text"
            class="bm-input bm-input-mono"
            data-testid="bookmarks-init-path-input"
            placeholder="/path/to/new-repo"
            value={initPath}
            disabled={controllerState.initializing}
            oninput={(event) => {
              initPath = event.currentTarget.value;
            }}
          />
        </div>
        <div class="form-field">
          <label class="form-label" for={initBranchInputId}>默认分支名（可选）</label>
          <input
            id={initBranchInputId}
            type="text"
            class="bm-input bm-input-mono"
            data-testid="bookmarks-init-branch-input"
            placeholder="main"
            value={initDefaultBranch}
            disabled={controllerState.initializing}
            oninput={(event) => {
              initDefaultBranch = event.currentTarget.value;
            }}
          />
        </div>
        <div class="form-field">
          <label class="form-label" for={initNameInputId}>书签名称（可选）</label>
          <input
            id={initNameInputId}
            type="text"
            class="bm-input"
            data-testid="bookmarks-init-name-input"
            placeholder="留空时自动取目录名"
            value={initBookmarkName}
            disabled={controllerState.initializing}
            oninput={(event) => {
              initBookmarkName = event.currentTarget.value;
            }}
          />
        </div>
        <div class="form-field">
          <label class="form-label" for={initFolderSelectId}>归属文件夹</label>
          <select
            id={initFolderSelectId}
            class="bm-select"
            data-testid="bookmarks-init-folder-select"
            value={initFolderId}
            disabled={controllerState.initializing || !initAddToBookmarks}
            onchange={(event) => {
              initFolderId = event.currentTarget.value;
            }}
          >
            <option value="">未分组</option>
            {#each sortedFolders as folder (folder.id)}
              <option value={folder.id}>{folder.name}</option>
            {/each}
          </select>
        </div>
      </div>

      <div class="form-checks">
        <label class="check-label" for={initAddBookmarkId}>
          <input
            id={initAddBookmarkId}
            type="checkbox"
            data-testid="bookmarks-init-add-bookmark-checkbox"
            checked={initAddToBookmarks}
            disabled={controllerState.initializing}
            onchange={(event) => {
              initAddToBookmarks = event.currentTarget.checked;
            }}
          />
          <span>初始化成功后登记到书签</span>
        </label>
        <label class="check-label" for={initOpenAfterId}>
          <input
            id={initOpenAfterId}
            type="checkbox"
            data-testid="bookmarks-init-open-after-checkbox"
            checked={initOpenAfter}
            disabled={controllerState.initializing}
            onchange={(event) => {
              initOpenAfter = event.currentTarget.checked;
            }}
          />
          <span>初始化成功后立即打开仓库窗口</span>
        </label>
      </div>

      <div class="form-footer">
        <button
          type="button"
          class="bm-btn"
          onclick={() => {
            addPath = '';
            addName = '';
            addFolderId = '';
            activePanel = 'none';
          }}
        >
          取消
        </button>
        <button
          type="submit"
          class="bm-btn bm-btn-primary"
          data-testid="bookmarks-init-submit"
          disabled={controllerState.initializing || initPath.trim().length === 0}
        >
          {controllerState.initializing ? '初始化中…' : '初始化仓库'}
        </button>
      </div>
    </form>
  {/if}

  {#if activePanel === 'folder'}
    <form
      class="bm-panel-form"
      data-testid="bookmarks-folder-form"
      onsubmit={handleCreateFolderSubmit}
    >
      <div class="form-title">新建书签文件夹</div>
      <div class="form-grid">
        <div class="form-field">
          <label class="form-label" for={newFolderNameInputId}>文件夹名称</label>
          <input
            id={newFolderNameInputId}
            type="text"
            class="bm-input"
            data-testid="bookmarks-folder-name-input"
            placeholder="例如：工作项目 / 开源仓库"
            value={newFolderName}
            disabled={controllerState.mutating}
            oninput={(event) => {
              newFolderName = event.currentTarget.value;
            }}
          />
        </div>
        <div class="form-field">
          <label class="form-label" for={newFolderParentSelectId}>父文件夹（可选）</label>
          <select
            id={newFolderParentSelectId}
            class="bm-select"
            data-testid="bookmarks-folder-parent-select"
            value={newFolderParentId}
            disabled={controllerState.mutating}
            onchange={(event) => {
              newFolderParentId = event.currentTarget.value;
            }}
          >
            <option value="">顶层分组</option>
            {#each sortedFolders as folder (folder.id)}
              <option value={folder.id}>{folder.name}</option>
            {/each}
          </select>
        </div>
      </div>
      <div class="form-footer">
        <button
          type="button"
          class="bm-btn"
          onclick={() => {
            addPath = '';
            addName = '';
            addFolderId = '';
            activePanel = 'none';
          }}
        >
          取消
        </button>
        <button
          type="submit"
          class="bm-btn bm-btn-primary"
          data-testid="bookmarks-folder-submit"
          disabled={controllerState.mutating || newFolderName.trim().length === 0}
        >
          创建文件夹
        </button>
      </div>
    </form>
  {/if}

  <div class="bookmarks-body">
    <!-- 文件夹分组与书签列表 -->
    <section
      class="bookmarks-section"
      data-testid="bookmarks-folders-section"
      aria-label="书签与文件夹分组"
    >
      <div class="section-heading">书签列表</div>

      {#if groupedView.folders.length === 0 && groupedView.ungrouped.length === 0}
        <p class="empty-hint" data-testid="bookmarks-empty-state">
          暂无匹配的仓库书签；可点击上方「添加已有仓库」「Init 新仓库」或「Clone 仓库」开始管理。
        </p>
      {:else}
        {#each groupedView.folders as group (group.folder.id)}
          <div
            class="folder-group"
            style={`--folder-depth: ${group.depth}`}
            data-testid={`bookmark-folder-${group.folder.id}`}
            data-folder-id={group.folder.id}
            data-collapsed={group.collapsed ? 'true' : 'false'}
          >
            {#if editingFolderId === group.folder.id}
              <form
                class="inline-edit-form"
                data-testid={`bookmark-folder-rename-form-${group.folder.id}`}
                onsubmit={handleSaveFolderRename}
              >
                <input
                  type="text"
                  class="bm-input"
                  aria-label="重命名书签文件夹"
                  data-testid={`bookmark-folder-rename-input-${group.folder.id}`}
                  value={editingFolderName}
                  oninput={(event) => {
                    editingFolderName = event.currentTarget.value;
                  }}
                />
                <button
                  type="submit"
                  class="bm-btn bm-btn-primary bm-btn-compact"
                  data-testid={`bookmark-folder-rename-save-${group.folder.id}`}
                  disabled={controllerState.mutating ||
                    editingFolderName.trim().length === 0}
                >
                  保存
                </button>
                <button
                  type="button"
                  class="bm-btn bm-btn-compact"
                  onclick={cancelEditFolder}
                >
                  取消
                </button>
              </form>
            {:else}
              <div class="folder-header">
                <button
                  type="button"
                  class="folder-toggle-btn"
                  aria-expanded={!group.collapsed}
                  data-testid={`bookmark-folder-toggle-${group.folder.id}`}
                  onclick={() =>
                    activeController.toggleFolderCollapsed(group.folder.id)}
                >
                  <svg
                    class={[
                      'chevron-icon',
                      !group.collapsed && 'chevron-icon-expanded',
                    ]}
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
                  <svg
                    class="folder-icon"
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
                  <span class="folder-name">{group.folder.name}</span>
                  <span class="folder-count">{group.totalBookmarkCount}</span>
                </button>

                <div
                  class="folder-actions"
                  role="group"
                  aria-label={`文件夹 ${group.folder.name} 操作`}
                >
                  <button
                    type="button"
                    class="bm-btn bm-btn-compact"
                    data-testid={`bookmark-folder-rename-${group.folder.id}`}
                    disabled={controllerState.mutating}
                    onclick={() => startEditFolder(group.folder)}
                  >
                    重命名
                  </button>
                  <button
                    type="button"
                    class="bm-btn bm-btn-danger bm-btn-compact"
                    data-testid={`bookmark-folder-remove-${group.folder.id}`}
                    disabled={controllerState.mutating}
                    onclick={() =>
                      void activeController.removeFolder(group.folder.id)}
                  >
                    删除
                  </button>
                </div>
              </div>
            {/if}

            {#if !group.collapsed}
              {#if group.bookmarks.length > 0}
                <ul
                  class="bookmark-list"
                  data-testid={`bookmark-folder-list-${group.folder.id}`}
                >
                  {#each group.bookmarks as entry (entry.id)}
                    {@render bookmarkRow(entry)}
                  {/each}
                </ul>
              {:else}
                <p class="folder-empty-hint">该文件夹内暂无直接书签</p>
              {/if}
            {/if}
          </div>
        {/each}

        {#if groupedView.ungrouped.length > 0}
          <div class="ungrouped-block" data-testid="bookmarks-ungrouped-section">
            {#if groupedView.folders.length > 0}
              <div class="sub-heading">未分组书签</div>
            {/if}
            <ul class="bookmark-list" data-testid="bookmarks-ungrouped-list">
              {#each groupedView.ungrouped as entry (entry.id)}
                {@render bookmarkRow(entry)}
              {/each}
            </ul>
          </div>
        {/if}
      {/if}
    </section>

    <!-- 最近打开仓库列表 -->
    <section
      class="bookmarks-section"
      data-testid="bookmarks-recents-section"
      aria-label="最近打开仓库"
    >
      <div class="section-heading">最近打开仓库</div>

      {#if filteredSnapshot.recents.length === 0}
        <p class="empty-hint" data-testid="bookmarks-recents-empty">
          暂无最近打开记录。
        </p>
      {:else}
        <ul class="recent-list" data-testid="bookmarks-recents-list">
          {#each filteredSnapshot.recents as recent, index (`${recent.canonicalGitDirPath}:${index}`)}
            {@const openStatus = getRecentOpenStatus(recent)}
            {@const alreadyBookmarked = isRecentBookmarked(recent)}
            <li
              class="recent-item"
              data-testid={`recent-repo-item-${index}`}
              data-open={openStatus.isOpen ? 'true' : 'false'}
            >
              <button
                type="button"
                class={[
                  'recent-open-btn',
                  openStatus.isOpen && 'bookmark-open-btn-active',
                ]}
                data-testid={`recent-repo-open-${index}`}
                disabled={controllerState.openingPath === recent.worktreePath}
                onclick={() =>
                  void activeController.openRepo(
                    recent.worktreePath,
                    preferredWindowLabel,
                  )}
              >
                <span class="bookmark-icon" aria-hidden="true">
                  <svg
                    width="14"
                    height="14"
                    viewBox="0 0 16 16"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.5"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                  >
                    <circle cx="8" cy="8" r="5.5" />
                    <path d="M8 5v3.2l2.2 1.3" />
                  </svg>
                </span>
                <span class="bookmark-main">
                  <span class="bookmark-title-line">
                    <span class="bookmark-name">{recent.displayName}</span>
                    {#if openStatus.isOpen}
                      <span
                        class="bm-badge bm-badge-open"
                        data-testid={`recent-open-badge-${index}`}
                      >
                        已打开 · 聚焦窗口
                      </span>
                    {/if}
                  </span>
                  <span class="bookmark-meta-line">
                    <span class="bookmark-path" title={recent.worktreePath}>
                      {recent.worktreePath}
                    </span>
                    <span class="fetch-time">
                      {formatLastOpenedTime(recent.lastOpenedAtMs)}
                    </span>
                  </span>
                </span>
              </button>

              {#if !alreadyBookmarked}
                <button
                  type="button"
                  class="bm-btn bm-btn-compact"
                  data-testid={`recent-add-bookmark-${index}`}
                  disabled={controllerState.mutating}
                  onclick={() =>
                    void activeController.addBookmark({
                      name: recent.displayName,
                      worktreePath: recent.worktreePath,
                      folderId: null,
                    })}
                >
                  加入书签
                </button>
              {/if}
            </li>
          {/each}
        </ul>
      {/if}
    </section>
  </div>
</section>

<style>
  .bookmarks-root {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    height: 100%;
    padding: var(--space-3);
    box-sizing: border-box;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    overflow-y: auto;
  }

  .bookmarks-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding-bottom: var(--space-2);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
  }

  .header-heading {
    display: flex;
    align-items: baseline;
    gap: var(--space-2);
  }

  .bookmarks-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .bookmarks-counts {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .header-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .bookmarks-search-bar {
    display: flex;
    align-items: center;
  }

  .sr-only {
    position: absolute;
    width: var(--space-hairline);
    height: var(--space-hairline);
    padding: 0;
    margin: 0;
    overflow: hidden;
    clip-path: inset(50%);
    white-space: nowrap;
    border: 0;
  }

  .bm-banner {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    font-size: var(--font-size-xs);
  }

  .bm-banner-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .bm-banner-notice {
    background: var(--bg-selected);
    color: var(--text-primary);
  }

  .bm-panel-form {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-3);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
  }

  .form-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .form-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(14rem, 1fr));
    gap: var(--space-2);
  }

  .form-field {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .form-label {
    font-size: var(--font-size-xs);
    font-weight: 500;
    color: var(--text-secondary);
  }

  .form-checks {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-3);
  }

  .check-label {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    cursor: pointer;
  }

  .form-footer {
    display: flex;
    justify-content: flex-end;
    gap: var(--space-2);
  }

  .bm-input,
  .bm-select {
    width: 100%;
    box-sizing: border-box;
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-input);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
  }

  .bm-input-mono {
    font-family: var(--font-mono);
  }

  .bm-input:focus,
  .bm-select:focus {
    outline: none;
    border-color: var(--accent-primary);
    box-shadow: var(--focus-ring);
  }

  .bm-btn {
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
  }

  .bm-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .bm-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .bm-btn:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .bm-btn-primary {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .bm-btn-primary:hover:not(:disabled) {
    background: var(--accent-primary);
    opacity: 0.92;
  }

  .bm-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
  }

  .bm-btn-danger {
    color: var(--status-error-text);
    border-color: var(--border-subtle);
  }

  .bm-btn-danger:hover:not(:disabled) {
    background: var(--status-error-bg);
    border-color: var(--status-error-text);
  }

  .bm-btn-compact {
    padding: var(--space-half) var(--space-2);
  }

  .bookmarks-body {
    display: flex;
    flex-direction: column;
    gap: var(--space-3);
    min-height: 0;
  }

  .bookmarks-section {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
  }

  .section-heading {
    font-size: var(--font-size-xs);
    font-weight: 600;
    letter-spacing: var(--letter-spacing-heading);
    text-transform: uppercase;
    color: var(--text-muted);
  }

  .sub-heading {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
    margin-bottom: var(--space-1);
  }

  .folder-group {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding-inline-start: calc(var(--folder-depth, 0) * var(--space-3));
  }

  .folder-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
  }

  .folder-toggle-btn {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    flex: 1;
    min-width: 0;
    padding: 0;
    border: none;
    background: transparent;
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    font-weight: 600;
    text-align: left;
    cursor: pointer;
  }

  .folder-toggle-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
    border-radius: var(--radius-sm);
  }

  .chevron-icon {
    flex-shrink: 0;
    color: var(--text-muted);
    transition: transform 0.12s ease;
  }

  .chevron-icon-expanded {
    transform: rotate(90deg);
  }

  .folder-icon {
    flex-shrink: 0;
    color: var(--text-secondary);
  }

  .folder-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .folder-count {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .folder-actions {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .bookmark-list,
  .recent-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .bookmark-item,
  .recent-item {
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
  }

  .recent-item {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding-inline-end: var(--space-2);
  }

  .bookmark-row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding-inline-end: var(--space-2);
  }

  .bookmark-open-btn,
  .recent-open-btn {
    display: flex;
    align-items: flex-start;
    gap: var(--space-2);
    flex: 1;
    min-width: 0;
    padding: var(--space-2);
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-primary);
    text-align: left;
    cursor: pointer;
  }

  .bookmark-open-btn:hover:not(:disabled),
  .recent-open-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .bookmark-open-btn:focus-visible,
  .recent-open-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .bookmark-open-btn-active {
    background: var(--bg-selected);
  }

  .bookmark-icon {
    flex-shrink: 0;
    margin-top: var(--space-half);
    color: var(--text-secondary);
  }

  .bookmark-main {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    flex: 1;
    min-width: 0;
  }

  .bookmark-title-line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .bookmark-name {
    font-size: var(--font-size-sm);
    font-weight: 600;
    color: var(--text-primary);
  }

  .bookmark-meta-line {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .bookmark-path {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .bookmark-summary-strip {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
    font-size: var(--font-size-xs);
  }

  .bm-badge {
    display: inline-flex;
    align-items: center;
    padding: var(--space-hairline) var(--space-1);
    border-radius: var(--radius-pill);
    font-size: var(--font-size-xs);
    font-weight: 500;
    white-space: nowrap;
  }

  .bm-badge-open {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .bm-badge-branch {
    background: var(--bg-surface);
    border: var(--space-hairline) solid var(--border-subtle);
    color: var(--text-secondary);
    font-family: var(--font-mono);
  }

  .bm-badge-dirty {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .bm-badge-warning {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .bm-badge-diverged {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .delta-ahead {
    font-family: var(--font-mono);
    color: var(--diff-add-text);
    font-weight: 600;
  }

  .delta-behind {
    font-family: var(--font-mono);
    color: var(--diff-del-text);
    font-weight: 600;
  }

  .fetch-time {
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }

  .bookmark-actions {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    flex-shrink: 0;
  }

  .inline-edit-form {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-2);
  }

  .inline-edit-form .bm-input,
  .inline-edit-form .bm-select {
    flex: 1;
    min-width: 8rem;
  }

  .empty-hint,
  .folder-empty-hint {
    margin: 0;
    padding: var(--space-2);
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }
</style>
