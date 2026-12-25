
// 提交详情与文件 Diff 控制器公共类型契约（纯类型模块，不依赖组件）
import type {
  CommandError,
  DiffBasis,
  DiffChunkSlice,
  DiffLine,
  DiffRequest,
  DiffResponse,
  FileChangeStatus,
} from '$lib/ipc';
import type {
  CommitDetailRequest,
  CommitDetailResponse,
  CommitFileEntry,
  CommitParentSummary,
  RefTreeSnapshot,
} from '$lib/ipc_m11';
import type { FocusStore } from '$stores/focus.svelte';
import type { Snippet } from 'svelte';
import type { HighlightedToken, ShikiThemeMode } from '../diff-viewer/shiki.worker';

/** Diff 展示布局模式 */
export type DiffViewMode = 'unified' | 'split';

/** 当前选中待检视的目标文件与仓库版本身份 */
export interface DiffSelectionTarget {
  repoId: string;
  repoPath: string;
  displayPath?: string;
  stateVersion: number;
  indexVersion: number;
}

/** Diff 响应竞态校验失败原因枚举 */
export type DiffResponseValidationFailureReason =
  | 'missing_target'
  | 'repo_mismatch'
  | 'path_mismatch'
  | 'basis_mismatch'
  | 'ignore_whitespace_mismatch'
  | 'stale_state_version'
  | 'stale_index_version'
  | 'request_id_mismatch'
  | 'chunk_index_mismatch'
  | 'hunk_index_mismatch'
  | 'source_fingerprint_mismatch';

/** Diff 响应竞态校验结果 */
export type DiffResponseValidationResult =
  | { valid: true; reason: null }
  | { valid: false; reason: DiffResponseValidationFailureReason };

/** 在途 Diff 请求的完整身份快照 */
export interface ExpectedDiffResponseContext {
  repoId: string;
  repoPath: string;
  basis: DiffBasis;
  ignoreWhitespace: boolean;
  stateVersion: number;
  indexVersion: number;
  requestId: string;
  hunkIndex?: number | null;
  chunkIndex?: number | null;
  expectedSourceFingerprint?: string | null;
}

/** Split 视图槽上下文载荷 */
export interface DiffViewerSplitSlotContext {
  diff: DiffResponse;
  highlightedLines: ReadonlyMap<string, readonly HighlightedToken[]>;
  expandedChunks: ReadonlyMap<string, readonly DiffLine[]>;
  expandingChunkKeys: ReadonlySet<string>;
  chunkErrors: ReadonlyMap<string, CommandError>;
  onExpandChunk: (slice: DiffChunkSlice) => Promise<void>;
  ignoreWhitespace: boolean;
  highlightLanguage: string;
  highlightPending: boolean;
}

/** DiffViewer 控制器只读状态快照 */
export interface DiffViewerState {
  target: DiffSelectionTarget | null;
  basis: DiffBasis;
  ignoreWhitespace: boolean;
  viewMode: DiffViewMode;
  theme: ShikiThemeMode;
  activeDiff: DiffResponse | null;
  loading: boolean;
  error: CommandError | null;
  activeRequestId: string | null;
  selectionGeneration: number;
  droppedStaleCount: number;
  lastDroppedReason: DiffResponseValidationFailureReason | null;
  expandedChunks: ReadonlyMap<string, readonly DiffLine[]>;
  expandingChunkKeys: ReadonlySet<string>;
  chunkErrors: ReadonlyMap<string, CommandError>;
  highlightedLines: ReadonlyMap<string, readonly HighlightedToken[]>;
  highlightLanguage: string;
  highlightPending: boolean;
  releasedPreviewHandles: string[];
}

/** DiffViewer 控制器接口（与内置 DiffViewer 对外契约结构一致） */
export interface DiffViewerController {
  getState(): DiffViewerState;
  subscribe(listener: (state: DiffViewerState) => void): () => void;
  setTarget(
    target: DiffSelectionTarget | null,
    options?: { basis?: DiffBasis; ignoreWhitespace?: boolean; autoFetch?: boolean },
  ): Promise<DiffResponse | null>;
  setBasis(basis: DiffBasis): Promise<DiffResponse | null>;
  setIgnoreWhitespace(ignoreWhitespace: boolean): Promise<DiffResponse | null>;
  setViewMode(viewMode: DiffViewMode): void;
  setTheme(theme: ShikiThemeMode): Promise<void>;
  loadDiff(): Promise<DiffResponse | null>;
  expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null>;
  applyExternalResponse(
    response: DiffResponse,
    expectedOverride?: Partial<ExpectedDiffResponseContext>,
  ): DiffResponseValidationResult;
  markPreviewHandlesHandedOff(diff: DiffResponse): void;
  releasePreviewHandle(previewHandle: string, ctx?: { repoId?: string }): Promise<void>;
  waitForHighlight(): Promise<void>;
  dispose(): void;
}

/** 单侧图片预览异步请求上下文 */
export interface ImagePreviewRequestContext {
  repoId: string;
  repoPath: string;
  basis: DiffBasis;
  stateVersion: number;
  indexVersion: number;
  side: 'old' | 'new';
  fingerprint: string;
  previewHandle: string;
  format: string;
}

/** 单侧图片预览可选响应元信息 */
export interface ImagePreviewPayloadMetadata {
  repoId?: string;
  basis?: DiffBasis;
  side?: 'old' | 'new';
  fingerprint?: string;
  previewHandle?: string;
  format?: string;
  width?: number;
  height?: number;
  byteSize?: number;
}

/** resolvePreview 拉取到的单侧原始二进制图片载荷 */
export interface ResolvePreviewResult {
  bytes: Uint8Array | ArrayBuffer;
  mimeType?: string;
  contentType?: string;
  metadata?: ImagePreviewPayloadMetadata;
}

/** 外部同步注入的预览来源输入 */
export type ImagePreviewSourceInput = ResolvePreviewResult | string;

/** 按上下文异步拉取单侧图片原始字节的执行器签名 */
export type ImagePreviewResolver = (
  ctx: ImagePreviewRequestContext,
) => Promise<ResolvePreviewResult | null>;

/** 释放不再使用的后端图片预览句柄回调签名 */
export type ImagePreviewReleaser = (
  previewHandle: string,
  ctx?: { repoId?: string },
) => void | Promise<void>;

export type CommitDetailFetcher = (
  request: CommitDetailRequest,
) => Promise<CommitDetailResponse>;

/** 提交文件 Diff 拉取执行器签名 */
export type CommitDiffFetcher = (request: DiffRequest) => Promise<DiffResponse>;

/** 提交详情响应竞态校验失败原因 */
export type CommitDetailValidationFailureReason =
  | 'missing_context'
  | 'disposed'
  | 'generation_mismatch'
  | 'superseded_request'
  | 'repo_mismatch'
  | 'commit_mismatch'
  | 'parent_mismatch'
  | 'request_id_mismatch';

/** 提交详情响应竞态校验结果 */
export type CommitDetailValidationResult =
  | { valid: true; reason: null }
  | { valid: false; reason: CommitDetailValidationFailureReason };

/** 提交文件 Diff 响应竞态校验失败原因 */
export type CommitDiffValidationFailureReason =
  | 'missing_context'
  | 'disposed'
  | 'generation_mismatch'
  | 'superseded_request'
  | 'repo_mismatch'
  | 'basis_mismatch'
  | 'commit_mismatch'
  | 'parent_mismatch'
  | 'path_mismatch'
  | 'ignore_whitespace_mismatch'
  | 'request_id_mismatch'
  | 'source_fingerprint_mismatch'
  | 'chunk_index_mismatch'
  | 'hunk_index_mismatch';

/** 提交文件 Diff 响应竞态校验结果 */
export type CommitDiffValidationResult =
  | { valid: true; reason: null }
  | { valid: false; reason: CommitDiffValidationFailureReason };

/** 在途提交详情请求的完整身份快照 */
export interface ExpectedCommitDetailContext {
  repoId: string;
  commitOid: string;
  requestedParentOid: string | null;
  requestId: string;
  detailSeq: number;
  generation: number;
}

/** 在途提交文件 Diff 请求的完整身份快照 */
export interface ExpectedCommitDiffContext {
  repoId: string;
  commitOid: string;
  parentOid: string | null;
  repoPath: string;
  ignoreWhitespace: boolean;
  stateVersion: number;
  indexVersion: number;
  requestId: string;
  diffSeq: number;
  generation: number;
  hunkIndex?: number | null;
  chunkIndex?: number | null;
  expectedSourceFingerprint?: string | null;
}

/** 提交父节点形态（根提交 / 单父普通提交 / 多父合并提交） */
export type CommitParentMode = 'root' | 'single' | 'merge';

/** 提交变更文件状态徽标展示元数据 */
export interface CommitFileStatusBadge {
  status: FileChangeStatus;
  code: string;
  label: string;
  tone:
    | 'neutral'
    | 'added'
    | 'modified'
    | 'deleted'
    | 'renamed'
    | 'untracked'
    | 'conflicted';
}

/** CommitDetails 控制器对外只读状态快照 */
export interface CommitDetailsState {
  repoId: string | null;
  commitOid: string | null;
  stateVersion: number;
  indexVersion: number;
  detail: CommitDetailResponse | null;
  detailLoading: boolean;
  detailError: CommandError | null;
  /** 同提交最近一次已获知的父节点摘要列表（切换 Parent 加载/失败时保留可切换选项，不携带旧文件集合） */
  availableParents: CommitParentSummary[];
  requestedParentOid: string | null;
  selectedParentOid: string | null;
  selectedFilePath: string | null;
  ignoreWhitespace: boolean;
  activeDiff: DiffResponse | null;
  /** 大 Diff 按 (hunkIndex:chunkIndex) 增量展开的已加载分片代码行映射 */
  expandedChunks: ReadonlyMap<string, readonly DiffLine[]>;
  /** 正在拉取中的分片键集合 */
  expandingChunkKeys: ReadonlySet<string>;
  /** 单分片展开失败错误映射（独立于主文件 Diff 失败，不遮蔽其余 Hunk） */
  chunkErrors: ReadonlyMap<string, CommandError>;
  diffLoading: boolean;
  diffError: CommandError | null;
  generation: number;
  detailSeq: number;
  diffSeq: number;
  activeDetailRequestId: string | null;
  activeDiffRequestId: string | null;
  droppedStaleDetailCount: number;
  lastDroppedDetailReason: CommitDetailValidationFailureReason | null;
  droppedStaleDiffCount: number;
  lastDroppedDiffReason: CommitDiffValidationFailureReason | null;
  releasedPreviewHandles: string[];
}

/** 创建提交详情控制器的可选配置 */
export interface CommitDetailsControllerOptions {
  detailFetcher?: CommitDetailFetcher;
  diffFetcher?: CommitDiffFetcher;
  releasePreview?: ImagePreviewReleaser;
  initialIgnoreWhitespace?: boolean;
  onChange?: (state: CommitDetailsState) => void;
}

/** 提交详情与文件 Diff 竞态控制器接口 */
export interface CommitDetailsController {
  getState(): CommitDetailsState;
  subscribe(listener: (state: CommitDetailsState) => void): () => void;
  setCommit(
    params: {
      repoId: string | null;
      commitOid: string | null;
      parentOid?: string | null;
      stateVersion?: number;
      indexVersion?: number;
    } | null,
    options?: { autoFetch?: boolean },
  ): Promise<CommitDetailResponse | null>;
  syncVersions(stateVersion: number, indexVersion: number): void;
  selectParent(parentOid: string | null): Promise<CommitDetailResponse | null>;
  selectFile(repoPath: string | null): Promise<DiffResponse | null>;
  setIgnoreWhitespace(ignoreWhitespace: boolean): Promise<DiffResponse | null>;
  expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null>;
  reloadDetail(): Promise<CommitDetailResponse | null>;
  reloadDiff(): Promise<DiffResponse | null>;
  /** 经控制器去重协调后释放单个图片预览句柄（与内置 DiffViewer 共享单次释放所有权） */
  releasePreviewHandle(previewHandle: string, ctx?: { repoId?: string }): Promise<void>;
  clear(): void;
  dispose(): void;
}

/** CommitDetails 组件 Props 契约（供 App.svelte 接入与单测复用） */
export interface CommitDetailsProps {
  /** 可注入外部控制器实例（单测或父级共享状态） */
  controller?: CommitDetailsController;
  /** 当前活跃仓库 ID；变化或置为 null 时立即清空详情与 Diff 状态 */
  repoId?: string | null;
  /** 当前选中的提交 OID；为空或变化时清空旧详情并重新拉取 */
  commitOid?: string | null;
  /** 可选外部初始指定父提交 OID */
  parentOid?: string | null;
  /** 当前仓库快照 stateVersion（透传给 basis:'Commit' 的 repo_get_diff 请求，默认 0） */
  stateVersion?: number;
  /** 当前仓库快照 indexVersion（透传给 basis:'Commit' 的 repo_get_diff 请求，默认 0） */
  indexVersion?: number;
  /** 可选受控直传 CommitDetailResponse（纯展示或 SSR 快照模式） */
  detail?: CommitDetailResponse | null;
  /** 可选受控直传当前文件 DiffResponse（纯展示或 SSR 快照模式） */
  diff?: DiffResponse | null;
  /** 可选引用树快照（用于精确区分详情内本地/远端徽标） */
  refs?: RefTreeSnapshot | null;
  /** 受控或初始 Diff 视图模式（unified / split） */
  viewMode?: DiffViewMode;
  /** 受控或初始忽略空白开关 */
  ignoreWhitespace?: boolean;
  /** 高亮明暗主题模式（默认 light） */
  theme?: ShikiThemeMode;
  /** 自定义提交详情拉取执行器（缺省走 $lib/ipc_m11 的 repoGetCommitDetail） */
  detailFetcher?: CommitDetailFetcher;
  /** 自定义提交文件 Diff 拉取执行器（缺省经 $lib/ipc 调用 repo_get_diff，basis:'Commit'） */
  diffFetcher?: CommitDiffFetcher;
  /** 透传给内置 DiffViewer 的异步图片预览解析器 */
  resolvePreview?: ImagePreviewResolver;
  /** 释放不再使用的图片预览句柄（同时用于迟到/被替换 Diff 清理与透传 DiffViewer） */
  releasePreview?: ImagePreviewReleaser;
  /** 可选透传给内置 DiffViewer 的同步预览来源 */
  previewSources?: Readonly<Record<string, ImagePreviewSourceInput>>;
  /** 可选文本复制执行器（用于复制完整 SHA，缺省调用 navigator.clipboard.writeText） */
  copyText?: (text: string) => void | Promise<void>;
  /** 绑定的焦点 Store 实例（可选；选中详情变更时同步可复制摘要） */
  focus?: FocusStore;
  /** 视图模式切换回调 */
  onViewModeChange?: (viewMode: DiffViewMode) => void;
  /** 忽略空白切换回调 */
  onIgnoreWhitespaceChange?: (ignoreWhitespace: boolean) => void;
  /** 切换 Parent 回调 */
  onParentChange?: (parentOid: string | null) => void;
  /** 选中变更文件回调 */
  onSelectFile?: (file: CommitFileEntry | null) => void;
  /** 复制完整 SHA 完成回调 */
  onCopySha?: (sha: string) => void;
  /** 透传给 DiffViewer 的自定义渲染槽 */
  imageSlot?: Snippet<[DiffResponse]>;
  metadataSlot?: Snippet<[DiffResponse]>;
  binarySlot?: Snippet<[DiffResponse]>;
  splitSlot?: Snippet<[DiffViewerSplitSlotContext]>;
}
