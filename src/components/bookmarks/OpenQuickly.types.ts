import type {
  CommandError,
  DirectoryPickerOptions,
  DirectoryPickerOutcome,
} from '$lib/ipc';
import type {
  BookmarkEntry,
  BookmarkFolder,
  BookmarkStoreSnapshot,
  RecentRepoEntry,
  WindowFocusRequest,
  WindowFocusResponse,
} from '$lib/ipc_m11';

/** Open Quickly 候选项来源类型 */
export type OpenQuicklyCandidateKind = 'bookmark' | 'recent' | 'direct_path';

/** Open Quickly 模糊匹配命中的字段类别 */
export type OpenQuicklyMatchField = 'name' | 'path' | 'branch' | 'direct';

/** Open Quickly 单条可选择候选仓库 */
export interface OpenQuicklyCandidate {
  id: string;
  kind: OpenQuicklyCandidateKind;
  title: string;
  worktreePath: string;
  canonicalGitDirPath: string | null;
  repoId: string | null;
  branchLabel: string | null;
  folderName: string | null;
  dirty: boolean;
  ahead: number;
  behind: number;
  diverged: boolean;
  /** 当前仓库是否已在某个窗口打开（重开同仓仅聚焦原窗） */
  isOpen: boolean;
  openWindowLabel: string | null;
  lastOpenedAtMs: number | null;
  score: number;
  matchedFields: readonly OpenQuicklyMatchField[];
}

/** Open Quickly 触发打开/聚焦窗口的结构化结果 */
export interface OpenQuicklyOpenResult {
  ok: boolean;
  candidate: OpenQuicklyCandidate;
  response: WindowFocusResponse | null;
  /** 是否命中已有窗口并仅聚焦原窗（outcome === 'FocusedExisting'） */
  focusedExistingWindow: boolean;
  /** 是否新开了独立仓库窗口（outcome === 'OpenedNew'） */
  openedNewWindow: boolean;
  /** 是否因并发打开被保留位合并（outcome === 'ReservedConcurrent'） */
  reservedConcurrent: boolean;
  error: CommandError | null;
}

/** 与浏览器 KeyboardEvent 兼容的轻量键盘事件输入接口 */
export interface OpenQuicklyKeyEventLike {
  key: string;
  code?: string;
  metaKey?: boolean;
  ctrlKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  repeat?: boolean;
  defaultPrevented?: boolean;
  preventDefault?: () => void;
  stopPropagation?: () => void;
}

/** Open Quickly 全局唤起快捷键匹配选项 */
export interface OpenQuicklyShortcutOptions {
  platform?: 'macos' | 'windows' | 'linux';
  /** 在 Windows 平台是否额外允许官方 Tower 的 Ctrl+O 键位（默认在 platform === 'windows' 时启用） */
  allowWindowsCtrlO?: boolean;
}

/** Open Quickly 键盘导航裁决动作 */
export type OpenQuicklyKeyAction =
  | { type: 'move'; nextIndex: number }
  | { type: 'confirm'; candidate: OpenQuicklyCandidate | null }
  | { type: 'close' }
  | { type: 'none' };

/** 可恢复焦点的目标元素抽象 */
export interface OpenQuicklyFocusableTarget {
  focus(): void;
}

/** 模糊搜索候选列表构建入参 */
export interface OpenQuicklySearchInput {
  query: string;
  bookmarks: readonly BookmarkEntry[];
  recents: readonly RecentRepoEntry[];
  folders?: readonly BookmarkFolder[];
  activeRepoId?: string | null;
  activeWorktreePath?: string | null;
  openRepoIds?: readonly string[] | ReadonlySet<string>;
  openRepoPaths?: readonly string[] | ReadonlySet<string>;
  openWindowsByRepoId?: Readonly<Record<string, string>>;
  /** 宿主平台语义覆盖（用于区分 POSIX 反斜杠文件名字符与 Windows 路径分隔符） */
  platform?: 'macos' | 'windows' | 'linux';
}

/** OpenQuickly.svelte 对外公开的 Svelte 5 $props() 接口 */
export interface OpenQuicklyProps {
  /** 受控模态面板开关状态 */
  open?: boolean;
  /** 可选传入的书签与最近仓库快照 */
  snapshot?: BookmarkStoreSnapshot | null;
  /** 可选直接传入书签列表（优先级高于 snapshot.bookmarks） */
  bookmarks?: readonly BookmarkEntry[];
  /** 可选直接传入最近打开仓库列表（优先级高于 snapshot.recents） */
  recents?: readonly RecentRepoEntry[];
  /** 可选直接传入文件夹列表（用于展示书签所属分组） */
  folders?: readonly BookmarkFolder[];
  /** 当前窗口活动的仓库 ID */
  activeRepoId?: string | null;
  /** 当前窗口活动仓库的工作区路径 */
  activeWorktreePath?: string | null;
  /** 所有已打开窗口的仓库 ID 集合 */
  openRepoIds?: readonly string[] | ReadonlySet<string>;
  /** 所有已打开窗口的规范工作区或 gitdir 路径集合 */
  openRepoPaths?: readonly string[] | ReadonlySet<string>;
  /** 已打开仓库 ID 到窗口标签的映射表 */
  openWindowsByRepoId?: Readonly<Record<string, string>>;
  /** 传递给 windowFocusOrOpenRepo 的偏好窗口标签（默认 null，让后端按规范路径聚焦原窗或新开） */
  preferredWindowLabel?: string | null;
  /** 面板打开时的初始检索词（通常供单测或外部预填） */
  initialQuery?: string;
  /** 控件 ID 前缀 */
  idPrefix?: string;
  /** 打开时若未传入受控书签数据，是否自动调用 listBookmarks 加载（默认 true） */
  autoLoadOnOpen?: boolean;
  /** 是否在 window 级监听 Cmd+Shift+O / Ctrl+Shift+O（App.svelte 统一走 actionsStore 路由时可设 false 避免双触发） */
  listenGlobalShortcut?: boolean;
  /** 快捷键平台覆盖（默认按宿主自动检测） */
  platform?: 'macos' | 'windows' | 'linux';
  /** 可选 IPC 依赖覆盖：加载书签与最近列表 */
  listBookmarks?: () => Promise<BookmarkStoreSnapshot>;
  /** 可选 IPC 依赖覆盖：聚焦已有窗口或打开仓库 */
  focusOrOpenRepo?: (
    request: WindowFocusRequest,
  ) => Promise<WindowFocusResponse>;
  /** 全局快捷键唤起面板时触发的回调（由父组件将 open 设为 true） */
  onRequestOpen?: () => void;
  /** 关闭面板回调（Escape / 点击遮罩 / 打开成功后调用） */
  onClose?: () => void;
  /** 每次激活刷新获得权威书签快照后的可选同步回调 */
  onSnapshotChange?: (snapshot: BookmarkStoreSnapshot) => void;
  /** 完成 windowFocusOrOpenRepo 打开或聚焦后的回调 */
  onOpenRepo?: (result: OpenQuicklyOpenResult) => void;
  /** 可选注入系统原生文件夹选择器（供独立组件测试覆盖） */
  pickDirectory?: (options?: DirectoryPickerOptions) => Promise<DirectoryPickerOutcome>;
}

/** Open Quickly 执行器配置（供无头单测与组件内部共享调用） */
export interface OpenQuicklyExecutorOptions {
  focusOrOpenRepo?: (
    request: WindowFocusRequest,
  ) => Promise<WindowFocusResponse>;
  preferredWindowLabel?: string | null;
  now?: () => number;
}
