<script module lang="ts">
  // 提交详情检视器纯逻辑、Parent 切换重算与严格请求序号 + (repoId, commitOid, parentOid) 竞态防护控制器（11B.2 / b03）
  import {
    IPC_COMMANDS,
    getIpcTransportAdapter,
    invokeCommand,
    isTauriRuntime,
    normalizeCommandError,
    type CommandError,
    type DiffChunkSlice,
    type DiffLine,
    type DiffRequest,
    type DiffResponse,
    type FileChangeStatus,
  } from '$lib/ipc';
  import {
    repoGetCommitDetail,
    validateCommitDiffRequest,
    type CommitDetailRequest,
    type CommitDetailResponse,
    type CommitFileEntry,
    type CommitParentSummary,
    type RefTreeSnapshot,
  } from '$lib/ipc_m11';
  import type { FocusStore } from '$stores/focus.svelte';
  import type { Snippet } from 'svelte';
  import {
    extractDiffPreviewHandles,
    type DiffViewMode,
    type DiffViewerController,
    type DiffViewerSplitSlotContext,
    type DiffViewerState,
  } from '../diff-viewer/DiffViewer.svelte';
  import type {
    ImagePreviewReleaser,
    ImagePreviewResolver,
    ImagePreviewSourceInput,
  } from '../diff-viewer/ImageDiff.svelte';
  import type { HighlightedToken, ShikiThemeMode } from '../diff-viewer/shiki.worker';
  import { makeChunkKey } from '../diff-viewer/UnifiedDiff.svelte';
  import {
    formatCommitTimestamp,
    normalizeCommitOid,
    parseCommitRefBadges,
  } from './CommitList.svelte';

  /** 提交详情拉取执行器签名 */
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

  /** 规范化可选 OID（空或纯空白归为 null） */
  function normalizeOptionalOid(oid: string | null | undefined): string | null {
    if (typeof oid !== 'string') {
      return null;
    }
    const trimmed = oid.trim();
    return trimmed.length > 0 ? normalizeCommitOid(trimmed) : null;
  }

  /** 安全规范化非负整数版本号 */
  function normalizeVersion(value: number | undefined, fallback = 0): number {
    if (typeof value === 'number' && Number.isSafeInteger(value) && value >= 0) {
      return value;
    }
    return fallback;
  }

  /** 解析提交详情中的全部父节点摘要（缺省 parents 时从 parentOids 自动兜底） */
  export function resolveCommitParents(
    detail: CommitDetailResponse,
  ): CommitParentSummary[] {
    if (detail.parents.length > 0) {
      return detail.parents;
    }
    return detail.parentOids.map((oid) => ({
      oid,
      shortOid: oid.slice(0, 7),
      subject: '',
    }));
  }

  /** 判断当前提交父节点形态：根提交（0 父）/ 普通提交（1 父）/ 合并提交（2+ 父） */
  export function getCommitParentMode(detail: CommitDetailResponse): CommitParentMode {
    const count = Math.max(detail.parents.length, detail.parentOids.length);
    if (count === 0) {
      return 'root';
    }
    if (count === 1) {
      return 'single';
    }
    return 'merge';
  }

  /** 将提交变更文件状态映射为紧凑单字母徽标与中文语义 */
  export function getCommitFileStatusBadge(
    status: FileChangeStatus,
  ): CommitFileStatusBadge {
    switch (status) {
      case 'Unmodified':
        return { status, code: '·', label: '未变更', tone: 'neutral' };
      case 'Untracked':
        return { status, code: '?', label: '未跟踪', tone: 'untracked' };
      case 'Added':
        return { status, code: 'A', label: '新增', tone: 'added' };
      case 'Modified':
        return { status, code: 'M', label: '修改', tone: 'modified' };
      case 'Deleted':
        return { status, code: 'D', label: '删除', tone: 'deleted' };
      case 'Renamed':
        return { status, code: 'R', label: '重命名', tone: 'renamed' };
      case 'Copied':
        return { status, code: 'C', label: '复制', tone: 'added' };
      case 'TypeChanged':
        return { status, code: 'T', label: '类型变更', tone: 'modified' };
      case 'Conflicted':
        return { status, code: '!', label: '冲突', tone: 'conflicted' };
    }
  }

  /** 格式化提交文件增删行统计文案 */
  export function formatCommitDiffStats(file: CommitFileEntry): string {
    if (file.additions === null && file.deletions === null) {
      return '二进制';
    }
    const adds = file.additions ?? 0;
    const dels = file.deletions ?? 0;
    return `+${adds} -${dels}`;
  }

  /** 组装用于 edit.copy（commit_list 作用域）的提交详情纯文本摘要 */
  export function formatCommitCopySummary(detail: CommitDetailResponse): string {
    const lines: string[] = [
      `commit ${detail.commitOid}`,
      `Author: ${detail.authorName} <${detail.authorEmail}>`,
      `Date:   ${formatCommitTimestamp(detail.authorTimestampSec)}`,
      '',
      detail.subject,
    ];
    if (detail.body.length > 0) {
      lines.push('', detail.body);
    }
    return lines.join('\n');
  }

  /**
   * 严格校验 CommitDetailResponse 与在途上下文 `(repoId, commitOid, parentOid, requestId)` 绑定关系：
   * - 指定 `requestedParentOid` 时要求响应 `selectedParentOid` 精确一致；
   * - 未指定 `requestedParentOid` 时：根提交要求 `selectedParentOid === null`，非根提交要求其属于 `parentOids`。
   */
  export function validateCommitDetailResponse(
    response: CommitDetailResponse,
    expected: ExpectedCommitDetailContext | null,
  ): CommitDetailValidationResult {
    if (expected === null) {
      return { valid: false, reason: 'missing_context' };
    }
    if (response.repoId !== expected.repoId) {
      return { valid: false, reason: 'repo_mismatch' };
    }
    if (normalizeCommitOid(response.commitOid) !== normalizeCommitOid(expected.commitOid)) {
      return { valid: false, reason: 'commit_mismatch' };
    }
    if (
      typeof response.requestId !== 'string' ||
      response.requestId.length === 0 ||
      response.requestId !== expected.requestId
    ) {
      return { valid: false, reason: 'request_id_mismatch' };
    }

    const responseParent = normalizeOptionalOid(response.selectedParentOid);
    const expectedParent = normalizeOptionalOid(expected.requestedParentOid);

    if (expectedParent !== null) {
      if (responseParent !== expectedParent) {
        return { valid: false, reason: 'parent_mismatch' };
      }
    } else if (response.parentOids.length === 0) {
      if (responseParent !== null) {
        return { valid: false, reason: 'parent_mismatch' };
      }
    } else {
      const hasMatchingParent =
        responseParent !== null &&
        response.parentOids.some((oid) => normalizeCommitOid(oid) === responseParent);
      if (!hasMatchingParent) {
        return { valid: false, reason: 'parent_mismatch' };
      }
    }

    return { valid: true, reason: null };
  }

  /**
   * 严格校验提交文件 DiffResponse 与在途上下文 `(repoId, commitOid, parentOid, repoPath, requestId)` 绑定关系：
   * 确保迟到的不同提交、不同 Parent、不同文件或不同空白设置的 Diff 响应一律丢弃。
   */
  export function validateCommitDiffResponse(
    response: DiffResponse,
    expected: ExpectedCommitDiffContext | null,
  ): CommitDiffValidationResult {
    if (expected === null) {
      return { valid: false, reason: 'missing_context' };
    }
    if (response.repoId !== expected.repoId) {
      return { valid: false, reason: 'repo_mismatch' };
    }
    if (response.basis !== 'Commit') {
      return { valid: false, reason: 'basis_mismatch' };
    }
    if (response.repoPath !== expected.repoPath) {
      return { valid: false, reason: 'path_mismatch' };
    }
    if (response.ignoreWhitespace !== expected.ignoreWhitespace) {
      return { valid: false, reason: 'ignore_whitespace_mismatch' };
    }
    if (
      typeof response.requestId !== 'string' ||
      response.requestId.length === 0 ||
      response.requestId !== expected.requestId
    ) {
      return { valid: false, reason: 'request_id_mismatch' };
    }

    const responseCommit = normalizeOptionalOid(response.commitOid);
    if (responseCommit === null || responseCommit !== normalizeCommitOid(expected.commitOid)) {
      return { valid: false, reason: 'commit_mismatch' };
    }

    const responseParent = normalizeOptionalOid(response.parentOid);
    const expectedParent = normalizeOptionalOid(expected.parentOid);
    if (responseParent !== expectedParent) {
      return { valid: false, reason: 'parent_mismatch' };
    }

    if (
      typeof expected.expectedSourceFingerprint === 'string' &&
      expected.expectedSourceFingerprint.length > 0 &&
      response.sourceFingerprint !== expected.expectedSourceFingerprint
    ) {
      return { valid: false, reason: 'source_fingerprint_mismatch' };
    }

    const expectedChunkIndex = expected.chunkIndex ?? 0;
    if (response.chunkIndex !== expectedChunkIndex) {
      return { valid: false, reason: 'chunk_index_mismatch' };
    }

    if (
      expected.hunkIndex !== null &&
      expected.hunkIndex !== undefined &&
      response.chunks.length > 0 &&
      !response.chunks.every((slice) => slice.hunkIndex === expected.hunkIndex)
    ) {
      return { valid: false, reason: 'hunk_index_mismatch' };
    }

    return { valid: true, reason: null };
  }

  /**
   * 将单分片 Commit Diff 响应增量合并回初始基准 Diff（R1-P1-14）：
   * - 完整保留基准 Diff 的全部 Hunk/Chunk 目录与 summaryOnly 标志，绝不用单 Hunk 响应覆盖整个 activeDiff；
   * - 按 (hunkIndex, chunkIndex) 原地刷新对应分片元数据并升序排列；
   * - 汇总所有已展开分片的 lines，使读取 expandedChunks 或 activeDiff.lines 的消费方均保持一致。
   */
  export function mergeCommitDiffChunkResponse(
    baseDiff: DiffResponse,
    chunkResponse: DiffResponse,
    expandedChunks: ReadonlyMap<string, readonly DiffLine[]>,
  ): DiffResponse {
    const sliceMap = new Map<string, DiffChunkSlice>();
    for (const slice of baseDiff.chunks) {
      sliceMap.set(makeChunkKey(slice.hunkIndex, slice.chunkIndex), slice);
    }
    for (const slice of chunkResponse.chunks) {
      const key = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
      if (sliceMap.has(key) || baseDiff.chunks.length === 0) {
        sliceMap.set(key, slice);
      }
    }
    const mergedChunks = [...sliceMap.values()].sort((a, b) =>
      a.hunkIndex !== b.hunkIndex ? a.hunkIndex - b.hunkIndex : a.chunkIndex - b.chunkIndex,
    );

    const mergedLines: DiffLine[] = [];
    if (baseDiff.summaryOnly) {
      for (const slice of mergedChunks) {
        const loaded = expandedChunks.get(makeChunkKey(slice.hunkIndex, slice.chunkIndex));
        if (loaded !== undefined && loaded.length > 0) {
          mergedLines.push(...loaded);
        }
      }
    } else {
      mergedLines.push(...baseDiff.lines);
    }

    const uniqueHunkCount = new Set(mergedChunks.map((slice) => slice.hunkIndex)).size;

    return {
      ...baseDiff,
      chunks: mergedChunks,
      lines: mergedLines,
      hunkCount: Math.max(baseDiff.hunkCount, uniqueHunkCount),
    };
  }

  /** 默认提交详情拉取器：统一经由 $lib/ipc_m11 调用 repoGetCommitDetail */
  export function defaultCommitDetailFetcher(
    request: CommitDetailRequest,
  ): Promise<CommitDetailResponse> {
    return repoGetCommitDetail(request);
  }

  /** 默认提交文件 Diff 拉取器：前置执行 11P 冻结校验后经 $lib/ipc 调用 repo_get_diff */
  export async function defaultCommitDiffFetcher(
    request: DiffRequest,
  ): Promise<DiffResponse> {
    const validation = validateCommitDiffRequest(request);
    if (!validation.ok) {
      const err: CommandError = {
        code: 'InvalidInput',
        message: `${IPC_COMMANDS.REPO_GET_DIFF} 参数校验失败：${validation.errors.join('；')}`,
        retryable: false,
        details: {
          command: IPC_COMMANDS.REPO_GET_DIFF,
          errors: validation.errors,
        },
      };
      throw err;
    }
    return await invokeCommand(IPC_COMMANDS.REPO_GET_DIFF, { request });
  }

  /** 默认图片预览句柄释放器：非 Tauri 运行时安全静默忽略 */
  async function defaultReleaseCommitPreview(
    previewHandle: string,
    ctx?: { repoId?: string },
  ): Promise<void> {
    if (typeof previewHandle !== 'string' || previewHandle.trim().length === 0) {
      return;
    }
    if (!isTauriRuntime() && getIpcTransportAdapter() === null) {
      return;
    }
    try {
      await invokeCommand(IPC_COMMANDS.ACTION_DISPATCH, {
        actionId: `media.release:${previewHandle}`,
        repoId: ctx?.repoId ?? null,
      });
    } catch {
      // 句柄释放失败不阻断提交详情切换流程
    }
  }

  /**
   * 创建提交详情与文件 Diff 控制器：
   * - 统一管理详情请求序号 (`detailSeq`)、Diff 请求序号 (`diffSeq`) 与上下文代数 (`generation`)；
   * - 任何迟到的旧提交、旧 Parent、旧文件或跨仓响应一律丢弃并回收其图片预览句柄；
   * - 切换 Parent 后按新 parentOid 重算变更文件列表并重新拉取所选文件的 `basis:'Commit'` Diff；
   * - 切仓或 commitOid 为空时立即清空全部状态。
   */
  export function createCommitDetailsController(
    options: CommitDetailsControllerOptions = {},
  ): CommitDetailsController {
    const detailFetcher: CommitDetailFetcher =
      options.detailFetcher ?? defaultCommitDetailFetcher;
    const diffFetcher: CommitDiffFetcher =
      options.diffFetcher ?? defaultCommitDiffFetcher;
    const releasePreviewFn: ImagePreviewReleaser =
      options.releasePreview ?? defaultReleaseCommitPreview;

    let repoId: string | null = null;
    let commitOid: string | null = null;
    let stateVersion = 0;
    let indexVersion = 0;

    let detail: CommitDetailResponse | null = null;
    let detailLoading = false;
    let detailError: CommandError | null = null;
    let availableParents: CommitParentSummary[] = [];
    let requestedParentOid: string | null = null;
    let selectedParentOid: string | null = null;

    let selectedFilePath: string | null = null;
    let ignoreWhitespace = options.initialIgnoreWhitespace ?? false;
    let baseDiff: DiffResponse | null = null;
    let activeDiff: DiffResponse | null = null;
    let expandedChunks: ReadonlyMap<string, readonly DiffLine[]> = new Map();
    let expandingChunkKeys: ReadonlySet<string> = new Set();
    let chunkErrors: ReadonlyMap<string, CommandError> = new Map();
    let diffLoading = false;
    let diffError: CommandError | null = null;

    let generation = 1;
    let detailSeq = 0;
    let diffSeq = 0;
    let chunkRequestSeq = 0;
    let activeDetailPending: ExpectedCommitDetailContext | null = null;
    let activeDiffPending: ExpectedCommitDiffContext | null = null;

    let droppedStaleDetailCount = 0;
    let lastDroppedDetailReason: CommitDetailValidationFailureReason | null = null;
    let droppedStaleDiffCount = 0;
    let lastDroppedDiffReason: CommitDiffValidationFailureReason | null = null;

    const releasedPreviewHandleSet = new Set<string>();
    const releasedPreviewHandles: string[] = [];
    let disposed = false;

    const listeners = new Set<(state: CommitDetailsState) => void>();
    if (options.onChange) {
      listeners.add(options.onChange);
    }

    async function releaseHandleOnce(
      handle: string,
      ctx?: { repoId?: string },
    ): Promise<void> {
      const normalized = handle.trim();
      if (normalized.length === 0 || releasedPreviewHandleSet.has(normalized)) {
        return;
      }
      releasedPreviewHandleSet.add(normalized);
      releasedPreviewHandles.push(normalized);
      try {
        await releasePreviewFn(normalized, ctx);
      } catch {
        // 忽略释放回调异常
      }
    }

    function releaseDiffHandles(
      targetDiff: DiffResponse | null,
      keepDiff: DiffResponse | null,
    ): void {
      if (targetDiff === null) {
        return;
      }
      const keepSet = new Set<string>(extractDiffPreviewHandles(keepDiff));
      for (const handle of extractDiffPreviewHandles(targetDiff)) {
        if (!keepSet.has(handle)) {
          void releaseHandleOnce(handle, { repoId: targetDiff.repoId });
        }
      }
    }

    function snapshotState(): CommitDetailsState {
      return {
        repoId,
        commitOid,
        stateVersion,
        indexVersion,
        detail,
        detailLoading,
        detailError,
        availableParents: [...availableParents],
        requestedParentOid,
        selectedParentOid,
        selectedFilePath,
        ignoreWhitespace,
        activeDiff,
        expandedChunks,
        expandingChunkKeys,
        chunkErrors,
        diffLoading,
        diffError,
        generation,
        detailSeq,
        diffSeq,
        activeDetailRequestId: activeDetailPending?.requestId ?? null,
        activeDiffRequestId: activeDiffPending?.requestId ?? null,
        droppedStaleDetailCount,
        lastDroppedDetailReason,
        droppedStaleDiffCount,
        lastDroppedDiffReason,
        releasedPreviewHandles: [...releasedPreviewHandles],
      };
    }

    function emitChange(): void {
      const snap = snapshotState();
      for (const listener of listeners) {
        listener(snap);
      }
    }

    function resetChunkState(): void {
      expandedChunks = new Map();
      expandingChunkKeys = new Set();
      chunkErrors = new Map();
    }

    function clearDiffStateOnly(): void {
      diffSeq += 1;
      activeDiffPending = null;
      releaseDiffHandles(activeDiff, null);
      baseDiff = null;
      activeDiff = null;
      resetChunkState();
      diffLoading = false;
      diffError = null;
    }

    function resetAllContent(): void {
      detailSeq += 1;
      diffSeq += 1;
      activeDetailPending = null;
      activeDiffPending = null;
      releaseDiffHandles(activeDiff, null);
      detail = null;
      detailLoading = false;
      detailError = null;
      availableParents = [];
      requestedParentOid = null;
      selectedParentOid = null;
      selectedFilePath = null;
      baseDiff = null;
      activeDiff = null;
      resetChunkState();
      diffLoading = false;
      diffError = null;
    }

    async function fetchFileDiff(params: {
      repoPath: string;
    }): Promise<DiffResponse | null> {
      if (disposed || repoId === null || commitOid === null || params.repoPath.length === 0) {
        return null;
      }

      const capturedGeneration = generation;
      diffSeq += 1;
      const capturedDiffSeq = diffSeq;
      const capturedRepoId = repoId;
      const capturedCommitOid = commitOid;
      const capturedParentOid = selectedParentOid;
      const capturedIgnoreWhitespace = ignoreWhitespace;
      const capturedStateVersion = stateVersion;
      const capturedIndexVersion = indexVersion;
      const requestId = `commit-diff-${capturedGeneration}-${capturedDiffSeq}`;

      const expected: ExpectedCommitDiffContext = {
        repoId: capturedRepoId,
        commitOid: capturedCommitOid,
        parentOid: capturedParentOid,
        repoPath: params.repoPath,
        ignoreWhitespace: capturedIgnoreWhitespace,
        stateVersion: capturedStateVersion,
        indexVersion: capturedIndexVersion,
        requestId,
        diffSeq: capturedDiffSeq,
        generation: capturedGeneration,
        hunkIndex: null,
        chunkIndex: 0,
      };

      activeDiffPending = expected;
      releaseDiffHandles(activeDiff, null);
      baseDiff = null;
      activeDiff = null;
      resetChunkState();
      diffLoading = true;
      diffError = null;
      emitChange();

      const requestPayload: DiffRequest = {
        repoId: capturedRepoId,
        repoPath: params.repoPath,
        basis: 'Commit',
        ignoreWhitespace: capturedIgnoreWhitespace,
        stateVersion: capturedStateVersion,
        indexVersion: capturedIndexVersion,
        requestId,
        commitOid: capturedCommitOid,
        parentOid: capturedParentOid,
      };

      try {
        const response = await diffFetcher(requestPayload);

        // 竞态检查 1：组件销毁、上下文切走、或已有更新的 Diff 请求覆盖
        if (disposed) {
          releaseDiffHandles(response, activeDiff);
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'disposed';
          return null;
        }
        if (capturedGeneration !== generation) {
          releaseDiffHandles(response, activeDiff);
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'generation_mismatch';
          emitChange();
          return null;
        }
        if (
          capturedDiffSeq !== diffSeq ||
          activeDiffPending === null ||
          activeDiffPending.requestId !== requestId
        ) {
          releaseDiffHandles(response, activeDiff);
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'superseded_request';
          emitChange();
          return null;
        }

        // 竞态检查 2：严格校验响应体 (repoId, basis:'Commit', commitOid, parentOid, repoPath, requestId)
        const validation = validateCommitDiffResponse(response, expected);
        if (!validation.valid) {
          releaseDiffHandles(response, activeDiff);
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = validation.reason;
          diffLoading = false;
          activeDiffPending = null;
          emitChange();
          return null;
        }

        releaseDiffHandles(activeDiff, response);
        baseDiff = response;
        activeDiff = response;
        resetChunkState();
        diffLoading = false;
        diffError = null;
        activeDiffPending = null;
        emitChange();
        return response;
      } catch (err) {
        if (disposed) {
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'disposed';
          return null;
        }
        if (capturedGeneration !== generation) {
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'generation_mismatch';
          emitChange();
          return null;
        }
        if (
          capturedDiffSeq !== diffSeq ||
          activeDiffPending === null ||
          activeDiffPending.requestId !== requestId
        ) {
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'superseded_request';
          emitChange();
          return null;
        }

        diffLoading = false;
        activeDiffPending = null;
        diffError = normalizeCommandError(err);
        emitChange();
        return null;
      }
    }

    async function fetchDetail(
      targetParentOid: string | null,
      preferredFilePath: string | null = null,
    ): Promise<CommitDetailResponse | null> {
      if (disposed || repoId === null || commitOid === null) {
        return null;
      }

      const capturedGeneration = generation;
      detailSeq += 1;
      const capturedDetailSeq = detailSeq;
      const capturedRepoId = repoId;
      const capturedCommitOid = commitOid;
      const normalizedParent = normalizeOptionalOid(targetParentOid);
      const requestId = `commit-detail-${capturedGeneration}-${capturedDetailSeq}`;

      const expected: ExpectedCommitDetailContext = {
        repoId: capturedRepoId,
        commitOid: capturedCommitOid,
        requestedParentOid: normalizedParent,
        requestId,
        detailSeq: capturedDetailSeq,
        generation: capturedGeneration,
      };

      activeDetailPending = expected;
      requestedParentOid = normalizedParent;
      detailLoading = true;
      detailError = null;
      emitChange();

      const requestPayload: CommitDetailRequest = {
        repoId: capturedRepoId,
        commitOid: capturedCommitOid,
        parentOid: normalizedParent,
        requestId,
      };

      try {
        const response = await detailFetcher(requestPayload);

        // 竞态检查 1：销毁、跨仓/切提交/切父节点代数变更或已被更新请求覆盖
        if (disposed) {
          droppedStaleDetailCount += 1;
          lastDroppedDetailReason = 'disposed';
          return null;
        }
        if (capturedGeneration !== generation) {
          droppedStaleDetailCount += 1;
          lastDroppedDetailReason = 'generation_mismatch';
          emitChange();
          return null;
        }
        if (
          capturedDetailSeq !== detailSeq ||
          activeDetailPending === null ||
          activeDetailPending.requestId !== requestId
        ) {
          droppedStaleDetailCount += 1;
          lastDroppedDetailReason = 'superseded_request';
          emitChange();
          return null;
        }

        // 竞态检查 2：严格校验响应体 (repoId, commitOid, selectedParentOid, requestId)
        const validation = validateCommitDetailResponse(response, expected);
        if (!validation.valid) {
          droppedStaleDetailCount += 1;
          lastDroppedDetailReason = validation.reason;
          detailLoading = false;
          activeDetailPending = null;
          emitChange();
          return null;
        }

        // 原子落盘：Parent 选择、提交详情与文件列表作为一个一致快照提交（R1-P1-13）
        const resolvedParent = normalizeOptionalOid(response.selectedParentOid);
        detail = response;
        selectedParentOid = resolvedParent;
        requestedParentOid = resolvedParent;
        availableParents = resolveCommitParents(response);
        detailLoading = false;
        detailError = null;
        activeDetailPending = null;

        // 保留新文件列表中仍存在的原选中路径，否则默认选中首文件以展示 Diff
        const candidatePath = preferredFilePath ?? selectedFilePath;
        const nextFilePath =
          candidatePath !== null &&
          response.files.some((file) => file.repoPath === candidatePath)
            ? candidatePath
            : response.files.length > 0
              ? response.files[0].repoPath
              : null;
        selectedFilePath = nextFilePath;

        if (nextFilePath === null) {
          clearDiffStateOnly();
          emitChange();
          return response;
        }

        emitChange();
        void fetchFileDiff({ repoPath: nextFilePath });
        return response;
      } catch (err) {
        if (disposed) {
          droppedStaleDetailCount += 1;
          lastDroppedDetailReason = 'disposed';
          return null;
        }
        if (capturedGeneration !== generation) {
          droppedStaleDetailCount += 1;
          lastDroppedDetailReason = 'generation_mismatch';
          emitChange();
          return null;
        }
        if (
          capturedDetailSeq !== detailSeq ||
          activeDetailPending === null ||
          activeDetailPending.requestId !== requestId
        ) {
          droppedStaleDetailCount += 1;
          lastDroppedDetailReason = 'superseded_request';
          emitChange();
          return null;
        }

        detailLoading = false;
        activeDetailPending = null;
        detailError = normalizeCommandError(err);
        emitChange();
        return null;
      }
    }

    async function setCommit(
      params: {
        repoId: string | null;
        commitOid: string | null;
        parentOid?: string | null;
        stateVersion?: number;
        indexVersion?: number;
      } | null,
      setOptions: { autoFetch?: boolean } = {},
    ): Promise<CommitDetailResponse | null> {
      const nextRepoId =
        params !== null && typeof params.repoId === 'string' && params.repoId.trim().length > 0
          ? params.repoId.trim()
          : null;
      const nextCommitOid =
        nextRepoId !== null && params !== null ? normalizeOptionalOid(params.commitOid) : null;
      const hasExplicitParent = params !== null && params.parentOid !== undefined;
      const nextParentOid = hasExplicitParent ? normalizeOptionalOid(params.parentOid) : null;

      if (params !== null) {
        if (params.stateVersion !== undefined) {
          stateVersion = normalizeVersion(params.stateVersion, stateVersion);
        }
        if (params.indexVersion !== undefined) {
          indexVersion = normalizeVersion(params.indexVersion, indexVersion);
        }
      }

      // 空仓库或空提交：幂等清空状态并作废所有旧在途请求
      if (nextRepoId === null || nextCommitOid === null) {
        const alreadyEmpty =
          repoId === nextRepoId &&
          commitOid === null &&
          detail === null &&
          activeDiff === null &&
          !detailLoading &&
          !diffLoading &&
          detailError === null &&
          diffError === null;
        if (alreadyEmpty) {
          return null;
        }
        generation += 1;
        repoId = nextRepoId;
        commitOid = null;
        resetAllContent();
        emitChange();
        return null;
      }

      const sameRepoAndCommit =
        repoId === nextRepoId && commitOid === nextCommitOid;
      const sameParent =
        !hasExplicitParent ||
        nextParentOid === (requestedParentOid ?? selectedParentOid);

      if (sameRepoAndCommit && sameParent && (detail !== null || detailLoading)) {
        return detail;
      }

      generation += 1;
      repoId = nextRepoId;
      commitOid = nextCommitOid;
      resetAllContent();
      requestedParentOid = nextParentOid;
      // 未加载成功前绝不提前写入 selectedParentOid，保持 Parent 与详情/文件集合原子一致（R1-P1-13）
      selectedParentOid = null;
      emitChange();

      if (setOptions.autoFetch === false) {
        return null;
      }
      return await fetchDetail(nextParentOid);
    }

    function syncVersions(nextStateVersion: number, nextIndexVersion: number): void {
      stateVersion = normalizeVersion(nextStateVersion, stateVersion);
      indexVersion = normalizeVersion(nextIndexVersion, indexVersion);
    }

    async function selectParent(
      nextParentOidInput: string | null,
    ): Promise<CommitDetailResponse | null> {
      if (disposed || repoId === null || commitOid === null) {
        return null;
      }
      const normalizedNext = normalizeOptionalOid(nextParentOidInput);
      if (
        normalizedNext === selectedParentOid &&
        !detailLoading &&
        detail !== null &&
        detailError === null
      ) {
        return detail;
      }

      // 切换 Parent 原子清空旧父节点的详情、文件集合与 Diff，防止请求中或失败时出现“新 Parent 配旧文件列表”（R1-P1-13）
      const previousSelectedFilePath = selectedFilePath;
      if (detail !== null) {
        availableParents = resolveCommitParents(detail);
      }
      generation += 1;
      detailSeq += 1;
      activeDetailPending = null;
      clearDiffStateOnly();
      detail = null;
      selectedParentOid = null;
      selectedFilePath = null;
      requestedParentOid = normalizedNext;
      detailError = null;
      emitChange();

      return await fetchDetail(normalizedNext, previousSelectedFilePath);
    }

    async function selectFile(repoPath: string | null): Promise<DiffResponse | null> {
      if (disposed || repoId === null || commitOid === null) {
        return null;
      }
      const nextPath =
        typeof repoPath === 'string' && repoPath.length > 0 ? repoPath : null;
      if (nextPath === null) {
        selectedFilePath = null;
        clearDiffStateOnly();
        emitChange();
        return null;
      }
      if (
        selectedFilePath === nextPath &&
        (diffLoading || (activeDiff !== null && activeDiff.repoPath === nextPath))
      ) {
        return activeDiff;
      }
      selectedFilePath = nextPath;
      clearDiffStateOnly();
      emitChange();
      return await fetchFileDiff({ repoPath: nextPath });
    }

    async function setIgnoreWhitespace(nextValue: boolean): Promise<DiffResponse | null> {
      if (ignoreWhitespace === nextValue) {
        return activeDiff;
      }
      ignoreWhitespace = nextValue;
      if (selectedFilePath === null || repoId === null || commitOid === null) {
        emitChange();
        return null;
      }
      clearDiffStateOnly();
      emitChange();
      return await fetchFileDiff({ repoPath: selectedFilePath });
    }

    async function expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null> {
      if (
        disposed ||
        repoId === null ||
        commitOid === null ||
        selectedFilePath === null ||
        baseDiff === null
      ) {
        return null;
      }

      const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
      if (expandedChunks.has(chunkKey) || expandingChunkKeys.has(chunkKey)) {
        return activeDiff;
      }

      const capturedGeneration = generation;
      const capturedDiffSeq = diffSeq;
      const capturedBaseDiff = baseDiff;
      const capturedRepoId = capturedBaseDiff.repoId;
      const capturedCommitOid = normalizeOptionalOid(capturedBaseDiff.commitOid) ?? commitOid;
      const capturedParentOid = normalizeOptionalOid(capturedBaseDiff.parentOid);
      const capturedRepoPath = capturedBaseDiff.repoPath;
      const capturedIgnoreWhitespace = capturedBaseDiff.ignoreWhitespace;
      const capturedStateVersion = capturedBaseDiff.stateVersion;
      const capturedIndexVersion = capturedBaseDiff.indexVersion;

      chunkRequestSeq += 1;
      const requestId = `commit-diff-chunk-${capturedGeneration}-${capturedDiffSeq}-${chunkRequestSeq}`;

      const expected: ExpectedCommitDiffContext = {
        repoId: capturedRepoId,
        commitOid: capturedCommitOid,
        parentOid: capturedParentOid,
        repoPath: capturedRepoPath,
        ignoreWhitespace: capturedIgnoreWhitespace,
        stateVersion: capturedStateVersion,
        indexVersion: capturedIndexVersion,
        requestId,
        diffSeq: capturedDiffSeq,
        generation: capturedGeneration,
        hunkIndex: slice.hunkIndex,
        chunkIndex: slice.chunkIndex,
        expectedSourceFingerprint: capturedBaseDiff.sourceFingerprint,
      };

      const nextExpanding = new Set(expandingChunkKeys);
      nextExpanding.add(chunkKey);
      expandingChunkKeys = nextExpanding;

      if (chunkErrors.has(chunkKey)) {
        const nextErrors = new Map(chunkErrors);
        nextErrors.delete(chunkKey);
        chunkErrors = nextErrors;
      }
      emitChange();

      const requestPayload: DiffRequest = {
        repoId: capturedRepoId,
        repoPath: capturedRepoPath,
        basis: 'Commit',
        ignoreWhitespace: capturedIgnoreWhitespace,
        stateVersion: capturedStateVersion,
        indexVersion: capturedIndexVersion,
        requestId,
        commitOid: capturedCommitOid,
        parentOid: capturedParentOid,
        hunkIndex: slice.hunkIndex,
        chunkIndex: slice.chunkIndex,
      };

      try {
        const response = await diffFetcher(requestPayload);

        if (disposed) {
          releaseDiffHandles(response, activeDiff);
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'disposed';
          return null;
        }
        if (capturedGeneration !== generation) {
          releaseDiffHandles(response, activeDiff);
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'generation_mismatch';
          emitChange();
          return null;
        }
        if (capturedDiffSeq !== diffSeq) {
          releaseDiffHandles(response, activeDiff);
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'superseded_request';
          emitChange();
          return null;
        }
        if (
          baseDiff === null ||
          baseDiff.sourceFingerprint !== capturedBaseDiff.sourceFingerprint ||
          baseDiff.repoPath !== capturedRepoPath ||
          normalizeOptionalOid(baseDiff.parentOid) !== capturedParentOid
        ) {
          releaseDiffHandles(response, activeDiff);
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'source_fingerprint_mismatch';
          const cleanedExpanding = new Set(expandingChunkKeys);
          cleanedExpanding.delete(chunkKey);
          expandingChunkKeys = cleanedExpanding;
          emitChange();
          return null;
        }

        const validation = validateCommitDiffResponse(response, expected);
        if (!validation.valid) {
          releaseDiffHandles(response, activeDiff);
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = validation.reason;
          const cleanedExpanding = new Set(expandingChunkKeys);
          cleanedExpanding.delete(chunkKey);
          expandingChunkKeys = cleanedExpanding;
          emitChange();
          return null;
        }

        // 增量合并单分片响应到初始大 Diff 基准目录，绝不覆盖其余 Hunk（R1-P1-14）
        const nextExpanded = new Map(expandedChunks);
        nextExpanded.set(chunkKey, response.lines);
        expandedChunks = nextExpanded;

        const cleanedExpanding = new Set(expandingChunkKeys);
        cleanedExpanding.delete(chunkKey);
        expandingChunkKeys = cleanedExpanding;

        activeDiff = mergeCommitDiffChunkResponse(baseDiff, response, expandedChunks);
        emitChange();
        return activeDiff;
      } catch (err) {
        if (disposed) {
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'disposed';
          return null;
        }
        if (capturedGeneration !== generation) {
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'generation_mismatch';
          emitChange();
          return null;
        }
        if (capturedDiffSeq !== diffSeq) {
          droppedStaleDiffCount += 1;
          lastDroppedDiffReason = 'superseded_request';
          emitChange();
          return null;
        }

        const cleanedExpanding = new Set(expandingChunkKeys);
        cleanedExpanding.delete(chunkKey);
        expandingChunkKeys = cleanedExpanding;

        const nextErrors = new Map(chunkErrors);
        nextErrors.set(chunkKey, normalizeCommandError(err));
        chunkErrors = nextErrors;
        emitChange();
        return null;
      }
    }

    async function reloadDetail(): Promise<CommitDetailResponse | null> {
      if (disposed || repoId === null || commitOid === null) {
        return null;
      }
      const targetParent = requestedParentOid ?? selectedParentOid;
      const previousSelectedFilePath = selectedFilePath;
      if (detail !== null) {
        availableParents = resolveCommitParents(detail);
      }
      generation += 1;
      detailSeq += 1;
      activeDetailPending = null;
      clearDiffStateOnly();
      detail = null;
      selectedParentOid = null;
      selectedFilePath = null;
      detailError = null;
      emitChange();
      return await fetchDetail(targetParent, previousSelectedFilePath);
    }

    async function reloadDiff(): Promise<DiffResponse | null> {
      if (disposed || repoId === null || commitOid === null || selectedFilePath === null) {
        return null;
      }
      return await fetchFileDiff({ repoPath: selectedFilePath });
    }

    function clear(): void {
      generation += 1;
      repoId = null;
      commitOid = null;
      resetAllContent();
      emitChange();
    }

    function subscribe(listener: (state: CommitDetailsState) => void): () => void {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    }

    function dispose(): void {
      if (disposed) {
        return;
      }
      disposed = true;
      generation += 1;
      detailSeq += 1;
      diffSeq += 1;
      activeDetailPending = null;
      activeDiffPending = null;
      releaseDiffHandles(activeDiff, null);
      baseDiff = null;
      activeDiff = null;
      resetChunkState();
      listeners.clear();
    }

    return {
      getState: snapshotState,
      subscribe,
      setCommit,
      syncVersions,
      selectParent,
      selectFile,
      setIgnoreWhitespace,
      expandChunk,
      reloadDetail,
      reloadDiff,
      releasePreviewHandle: releaseHandleOnce,
      clear,
      dispose,
    };
  }
</script>

<script lang="ts">
  // 提交详情检视器组件：展示作者/提交者、完整 SHA（含复制）、完整说明、ref 徽标、Parent 切换与变更文件 Diff
  import { onDestroy, untrack } from 'svelte';
  import DiffViewer from '../diff-viewer/DiffViewer.svelte';

  let {
    controller,
    repoId = undefined,
    commitOid = undefined,
    parentOid = undefined,
    stateVersion = 0,
    indexVersion = 0,
    detail = undefined,
    diff = undefined,
    refs = null,
    viewMode = undefined,
    ignoreWhitespace = undefined,
    theme = 'light',
    detailFetcher = undefined,
    diffFetcher = undefined,
    resolvePreview = undefined,
    releasePreview = undefined,
    previewSources = undefined,
    copyText = undefined,
    focus = undefined,
    onViewModeChange = undefined,
    onIgnoreWhitespaceChange = undefined,
    onParentChange = undefined,
    onSelectFile = undefined,
    onCopySha = undefined,
    imageSlot = undefined,
    metadataSlot = undefined,
    binarySlot = undefined,
    splitSlot = undefined,
  }: CommitDetailsProps = $props();

  let ownedController = $state<CommitDetailsController | null>(null);
  let controllerVersion = $state<number>(0);

  let localViewMode = $state<DiffViewMode>('unified');
  let localIgnoreWhitespace = $state<boolean>(false);
  let localSelectedFilePath = $state<string | null>(null);
  let copiedSha = $state<string | null>(null);
  let copyResetTimer: ReturnType<typeof setTimeout> | null = null;

  let lastAppliedParentProp: string | null | undefined = undefined;
  let lastAppliedIwProp: boolean | undefined = undefined;

  const isViewModeControlled = $derived<boolean>(
    viewMode !== undefined && onViewModeChange !== undefined,
  );
  const isIgnoreWhitespaceControlled = $derived<boolean>(
    ignoreWhitespace !== undefined && onIgnoreWhitespaceChange !== undefined,
  );
  const shouldOwnController = $derived<boolean>(
    controller === undefined && detail === undefined,
  );

  onDestroy(() => {
    if (copyResetTimer !== null) {
      clearTimeout(copyResetTimer);
      copyResetTimer = null;
    }
  });

  // 客户端按需自建内部控制器，并在依赖实例变化或卸载时清理
  $effect(() => {
    if (!shouldOwnController) {
      ownedController = null;
      return;
    }
    const currentDetailFetcher = detailFetcher;
    const currentDiffFetcher = diffFetcher;
    const currentRelease = releasePreview;
    const initIw = untrack(() => ignoreWhitespace ?? false);
    const created = createCommitDetailsController({
      detailFetcher: currentDetailFetcher,
      diffFetcher: currentDiffFetcher,
      releasePreview: currentRelease,
      initialIgnoreWhitespace: initIw,
    });
    ownedController = created;
    return () => {
      created.dispose();
      if (ownedController === created) {
        ownedController = null;
      }
    };
  });

  const activeController = $derived<CommitDetailsController | null>(
    controller ?? ownedController,
  );

  // 订阅控制器状态快照变更
  $effect(() => {
    const current = activeController;
    if (current === null) {
      return;
    }
    const unsub = current.subscribe(() => {
      untrack(() => {
        controllerVersion += 1;
      });
    });
    untrack(() => {
      controllerVersion += 1;
    });
    return () => {
      unsub();
    };
  });

  // 同步外部仓库版本号到控制器，不打断同一不可变提交的已加载详情
  $effect(() => {
    const current = activeController;
    const nextStateVersion = stateVersion;
    const nextIndexVersion = indexVersion;
    if (current === null) {
      return;
    }
    untrack(() => {
      current.syncVersions(nextStateVersion, nextIndexVersion);
    });
  });

  // 同步外部 repoId / commitOid / parentOid 到控制器，切仓或空提交立即清空状态
  $effect(() => {
    const current = activeController;
    const hasRepoOrCommitProp = repoId !== undefined || commitOid !== undefined;
    const rawRepoId = repoId;
    const rawCommitOid = commitOid;
    const nextParentProp = parentOid;
    const currentStateVer = untrack(() => stateVersion);
    const currentIndexVer = untrack(() => indexVersion);

    untrack(() => {
      if (!hasRepoOrCommitProp) {
        return;
      }
      const parentPropChanged =
        nextParentProp !== undefined && nextParentProp !== lastAppliedParentProp;
      if (parentPropChanged) {
        lastAppliedParentProp = nextParentProp;
      }
      if (current === null) {
        return;
      }
      const prevState = current.getState();
      const resolvedRepoId =
        rawRepoId !== undefined
          ? typeof rawRepoId === 'string' && rawRepoId.trim().length > 0
            ? rawRepoId.trim()
            : null
          : prevState.repoId;
      const resolvedCommitOid =
        rawCommitOid !== undefined
          ? typeof rawCommitOid === 'string' && rawCommitOid.trim().length > 0
            ? rawCommitOid.trim()
            : null
          : prevState.commitOid;

      void current.setCommit({
        repoId: resolvedRepoId,
        commitOid: resolvedCommitOid,
        ...(parentPropChanged ? { parentOid: nextParentProp } : {}),
        stateVersion: currentStateVer,
        indexVersion: currentIndexVer,
      });
    });
  });

  // 同步外部 ignoreWhitespace 开关到控制器
  $effect(() => {
    const current = activeController;
    const nextIw = ignoreWhitespace;
    const iwControlled = isIgnoreWhitespaceControlled;

    untrack(() => {
      const shouldSync =
        nextIw !== undefined && (iwControlled || nextIw !== lastAppliedIwProp);
      if (!shouldSync) {
        return;
      }
      lastAppliedIwProp = nextIw;
      if (current !== null) {
        void current.setIgnoreWhitespace(nextIw);
      } else if (!iwControlled) {
        localIgnoreWhitespace = nextIw;
      }
    });
  });

  const controllerState = $derived.by<CommitDetailsState | null>(() => {
    void controllerVersion;
    return activeController !== null ? activeController.getState() : null;
  });

  const activeDetail = $derived<CommitDetailResponse | null>(
    detail !== undefined ? detail : (controllerState?.detail ?? null),
  );

  const activeDiff = $derived<DiffResponse | null>(
    diff !== undefined ? diff : (controllerState?.activeDiff ?? null),
  );

  const isDetailLoading = $derived<boolean>(controllerState?.detailLoading ?? false);
  const detailError = $derived<CommandError | null>(controllerState?.detailError ?? null);
  const isDiffLoading = $derived<boolean>(controllerState?.diffLoading ?? false);
  const diffError = $derived<CommandError | null>(controllerState?.diffError ?? null);

  const activeSelectedParentOid = $derived<string | null>(
    activeDetail !== null
      ? (controllerState !== null
          ? (controllerState.selectedParentOid ?? activeDetail.selectedParentOid ?? null)
          : (activeDetail.selectedParentOid ?? null))
      : null,
  );

  const activeSelectedFilePath = $derived.by<string | null>(() => {
    if (controllerState !== null) {
      return controllerState.selectedFilePath;
    }
    if (activeDetail === null) {
      return null;
    }
    if (
      localSelectedFilePath !== null &&
      activeDetail.files.some((file) => file.repoPath === localSelectedFilePath)
    ) {
      return localSelectedFilePath;
    }
    return activeDetail.files[0]?.repoPath ?? null;
  });

  // 与控制器共享去重释放表，避免控制器与内置 DiffViewer 重复释放同一图片预览句柄
  const coordinatedReleasePreview: ImagePreviewReleaser = (
    previewHandle: string,
    ctx?: { repoId?: string },
  ): Promise<void> => {
    const ctrl = untrack(() => activeController);
    if (ctrl !== null) {
      return ctrl.releasePreviewHandle(previewHandle, ctx);
    }
    const externalReleaser = untrack(() => releasePreview);
    if (externalReleaser) {
      return Promise.resolve(externalReleaser(previewHandle, ctx));
    }
    return defaultReleaseCommitPreview(previewHandle, ctx);
  };

  const activeViewMode = $derived<DiffViewMode>(
    isViewModeControlled ? (viewMode ?? 'unified') : (viewMode ?? localViewMode),
  );

  const activeIgnoreWhitespace = $derived<boolean>(
    isIgnoreWhitespaceControlled
      ? (ignoreWhitespace ?? false)
      : controllerState !== null
        ? controllerState.ignoreWhitespace
        : localIgnoreWhitespace,
  );

  const EMPTY_HIGHLIGHTED_LINES: ReadonlyMap<string, readonly HighlightedToken[]> = new Map();

  // 将 CommitDetailsController 桥接为轻量 DiffViewerController，把增量展开分片态透传给内置 UnifiedDiff（R1-P1-14）
  const diffViewerBridge = $derived.by<DiffViewerController | undefined>(() => {
    const ctrl = activeController;
    const hasExternalDiffProp = diff !== undefined;
    if (ctrl === null || hasExternalDiffProp) {
      return undefined;
    }

    const nonNullCtrl: CommitDetailsController = ctrl;

    function buildBridgeState(): DiffViewerState {
      const state = nonNullCtrl.getState();
      return {
        target:
          state.repoId !== null && state.selectedFilePath !== null
            ? {
                repoId: state.repoId,
                repoPath: state.selectedFilePath,
                stateVersion: state.stateVersion,
                indexVersion: state.indexVersion,
              }
            : null,
        basis: 'Commit',
        ignoreWhitespace: state.ignoreWhitespace,
        viewMode: untrack(() => activeViewMode),
        theme: untrack(() => theme),
        activeDiff: state.activeDiff,
        loading: false,
        error: null,
        activeRequestId: state.activeDiffRequestId,
        selectionGeneration: state.generation,
        droppedStaleCount: state.droppedStaleDiffCount,
        lastDroppedReason: null,
        expandedChunks: state.expandedChunks,
        expandingChunkKeys: state.expandingChunkKeys,
        chunkErrors: state.chunkErrors,
        highlightedLines: EMPTY_HIGHLIGHTED_LINES,
        highlightLanguage: '',
        highlightPending: false,
        releasedPreviewHandles: state.releasedPreviewHandles,
      };
    }

    return {
      getState: buildBridgeState,
      subscribe: (listener) =>
        ctrl.subscribe(() => {
          listener(buildBridgeState());
        }),
      setTarget: () => Promise.resolve(ctrl.getState().activeDiff),
      setBasis: () => Promise.resolve(ctrl.getState().activeDiff),
      setIgnoreWhitespace: () => Promise.resolve(ctrl.getState().activeDiff),
      setViewMode: () => {
        // 视图模式由 CommitDetails 受控透传管理
      },
      setTheme: () => Promise.resolve(),
      loadDiff: () => ctrl.reloadDiff(),
      expandChunk: (slice) => ctrl.expandChunk(slice),
      applyExternalResponse: () => ({ valid: false, reason: 'missing_target' }),
      markPreviewHandlesHandedOff: () => {
        // 句柄释放去重由 CommitDetailsController 与 coordinatedReleasePreview 统一托管
      },
      releasePreviewHandle: (previewHandle, ctx) =>
        ctrl.releasePreviewHandle(previewHandle, ctx),
      waitForHighlight: () => Promise.resolve(),
      dispose: () => {
        // 控制器生命周期由 CommitDetails 托管，不由子 DiffViewer 销毁
      },
    };
  });

  const resolvedParents = $derived<CommitParentSummary[]>(
    activeDetail !== null
      ? resolveCommitParents(activeDetail)
      : (controllerState?.availableParents ?? []),
  );

  const parentMode = $derived<CommitParentMode>(
    activeDetail !== null ? getCommitParentMode(activeDetail) : 'root',
  );

  const detailBadges = $derived(
    activeDetail !== null
      ? parseCommitRefBadges(activeDetail.refBadges, { refs })
      : [],
  );

  const hasDistinctCommitter = $derived<boolean>(
    activeDetail !== null &&
      (activeDetail.committerName !== activeDetail.authorName ||
        activeDetail.committerEmail !== activeDetail.authorEmail ||
        activeDetail.committerTimestampSec !== activeDetail.authorTimestampSec),
  );

  // 将当前提交详情摘要同步到 focusStore，支持 commit_list 作用域下 edit.copy
  $effect(() => {
    const targetFocus = focus;
    const currentDetail = activeDetail;
    if (!targetFocus) {
      return;
    }
    untrack(() => {
      targetFocus.setSelectedCommitDetailsText(
        currentDetail !== null ? formatCommitCopySummary(currentDetail) : '',
      );
    });
  });

  function handleSelectParent(nextParentOid: string): void {
    onParentChange?.(nextParentOid);
    if (activeController !== null) {
      void activeController.selectParent(nextParentOid);
    }
  }

  function handleSelectFile(file: CommitFileEntry): void {
    onSelectFile?.(file);
    if (activeController !== null) {
      void activeController.selectFile(file.repoPath);
    } else {
      localSelectedFilePath = file.repoPath;
    }
  }

  function handleFileListKeyDown(event: KeyboardEvent): void {
    if (activeDetail === null || activeDetail.files.length === 0) {
      return;
    }
    if (event.metaKey || event.ctrlKey || event.altKey || event.defaultPrevented) {
      return;
    }
    const files = activeDetail.files;
    const currentIndex =
      activeSelectedFilePath !== null
        ? files.findIndex((item) => item.repoPath === activeSelectedFilePath)
        : -1;

    let nextIndex = -1;
    if (event.key === 'ArrowDown') {
      nextIndex = Math.min(files.length - 1, currentIndex < 0 ? 0 : currentIndex + 1);
    } else if (event.key === 'ArrowUp') {
      nextIndex = currentIndex < 0 ? files.length - 1 : Math.max(0, currentIndex - 1);
    } else if (event.key === 'Home') {
      nextIndex = 0;
    } else if (event.key === 'End') {
      nextIndex = files.length - 1;
    }

    if (nextIndex >= 0 && files[nextIndex] !== undefined) {
      event.preventDefault();
      handleSelectFile(files[nextIndex]);
    }
  }

  function handleViewModeChange(nextMode: DiffViewMode): void {
    onViewModeChange?.(nextMode);
    if (!isViewModeControlled) {
      localViewMode = nextMode;
    }
  }

  function handleIgnoreWhitespaceChange(nextValue: boolean): void {
    onIgnoreWhitespaceChange?.(nextValue);
    if (isIgnoreWhitespaceControlled) {
      return;
    }
    if (activeController !== null) {
      void activeController.setIgnoreWhitespace(nextValue);
    } else {
      localIgnoreWhitespace = nextValue;
    }
  }

  async function handleExpandChunk(slice: DiffChunkSlice): Promise<void> {
    if (activeController !== null) {
      await activeController.expandChunk(slice);
    }
  }

  async function handleCopySha(): Promise<void> {
    if (activeDetail === null) {
      return;
    }
    const sha = activeDetail.commitOid;
    try {
      if (copyText) {
        await copyText(sha);
      } else if (
        typeof navigator !== 'undefined' &&
        navigator.clipboard &&
        typeof navigator.clipboard.writeText === 'function'
      ) {
        await navigator.clipboard.writeText(sha);
      }
      copiedSha = sha;
      onCopySha?.(sha);
      if (copyResetTimer !== null) {
        clearTimeout(copyResetTimer);
      }
      copyResetTimer = setTimeout(() => {
        copiedSha = null;
        copyResetTimer = null;
      }, 1500);
    } catch {
      // 剪贴板权限受限时静默降级，不中断详情查看
    }
  }

  function handleRetryDetail(): void {
    if (activeController !== null) {
      void activeController.reloadDetail();
    }
  }

  function handleRetryDiff(): void {
    if (activeController !== null) {
      void activeController.reloadDiff();
    }
  }
</script>

<section
  class="commit-details-root"
  data-testid="commit-details-root"
  data-focus-scope="diff_viewer"
  data-repo-id={activeDetail?.repoId ?? controllerState?.repoId ?? repoId ?? ''}
  data-commit-oid={activeDetail?.commitOid ?? controllerState?.commitOid ?? commitOid ?? ''}
  data-selected-parent-oid={activeSelectedParentOid ?? ''}
  data-parent-mode={activeDetail !== null ? parentMode : 'none'}
  aria-label="提交详情与变更检视器"
>
  {#if isDetailLoading && activeDetail === null}
    <div
      class="state-panel"
      data-testid="commit-details-loading"
      role="status"
      aria-live="polite"
    >
      <div>正在加载提交详情...</div>
      {#if resolvedParents.length >= 2}
        <div
          class="parent-selector-bar state-parent-bar"
          data-testid="commit-parent-selector"
          data-parent-mode="merge"
        >
          <span class="parent-bar-label">对比父节点</span>
          <div
            class="parent-selector-group"
            role="group"
            aria-label="选择合并提交对比父节点"
            data-testid="commit-parent-selector-group"
          >
            {#each resolvedParents as parent, idx (parent.oid)}
              <button
                type="button"
                class="parent-btn"
                data-testid={`commit-parent-option-${idx}`}
                data-parent-oid={parent.oid}
                aria-pressed={false}
                onclick={() => handleSelectParent(parent.oid)}
              >
                <span class="parent-index">P{idx + 1}</span>
                <code class="parent-sha">{parent.shortOid}</code>
                {#if parent.subject}
                  <span class="parent-subject">{parent.subject}</span>
                {/if}
              </button>
            {/each}
          </div>
          <span class="inline-status" data-testid="commit-parent-loading" role="status">
            切换父节点中...
          </span>
        </div>
      {/if}
    </div>
  {:else if detailError !== null && activeDetail === null}
    <div
      class="state-panel state-panel-error"
      data-testid="commit-details-error"
      data-error-code={detailError.code}
      role="alert"
    >
      <div class="state-header">
        <strong>无法加载提交详情 [{detailError.code}]</strong>
        {#if activeController !== null}
          <button
            type="button"
            class="action-btn"
            data-testid="commit-details-retry-btn"
            onclick={handleRetryDetail}
          >
            重试
          </button>
        {/if}
      </div>
      <p class="state-desc">{detailError.message}</p>
      {#if resolvedParents.length >= 2}
        <div
          class="parent-selector-bar state-parent-bar"
          data-testid="commit-parent-selector"
          data-parent-mode="merge"
        >
          <span class="parent-bar-label">切换其他父节点</span>
          <div
            class="parent-selector-group"
            role="group"
            aria-label="选择合并提交对比父节点"
            data-testid="commit-parent-selector-group"
          >
            {#each resolvedParents as parent, idx (parent.oid)}
              <button
                type="button"
                class="parent-btn"
                data-testid={`commit-parent-option-${idx}`}
                data-parent-oid={parent.oid}
                aria-pressed={false}
                onclick={() => handleSelectParent(parent.oid)}
              >
                <span class="parent-index">P{idx + 1}</span>
                <code class="parent-sha">{parent.shortOid}</code>
                {#if parent.subject}
                  <span class="parent-subject">{parent.subject}</span>
                {/if}
              </button>
            {/each}
          </div>
        </div>
      {/if}
    </div>
  {:else if activeDetail === null}
    <div class="state-panel state-panel-empty" data-testid="commit-details-empty">
      请从提交历史列表选择一条提交以查看详情与文件变更。
    </div>
  {:else}
    <!-- 提交头信息：完整 SHA、复制按钮、ref 徽标、完整提交说明、作者/提交者与 Parent 选择器 -->
    <header class="commit-header" data-testid="commit-details-header">
      <div class="sha-and-badges-row">
        <div class="sha-group">
          <code
            class="full-sha commit-details-selectable"
            data-testid="commit-detail-sha"
            title={activeDetail.commitOid}
          >
            {activeDetail.commitOid}
          </code>
          <button
            type="button"
            class="action-btn"
            data-testid="commit-copy-sha-btn"
            aria-label="复制完整提交 SHA"
            onclick={() => {
              void handleCopySha();
            }}
          >
            {copiedSha === activeDetail.commitOid ? '已复制' : '复制 SHA'}
          </button>
        </div>

        {#if detailBadges.length > 0}
          <div class="detail-badges" data-testid="commit-detail-ref-badges">
            {#each detailBadges as badge (`${badge.kind}:${badge.label}`)}
              <span
                class={[
                  'ref-badge',
                  badge.kind === 'head' && 'ref-badge-head',
                  badge.kind === 'local' && 'ref-badge-local',
                  badge.kind === 'remote' && 'ref-badge-remote',
                  badge.kind === 'tag' && 'ref-badge-tag',
                ]}
                data-testid="commit-detail-ref-badge"
                data-badge-kind={badge.kind}
                title={badge.raw}
              >
                {badge.label}
              </span>
            {/each}
          </div>
        {/if}
      </div>

      <div class="commit-message-block" data-testid="commit-detail-message">
        <h2
          class="commit-subject commit-details-selectable"
          data-testid="commit-detail-subject"
        >
          {activeDetail.subject.length > 0 ? activeDetail.subject : '(无提交说明)'}
        </h2>
        {#if activeDetail.body.length > 0}
          <pre
            class="commit-body commit-details-selectable"
            data-testid="commit-detail-body"
          >{activeDetail.body}</pre>
        {/if}
      </div>

      <dl class="commit-people-grid" data-testid="commit-detail-people">
        <dt>Author</dt>
        <dd class="commit-details-selectable" data-testid="commit-detail-author">
          <span class="person-name">{activeDetail.authorName}</span>
          {#if activeDetail.authorEmail}
            <span class="person-email">&lt;{activeDetail.authorEmail}&gt;</span>
          {/if}
          <span class="person-time">
            {formatCommitTimestamp(activeDetail.authorTimestampSec)}
          </span>
        </dd>

        <dt>{hasDistinctCommitter ? 'Committer' : 'Committer（同作者）'}</dt>
        <dd class="commit-details-selectable" data-testid="commit-detail-committer">
          <span class="person-name">{activeDetail.committerName}</span>
          {#if activeDetail.committerEmail}
            <span class="person-email">&lt;{activeDetail.committerEmail}&gt;</span>
          {/if}
          <span class="person-time">
            {formatCommitTimestamp(activeDetail.committerTimestampSec)}
          </span>
        </dd>
      </dl>

      <!-- Parent 对比基准选择器：0 父根提交 / 1 父普通提交 / 多父合并提交 -->
      <div
        class="parent-selector-bar"
        data-testid="commit-parent-selector"
        data-parent-mode={parentMode}
      >
        <span class="parent-bar-label">对比父节点</span>

        {#if parentMode === 'root'}
          <span
            class="parent-chip parent-chip-root"
            data-testid="commit-root-parent-label"
          >
            根提交（相对空树）
          </span>
        {:else if parentMode === 'single'}
          {@const singleParent = resolvedParents[0]}
          <span
            class="parent-chip"
            data-testid="commit-single-parent-label"
            data-parent-oid={singleParent.oid}
          >
            <code class="parent-sha">{singleParent.shortOid}</code>
            {#if singleParent.subject}
              <span class="parent-subject">{singleParent.subject}</span>
            {/if}
          </span>
        {:else}
          <div
            class="parent-selector-group"
            role="group"
            aria-label="选择合并提交对比父节点"
            data-testid="commit-parent-selector-group"
          >
            {#each resolvedParents as parent, idx (parent.oid)}
              {@const isParentSelected =
                activeSelectedParentOid !== null &&
                normalizeCommitOid(parent.oid) === normalizeCommitOid(activeSelectedParentOid)}
              <button
                type="button"
                class={['parent-btn', isParentSelected && 'parent-btn-active']}
                data-testid={`commit-parent-option-${idx}`}
                data-parent-oid={parent.oid}
                aria-pressed={isParentSelected}
                onclick={() => handleSelectParent(parent.oid)}
              >
                <span class="parent-index">P{idx + 1}</span>
                <code class="parent-sha">{parent.shortOid}</code>
                {#if parent.subject}
                  <span class="parent-subject">{parent.subject}</span>
                {/if}
              </button>
            {/each}
          </div>
        {/if}

        {#if isDetailLoading}
          <span class="inline-status" data-testid="commit-parent-loading" role="status">
            切换父节点中...
          </span>
        {/if}
      </div>

      {#if detailError !== null}
        <div
          class="inline-error-bar"
          data-testid="commit-details-inline-error"
          data-error-code={detailError.code}
          role="alert"
        >
          <span>[{detailError.code}] {detailError.message}</span>
          {#if activeController !== null}
            <button
              type="button"
              class="action-btn"
              data-testid="commit-details-inline-retry-btn"
              onclick={handleRetryDetail}
            >
              重试
            </button>
          {/if}
        </div>
      {/if}
    </header>

    <!-- 提交变更文件列表与所选文件 Diff 主体区 -->
    <div class="commit-content-split">
      <section class="commit-files-pane" aria-label="提交变更文件清单">
        <div class="pane-title-bar" data-testid="commit-files-header">
          <span class="pane-title">变更文件</span>
          <span class="pane-count" data-testid="commit-files-count">
            {activeDetail.files.length} 个文件
          </span>
        </div>

        {#if activeDetail.files.length === 0}
          <div class="empty-files" data-testid="commit-files-empty">
            相对当前所选父节点无文件变更。
          </div>
        {:else}
          <div
            class="commit-files-list"
            role="listbox"
            tabindex="0"
            aria-label="提交变更文件列表"
            data-testid="commit-files-list"
            onkeydown={handleFileListKeyDown}
          >
            {#each activeDetail.files as file (file.repoPath)}
              {@const badge = getCommitFileStatusBadge(file.status)}
              {@const isFileSelected = activeSelectedFilePath === file.repoPath}
              <button
                type="button"
                class={['commit-file-row', isFileSelected && 'commit-file-row-selected']}
                role="option"
                aria-selected={isFileSelected}
                data-testid="commit-file-row"
                data-repo-path={file.repoPath}
                data-file-status={file.status}
                onclick={() => handleSelectFile(file)}
              >
                <span
                  class={[
                    'file-status-badge',
                    badge.tone === 'added' && 'status-tone-added',
                    badge.tone === 'modified' && 'status-tone-modified',
                    badge.tone === 'deleted' && 'status-tone-deleted',
                    badge.tone === 'conflicted' && 'status-tone-conflicted',
                    badge.tone === 'renamed' && 'status-tone-renamed',
                    badge.tone === 'untracked' && 'status-tone-untracked',
                    badge.tone === 'neutral' && 'status-tone-neutral',
                  ]}
                  title={badge.label}
                >
                  {badge.code}
                </span>
                <span class="file-path-text" title={file.oldPath ? `${file.oldPath} -> ${file.displayPath}` : file.displayPath}>
                  {#if file.oldPath !== null && file.oldPath.length > 0}
                    <span class="file-old-path">{file.oldPath} → </span>
                  {/if}
                  {file.displayPath}
                </span>
                <span class="file-stats" data-testid="commit-file-stats">
                  {formatCommitDiffStats(file)}
                </span>
              </button>
            {/each}
          </div>
        {/if}
      </section>

      <section class="commit-diff-pane" data-testid="commit-diff-pane" aria-label="提交文件差异">
        {#if isDiffLoading && activeDiff === null}
          <div
            class="state-panel"
            data-testid="commit-diff-loading"
            role="status"
            aria-live="polite"
          >
            正在加载提交文件 Diff...
          </div>
        {:else if diffError !== null}
          <div
            class="state-panel state-panel-error"
            data-testid="commit-diff-error"
            data-error-code={diffError.code}
            role="alert"
          >
            <div class="state-header">
              <strong>无法加载文件 Diff [{diffError.code}]</strong>
              {#if activeController !== null}
                <button
                  type="button"
                  class="action-btn"
                  data-testid="commit-diff-retry-btn"
                  onclick={handleRetryDiff}
                >
                  重试
                </button>
              {/if}
            </div>
            <p class="state-desc">{diffError.message}</p>
          </div>
        {:else}
          <DiffViewer
            controller={diffViewerBridge}
            diff={activeDiff}
            basis="Commit"
            viewMode={activeViewMode}
            ignoreWhitespace={activeIgnoreWhitespace}
            {theme}
            onViewModeChange={handleViewModeChange}
            onIgnoreWhitespaceChange={handleIgnoreWhitespaceChange}
            onExpandChunk={handleExpandChunk}
            {resolvePreview}
            releasePreview={coordinatedReleasePreview}
            {previewSources}
            {imageSlot}
            {metadataSlot}
            {binarySlot}
            {splitSlot}
          />
        {/if}
      </section>
    </div>
  {/if}
</section>

<style>
  .commit-details-root {
    display: flex;
    flex-direction: column;
    height: 100%;
    min-height: 0;
    min-width: 0;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
    line-height: var(--line-height-base);
    user-select: none;
    -webkit-user-select: none;
  }

  .state-panel {
    padding: var(--space-3);
    color: var(--text-secondary);
    font-size: var(--font-size-sm);
  }

  .state-panel-empty {
    color: var(--text-muted);
  }

  .state-panel-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .state-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    margin-bottom: var(--space-1);
  }

  .state-desc {
    margin: 0;
    font-size: var(--font-size-xs);
    word-break: break-word;
  }

  .state-parent-bar {
    margin-top: var(--space-2);
  }

  .commit-header {
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-surface);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .sha-and-badges-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .sha-group {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }

  .full-sha {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    background: var(--bg-panel);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-sm);
    padding: var(--space-half) var(--space-2);
    word-break: break-all;
  }

  .action-btn {
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    cursor: pointer;
    white-space: nowrap;
    flex-shrink: 0;
  }

  .action-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .action-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .detail-badges {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
  }

  .ref-badge {
    padding: 0 var(--space-2);
    border-radius: var(--radius-pill);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    font-weight: 600;
    white-space: nowrap;
  }

  .ref-badge-head {
    background: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .ref-badge-local {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .ref-badge-remote {
    background: var(--bg-selected);
    color: var(--text-primary);
    border: var(--space-hairline) solid var(--border-strong);
  }

  .ref-badge-tag {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .commit-message-block {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
  }

  .commit-subject {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
    word-break: break-word;
  }

  .commit-body {
    margin: 0;
    padding: var(--space-2);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    color: var(--text-secondary);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    line-height: var(--line-height-base);
    white-space: pre-wrap;
    word-break: break-word;
    max-height: calc(var(--toolbar-height) * 3);
    overflow-y: auto;
  }

  .commit-people-grid {
    display: grid;
    grid-template-columns: var(--meta-label-width) 1fr;
    gap: var(--space-half) var(--space-2);
    margin: 0;
    font-size: var(--font-size-xs);
  }

  .commit-people-grid dt {
    color: var(--text-muted);
    font-weight: 500;
  }

  .commit-people-grid dd {
    margin: 0;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    color: var(--text-primary);
    min-width: 0;
  }

  .person-name {
    font-weight: 500;
  }

  .person-email,
  .person-time {
    font-family: var(--font-mono);
    color: var(--text-muted);
  }

  .parent-selector-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    padding-top: var(--space-1);
    border-top: var(--space-hairline) solid var(--border-subtle);
  }

  .parent-bar-label {
    font-size: var(--font-size-xs);
    font-weight: 600;
    color: var(--text-secondary);
    white-space: nowrap;
  }

  .parent-chip {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-sm);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    font-size: var(--font-size-xs);
    color: var(--text-primary);
    max-width: 100%;
    min-width: 0;
  }

  .parent-chip-root {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
    font-weight: 500;
  }

  .parent-selector-group {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .parent-btn {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    max-width: 100%;
  }

  .parent-btn:hover {
    background: var(--bg-surface-hover);
  }

  .parent-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .parent-btn-active {
    background: var(--accent-primary);
    border-color: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .parent-btn-active .parent-sha,
  .parent-btn-active .parent-subject {
    color: var(--accent-contrast);
  }

  .parent-index {
    font-weight: 600;
    flex-shrink: 0;
  }

  .parent-sha {
    font-family: var(--font-mono);
    color: var(--text-secondary);
    flex-shrink: 0;
  }

  .parent-subject {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    max-width: 28ch;
  }

  .inline-status {
    font-size: var(--font-size-xs);
    color: var(--text-muted);
  }

  .inline-error-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-2);
    border-radius: var(--radius-sm);
    background: var(--status-error-bg);
    color: var(--status-error-text);
    font-size: var(--font-size-xs);
  }

  .commit-content-split {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }

  .commit-files-pane {
    display: flex;
    flex-direction: column;
    max-height: 36%;
    min-height: 0;
    border-bottom: var(--space-hairline) solid var(--border-strong);
    background: var(--bg-panel);
    flex-shrink: 0;
  }

  .pane-title-bar {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: var(--space-1) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .pane-title {
    font-weight: 600;
    color: var(--text-secondary);
  }

  .pane-count {
    font-family: var(--font-mono);
    color: var(--text-muted);
  }

  .empty-files {
    padding: var(--space-2) var(--space-3);
    color: var(--text-muted);
    font-size: var(--font-size-xs);
  }

  .commit-files-list {
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    min-height: 0;
    overscroll-behavior: none;
  }

  .commit-files-list:focus-visible {
    outline: none;
    box-shadow: inset var(--focus-ring);
  }

  .commit-file-row {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    width: 100%;
    padding: var(--space-1) var(--space-3);
    border: none;
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-xs);
    text-align: left;
    cursor: pointer;
  }

  .commit-file-row:hover {
    background: var(--bg-surface-hover);
  }

  .commit-file-row:focus-visible {
    outline: none;
    box-shadow: inset var(--focus-ring);
  }

  .commit-file-row-selected,
  .commit-file-row-selected:hover {
    background: var(--bg-selected);
  }

  .file-status-badge {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 2ch;
    border-radius: var(--radius-sm);
    font-family: var(--font-mono);
    font-weight: 700;
    flex-shrink: 0;
  }

  .status-tone-added {
    background: var(--status-success-bg);
    color: var(--status-success-text);
  }

  .status-tone-modified {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .status-tone-deleted,
  .status-tone-conflicted {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .status-tone-renamed,
  .status-tone-untracked,
  .status-tone-neutral {
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
  }

  .file-path-text {
    font-family: var(--font-mono);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    flex: 1;
    min-width: 0;
  }

  .file-old-path {
    color: var(--text-muted);
  }

  .file-stats {
    font-family: var(--font-mono);
    color: var(--text-muted);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .commit-diff-pane {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    overflow: hidden;
  }
</style>
