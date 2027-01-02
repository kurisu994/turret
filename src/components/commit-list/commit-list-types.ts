
// 提交历史列表公共类型与默认参数契约（纯类型/常量模块，不依赖组件）
import type {
  CommandError,
  HeadKind,
  RepoOperationKind,
} from '$lib/ipc';
import type {
  CommitHistoryCursor,
  CommitHistoryPage,
  CommitHistoryRequest,
  CommitSummaryEntry,
  RefTreeSnapshot,
} from '$lib/ipc_m11';
import type { FocusStore } from '$stores/focus.svelte';

export const DEFAULT_HISTORY_PAGE_LIMIT = 100;

/** 默认历史列表固定行高（逻辑像素） */
export const DEFAULT_COMMIT_ROW_HEIGHT = 44;

/** 默认历史列表视口高度（逻辑像素，用于 SSR 与首帧估算） */
export const DEFAULT_COMMIT_VIEWPORT_HEIGHT = 480;

/** 默认上下预渲染缓冲区行数 */
export const DEFAULT_COMMIT_OVERSCAN = 8;

/** 默认触底自动加载下一页的剩余像素阈值 */
export const DEFAULT_LOAD_MORE_THRESHOLD_PX = 160;

/** 历史分页拉取执行器签名 */
export type CommitHistoryFetcher = (
  request: CommitHistoryRequest,
) => Promise<CommitHistoryPage>;

/** 提交引用徽标类别 */
export type CommitRefBadgeKind = 'head' | 'local' | 'remote' | 'tag';

/** 解析后的单条提交引用徽标 */
export interface CommitRefBadge {
  raw: string;
  label: string;
  kind: CommitRefBadgeKind;
}

/** 引用筛选下拉选项结构 */
export interface CommitRefFilterOption {
  value: string | null;
  label: string;
  kind: CommitRefBadgeKind;
  isHead?: boolean;
}

/** 分页响应竞态校验失败原因 */
export type CommitListValidationFailureReason =
  | 'missing_context'
  | 'disposed'
  | 'generation_mismatch'
  | 'superseded_request'
  | 'repo_mismatch'
  | 'ref_mismatch'
  | 'request_id_mismatch';

/** 分页响应竞态校验结果 */
export type CommitListValidationResult =
  | { valid: true; reason: null }
  | { valid: false; reason: CommitListValidationFailureReason };

/** 在途历史分页请求身份快照 */
export interface ExpectedCommitHistoryContext {
  repoId: string;
  refName: string | null;
  requestId: string;
  generation: number;
  isLoadMore: boolean;
}

/** 虚拟窗口计算入参 */
export interface CommitVirtualWindowOptions {
  scrollTop?: number;
  viewportHeight?: number;
  rowHeight?: number;
  overscan?: number;
}

/** 虚拟窗口中的单条渲染项 */
export interface CommitVirtualWindowItem<T> {
  index: number;
  top: number;
  size: number;
  item: T;
}

/** 虚拟窗口计算结果 */
export interface CommitVirtualWindowSlice<T> {
  startIndex: number;
  endIndex: number;
  totalCount: number;
  totalHeight: number;
  offsetTop: number;
  items: CommitVirtualWindowItem<T>[];
}

/** 提交列表键盘导航裁决结果 */
export type CommitListKeyAction =
  | { type: 'select'; index: number; entry: CommitSummaryEntry }
  | { type: 'none' };

/** 提交列表控制器对外只读状态快照 */
export interface CommitListState {
  repoId: string | null;
  refName: string | null;
  entries: readonly CommitSummaryEntry[];
  nextCursor: CommitHistoryCursor | null;
  hasMore: boolean;
  selectedOid: string | null;
  loadingInitial: boolean;
  loadingMore: boolean;
  error: CommandError | null;
  stateVersion: number | null;
  generation: number;
  activeRequestId: string | null;
  droppedStaleCount: number;
  lastDroppedReason: CommitListValidationFailureReason | null;
  loadedPageCount: number;
}

/** 创建提交列表控制器的可选配置 */
export interface CommitListControllerOptions {
  fetcher?: CommitHistoryFetcher;
  pageLimit?: number;
  initialRepoId?: string | null;
  initialRefName?: string | null;
  initialSelectedOid?: string | null;
  autoSelectFirst?: boolean;
  onAutoSelect?: (entry: CommitSummaryEntry) => void;
  onChange?: (state: CommitListState) => void;
}

/** 提交列表状态与分页竞态控制器接口 */
export interface CommitListController {
  getState(): CommitListState;
  subscribe(listener: (state: CommitListState) => void): () => void;
  setContext(
    repoId: string | null,
    refName?: string | null,
    options?: { autoLoad?: boolean },
  ): Promise<CommitHistoryPage | null>;
  setRefName(
    refName: string | null,
    options?: { autoLoad?: boolean },
  ): Promise<CommitHistoryPage | null>;
  loadInitial(): Promise<CommitHistoryPage | null>;
  loadMore(): Promise<CommitHistoryPage | null>;
  refresh(): Promise<CommitHistoryPage | null>;
  selectCommit(oid: string | null): CommitSummaryEntry | null;
  clear(): void;
  dispose(): void;
}

/** CommitList 组件 Props 契约（供 App.svelte 接入与单测复用） */
export interface CommitListProps {
  /** 可注入外部控制器实例（单测或父级共享状态） */
  controller?: CommitListController;
  /** 当前活跃仓库 ID；变化或置为 null 时自动清空旧列表并递增代数 */
  repoId?: string | null;
  /** 当前筛选的引用名（null 表示默认 HEAD；配合 onRefChange 时为受控模式） */
  refName?: string | null;
  /** 可选引用树快照（用于渲染 ref 筛选下拉列表与精确区分本地/远端徽标） */
  refs?: RefTreeSnapshot | null;
  /** 可选自定义 ref 筛选选项列表（覆盖或补充 refs 自动推导项） */
  refOptions?: readonly CommitRefFilterOption[];
  /** 可选受控/直传提交列表（纯展示或 SSR 快照模式） */
  entries?: readonly CommitSummaryEntry[];
  /** 当前选中提交 OID（配合 onSelectCommit 时作为受控真值） */
  selectedOid?: string | null;
  /** 是否在首页加载完成且尚无选中时自动选中首条提交（默认 false） */
  autoSelectFirst?: boolean;
  /** 切换仓库或引用时是否自动拉取首页（默认 true） */
  autoLoad?: boolean;
  /** 可选外部定向刷新序号（值变化时在不销毁实例前提下触发同仓同 ref 刷新并保留有效选中，R1-P1-15） */
  refreshSeq?: number;
  /** 每页查询条数（1..=1000，默认 100） */
  pageLimit?: number;
  /** 虚拟滚动容器高度（逻辑像素，默认 480） */
  viewportHeight?: number;
  /** 单行固定高度（逻辑像素，默认 44） */
  rowHeight?: number;
  /** 可选覆盖提交图列最大宽度（逻辑像素；未传时按视口断点自动在 124px 与 96px 间同步） */
  graphMaxColumnWidth?: number;
  /** 上下预渲染缓冲区行数（默认 8） */
  overscan?: number;
  /** 初始滚动偏移（逻辑像素，默认 0） */
  initialScrollTop?: number;
  /** 触底自动加载下一页的距离阈值（逻辑像素，默认 160） */
  loadMoreThresholdPx?: number;
  /** 自定义历史分页请求执行器（缺省走 $lib/ipc_m11 的 repoListHistory） */
  fetcher?: CommitHistoryFetcher;
  /** 绑定的焦点 Store 实例（可选；提供时同步 commit_list 焦点作用域与可复制提交摘要） */
  focus?: FocusStore;
  /** 选中提交变化回调 */
  onSelectCommit?: (entry: CommitSummaryEntry | null) => void;
  /** 引用筛选切换回调 */
  onRefChange?: (refName: string | null) => void;
  /** 当前仓库 HEAD 类型（用于右键菜单写能力判断） */
  headKind?: HeadKind;
  /** 当前仓库进行中操作类型（用于右键菜单写能力判断） */
  operationKind?: RepoOperationKind;
  /** 仓库是否正处于忙碌/写操作阻断状态 */
  isWriteBlocked?: boolean;
  /** 写操作阻断原因提示 */
  writeBlockedReason?: string | null;
  /** 仓库是否处于 Wave 2B 恢复锁阻断状态 */
  needsRecovery?: boolean;
  /** 恢复锁阻断原因提示 */
  recoveryReason?: string | null;
  /** 复制提交完整 SHA 后的回调 */
  onCopyCommitSha?: (entry: CommitSummaryEntry, copied: boolean) => void;
  /** 右键菜单触发检出提交回调 */
  onCheckoutCommit?: (entry: CommitSummaryEntry) => void;
  /** 右键菜单触发从此提交新建分支回调 */
  onNewBranchFromCommit?: (entry: CommitSummaryEntry) => void;
  /** 右键菜单触发从此提交新建标签回调（12E.2） */
  onNewTagFromCommit?: (entry: CommitSummaryEntry) => void;
  /** 右键菜单触发打开 Revert 对话框回调 */
  onRequestRevertCommit?: (entry: CommitSummaryEntry) => void;
  /** 右键菜单触发打开 Reset 对话框回调 */
  onRequestResetCommit?: (entry: CommitSummaryEntry) => void;
}
