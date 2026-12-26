import type { CommandError } from '$lib/ipc';
import type {
  BookmarkEntry,
  BookmarkFolder,
  BookmarkMutationRequest,
  BookmarkStoreSnapshot,
  InitRepoRequest,
  InitRepoResponse,
  ListRefsRequest,
  RefTreeSnapshot,
  WindowFocusRequest,
  WindowFocusResponse,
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
  /** 若本次打开由 initRepo 自动触发，携带初始化默认分支供宿主合并为单条完整提示 */
  initializedDefaultBranch?: string | null;
  /** 若本次打开由 initRepo 自动触发且前一步添加书签失败，保留书签保存失败错误供宿主呈现部分成功告警（P2-12） */
  initBookmarkError?: CommandError | null;
  error: CommandError | null;
}

/** Init 新仓库完成回调附带的可选分步结果元信息（仅在部分失败时透传，保持成功场景单参兼容） */
export interface BookmarksInitRepoCallbackMeta {
  bookmarkAdded: boolean;
  bookmarkError: CommandError | null;
}

/** 并发在途开窗可合并的初始化上下文（严格按 repoId 校验匹配，绝不凭路径字符串误转移，P2-06 / P2-12） */
export interface BookmarksInFlightInitContext {
  repoId: string;
  defaultBranch: string;
  bookmarkError: CommandError | null;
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

/** 初始化新仓库结构化执行结果（保留初始化、添加书签与自动开窗三步独立结果，P2-12） */
export interface BookmarksInitRepoResult {
  ok: boolean;
  initResponse: InitRepoResponse | null;
  bookmarkAdded: boolean;
  /** 添加书签阶段失败时的独立错误记录 */
  bookmarkError?: CommandError | null;
  openResult: BookmarksOpenRepoResult | null;
  /** 自动开窗阶段失败时的独立错误记录 */
  openError?: CommandError | null;
  /** 仓库初始化成功但后续添加书签或开窗存在失败项时为 true */
  partialSuccess?: boolean;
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

/** 书签提示横幅来源分类（用于区分宿主壳统一接管的开窗/初始化通知与书签面板内部通知） */
export type BookmarksNoticeCategory = 'general' | 'repo_open' | 'repo_init';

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
  /** 当前提示横幅来源分类（null 表示无活动提示） */
  lastNoticeCategory: BookmarksNoticeCategory | null;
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
  onRepoInitialized?: (
    response: InitRepoResponse,
    meta?: BookmarksInitRepoCallbackMeta,
  ) => void;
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
  /** 是否抑制已由外层应用壳（ShellNotices）接管展示的仓库打开/初始化提示横幅，避免双横幅重复（默认 false，保留独立渲染完整反馈） */
  suppressHostHandledNotices?: boolean;
  /** 书签快照更新后的回调 */
  onSnapshotChange?: (snapshot: BookmarkStoreSnapshot) => void;
  /** 点击仓库并完成 windowFocusOrOpenRepo 后的回调 */
  onOpenRepo?: (result: BookmarksOpenRepoResult) => void;
  /** Init 新仓库完成后的回调（仅在添加书签失败等部分成功场景传入第二参数 meta） */
  onRepoInitialized?: (
    response: InitRepoResponse,
    meta?: BookmarksInitRepoCallbackMeta,
  ) => void;
  /** 点击 Clone 仓库入口时的回调（为 11D.1 CloneDialog 预留接点） */
  onRequestClone?: (request: BookmarksCloneRequest) => void;
}

/** 书签控制器内部子模块共享的最小状态与版本协调接口（仅用于 bookmarks 目录内部拆分协作） */
export interface BookmarksControllerKernel {
  isDisposed(): boolean;
  getSnapshot(): BookmarkStoreSnapshot;
  getMutationVersion(): number;
  bumpMutationVersion(): number;
  nextReadOrderSeq(): number;
  getLastCommittedReadSeq(): number;
  setLastCommittedReadSeq(seq: number): void;
  nextLoadBookmarksToken(): number;
  isActiveLoadBookmarksToken(token: number): boolean;
  setActiveLoadBookmarksToken(token: number | null): void;
  nextSummaryRefreshToken(): number;
  isActiveSummaryRefreshToken(token: number): boolean;
  setActiveSummaryRefreshToken(token: number | null): void;
  setLoading(value: boolean): void;
  setRefreshingSummaries(value: boolean): void;
  beginMutationCount(): void;
  endMutationCount(): void;
  setOpeningPath(path: string | null): void;
  getOpeningPath(): string | null;
  setInitializing(value: boolean): void;
  setLastError(error: CommandError | null): void;
  getLastError(): CommandError | null;
  setLastNotice(notice: string | null, category?: BookmarksNoticeCategory): void;
  setLastFocusedResult(result: BookmarksOpenRepoResult | null): void;
  recordConfirmedOpenWindow(input: {
    repoId: string;
    windowLabel: string;
    canonicalWorktreePath: string;
    canonicalGitDirPath: string;
  }): void;
  /** 按一组等价路径键查找已存在的在途开窗请求令牌 */
  findInFlightOpenByKeys(keys: readonly string[]): number | null;
  /** 登记新的在途开窗请求并自动继承当前进行中的初始化上下文（用于并发按 repoId 校验合并，P2-06） */
  beginInFlightOpen(
    keys: readonly string[],
    initContext?: BookmarksInFlightInitContext | null,
  ): number;
  /** 将额外等价路径键与初始化上下文附着到既有在途开窗请求 */
  attachInFlightOpenInitContext(
    openToken: number,
    keys: readonly string[],
    context: BookmarksInFlightInitContext,
  ): void;
  /** 按实际响应的 repoId 解析本次在途开窗命中的初始化上下文（校验 repoId 严格一致） */
  resolveInFlightOpenInitContext(
    openToken: number,
    actualRepoId: string,
  ): BookmarksInFlightInitContext | null;
  /** 结束并清理指定在途开窗请求 */
  finishInFlightOpen(openToken: number): void;
  /** 登记一次正在进行中的初始化流程上下文并同步广播给此刻已在途的开窗请求（仅绑定 repoId） */
  beginActiveInitContext(context: BookmarksInFlightInitContext): number;
  /** 更新进行中初始化上下文的书签保存失败状态，同步刷新所有已关联的在途开窗请求（P2-12） */
  updateActiveInitContextBookmarkError(
    initToken: number,
    bookmarkError: CommandError | null,
  ): void;
  /** 结束指定初始化流程上下文（避免后续无关普通开窗误继承默认分支） */
  finishActiveInitContext(initToken: number): void;
  /** 判断当前是否存在携带书签保存失败错误的活跃初始化上下文 */
  hasActiveInitBookmarkError(): boolean;
  invalidateInFlightRefreshes(): void;
  nextRequestId(prefix: string): string;
  commitSnapshot(next: BookmarkStoreSnapshot): void;
  emit(): void;
}
