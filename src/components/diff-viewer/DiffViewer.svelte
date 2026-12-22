<script module lang="ts">
  // DiffViewer 纯控制器、严格竞态响应校验（a07）与元数据格式化辅助逻辑（供组件与单测共用）
  import {
    IPC_COMMANDS,
    getIpcTransportAdapter,
    invokeCommand,
    isTauriRuntime,
    normalizeCommandError,
    type CommandError,
    type DiffBasis,
    type DiffChunkSlice,
    type DiffKind,
    type DiffLine,
    type DiffRequest,
    type DiffResponse,
    type ImageSideMetadata,
  } from '$lib/ipc';
  import type { ImagePreviewReleaser } from './ImageDiff.svelte';
  import {
    PLAIN_TEXT_LANGUAGE,
    createShikiHighlightClient,
    resolveLanguageFromPath,
    type HighlightInputLine,
    type HighlightedToken,
    type ShikiHighlightClient,
    type ShikiThemeMode,
  } from './shiki.worker';
  import {
    DEFAULT_DIFF_OVERSCAN,
    DEFAULT_DIFF_ROW_HEIGHT,
    DEFAULT_DIFF_VIEWPORT_HEIGHT,
    formatByteSize,
    makeChunkKey,
    makeDiffLineKey,
  } from './UnifiedDiff.svelte';

  /** Diff 展示布局模式 */
  export type DiffViewMode = 'unified' | 'split';

  /** 拉取单文件或单分片 Diff 的执行器签名 */
  export type DiffFetcher = (request: DiffRequest) => Promise<DiffResponse>;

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

  /** 在途 Diff 请求的完整身份快照（用于拦截迟到/过期/跨文件/漂移指纹响应） */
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

  /** 预留给未来 Split 视图槽（12A.3 SplitDiff）的完整上下文载荷 */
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

  /** 文件标题、重命名、权限变更等展示元数据摘要 */
  export interface DiffHeaderMetaSummary {
    title: string;
    displayPath: string;
    kindLabel: string;
    renameText: string | null;
    modeChangeText: string | null;
    hasModeChange: boolean;
    hasRename: boolean;
  }

  /** DiffViewer 控制器对外只读状态快照 */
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
    /** 已由本控制器显式去重释放的图片预览句柄列表 */
    releasedPreviewHandles: string[];
  }

  /** 控制器创建选项 */
  export interface DiffViewerControllerOptions {
    fetcher?: DiffFetcher;
    shikiClient?: ShikiHighlightClient;
    /** 释放过期/被拒收/被替换/卸载图片预览句柄的回调（缺省走默认 IPC media.release） */
    releasePreview?: ImagePreviewReleaser;
    initialBasis?: DiffBasis;
    initialIgnoreWhitespace?: boolean;
    initialViewMode?: DiffViewMode;
    initialTheme?: ShikiThemeMode;
    onChange?: (state: DiffViewerState) => void;
  }

  /** DiffViewer 状态控制器接口 */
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
    /** 标记指定 DiffResponse 的图片预览句柄已移交给独立 imageSlot 内部 ImageDiff 释放，避免重复释放 */
    markPreviewHandlesHandedOff(diff: DiffResponse): void;
    /** 经本控制器去重协调后释放单个预览句柄（供子级 ImageDiff 共享单次释放所有权） */
    releasePreviewHandle(previewHandle: string, ctx?: { repoId?: string }): Promise<void>;
    waitForHighlight(): Promise<void>;
    dispose(): void;
  }

  /** 从 DiffResponse 中提取所有非空且去重的 old/new 图片预览句柄 */
  export function extractDiffPreviewHandles(diff: DiffResponse | null): string[] {
    if (diff === null || diff.imageDiff === null) {
      return [];
    }
    const handles: string[] = [];
    const oldHandle = diff.imageDiff.oldSide?.previewHandle;
    if (typeof oldHandle === 'string' && oldHandle.trim().length > 0) {
      handles.push(oldHandle.trim());
    }
    const newHandle = diff.imageDiff.newSide?.previewHandle;
    if (typeof newHandle === 'string' && newHandle.trim().length > 0) {
      const normalized = newHandle.trim();
      if (!handles.includes(normalized)) {
        handles.push(normalized);
      }
    }
    return handles;
  }

  /** DiffViewer 默认图片预览句柄释放器：经 action_dispatch 触发 media.release，非 Tauri 环境安全静默忽略 */
  async function defaultDiffReleasePreview(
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
      // 释放失败或非 Tauri 环境安全静默忽略，绝不阻断切换或卸载流程
    }
  }

  /** 判定 DiffResponse 是否包含路径重命名（旧/新路径均非空且不同） */
  function hasDiffPathChange(diff: DiffResponse): boolean {
    return (
      diff.oldPath !== null &&
      diff.newPath !== null &&
      diff.oldPath.length > 0 &&
      diff.newPath.length > 0 &&
      diff.oldPath !== diff.newPath
    );
  }

  /** 判定 DiffResponse 是否包含 Git 文件权限位变更 */
  function hasDiffModeChange(diff: DiffResponse): boolean {
    return (
      (diff.oldMode !== null || diff.newMode !== null) &&
      diff.oldMode !== diff.newMode
    );
  }

  /**
   * 判定 DiffResponse 是否属于纯元数据变更（单一 ModeOnly / RenameOnly，或同 blob 同时改名+chmod 复合纯元数据）：
   * 不误入空文本或二进制分支，绝不伪造文本 Patch。
   */
  export function isPureMetadataDiff(diff: DiffResponse): boolean {
    if (diff.kind === 'ModeOnly' || diff.kind === 'RenameOnly') {
      return true;
    }
    return (
      diff.kind === 'Text' &&
      !diff.ignoreWhitespace &&
      !diff.summaryOnly &&
      diff.hunkCount === 0 &&
      diff.lines.length === 0 &&
      diff.chunks.length === 0 &&
      diff.contentText === null &&
      hasDiffPathChange(diff) &&
      hasDiffModeChange(diff)
    );
  }

  /** 判定 DiffResponse 是否为“同 blob 同时重命名与权限变更”的复合纯元数据变更 */
  export function isCompoundPureMetadataDiff(diff: DiffResponse): boolean {
    return isPureMetadataDiff(diff) && hasDiffPathChange(diff) && hasDiffModeChange(diff);
  }

  /** 默认后端 Diff 拉取函数：统一经由 src/lib/ipc.ts 调用 repo_get_diff */
  export function defaultDiffFetcher(request: DiffRequest): Promise<DiffResponse> {
    return invokeCommand(IPC_COMMANDS.REPO_GET_DIFF, { request });
  }

  /**
   * 严格校验 DiffResponse 是否与当前请求上下文完全匹配（a07 竞态保护核心）：
   * 依次校验 repoId、repoPath、basis、ignoreWhitespace、stateVersion、indexVersion、
   * requestId、sourceFingerprint（若提供预期指纹）及分片 hunkIndex/chunkIndex。
   */
  export function validateDiffResponse(
    response: DiffResponse,
    expected: ExpectedDiffResponseContext | null,
  ): DiffResponseValidationResult {
    if (expected === null) {
      return { valid: false, reason: 'missing_target' };
    }
    if (response.repoId !== expected.repoId) {
      return { valid: false, reason: 'repo_mismatch' };
    }
    if (response.repoPath !== expected.repoPath) {
      return { valid: false, reason: 'path_mismatch' };
    }
    if (response.basis !== expected.basis) {
      return { valid: false, reason: 'basis_mismatch' };
    }
    if (response.ignoreWhitespace !== expected.ignoreWhitespace) {
      return { valid: false, reason: 'ignore_whitespace_mismatch' };
    }
    if (response.stateVersion !== expected.stateVersion) {
      return { valid: false, reason: 'stale_state_version' };
    }
    if (response.indexVersion !== expected.indexVersion) {
      return { valid: false, reason: 'stale_index_version' };
    }
    if (
      typeof response.requestId !== 'string' ||
      response.requestId.length === 0 ||
      response.requestId !== expected.requestId
    ) {
      return { valid: false, reason: 'request_id_mismatch' };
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

  /** 将 Git 文件权限八进制模式翻译为人类可读中文说明 */
  export function describeGitFileMode(mode: string | null): string {
    switch (mode) {
      case '100644':
        return '100644（普通文件）';
      case '100755':
        return '100755（可执行文件）';
      case '120000':
        return '120000（符号链接）';
      case '160000':
        return '160000（Git 子模块）';
      case null:
        return '无';
      default:
        return mode;
    }
  }

  /** 将 DiffKind 转换为界面中文类型徽标文案 */
  export function getDiffKindLabel(kind: DiffKind): string {
    switch (kind) {
      case 'Text':
        return '文本';
      case 'Image':
        return '图片';
      case 'ModeOnly':
        return '仅权限变更';
      case 'RenameOnly':
        return '纯重命名';
      case 'Binary':
        return '二进制';
    }
  }

  /** 从路径提取基础文件名作为工具条主标题 */
  function extractBaseFileName(displayPath: string): string {
    const normalized = displayPath.replace(/\\/g, '/');
    const idx = normalized.lastIndexOf('/');
    return idx >= 0 && idx < normalized.length - 1 ? normalized.slice(idx + 1) : normalized;
  }

  /** 汇总 DiffResponse 的标题、重命名路径与模式变化元数据 */
  export function buildDiffHeaderMeta(diff: DiffResponse): DiffHeaderMetaSummary {
    const displayPath = diff.displayPath || diff.repoPath;
    const hasRename = hasDiffPathChange(diff);
    const renameText = hasRename ? `${diff.oldPath} → ${diff.newPath}` : null;

    const hasModeChange =
      diff.oldMode !== null &&
      diff.newMode !== null &&
      diff.oldMode !== diff.newMode;
    const modeChangeText = hasModeChange
      ? `${diff.oldMode} → ${diff.newMode}`
      : diff.oldMode === null && diff.newMode !== null
        ? `新增 (${diff.newMode})`
        : diff.oldMode !== null && diff.newMode === null
          ? `删除 (${diff.oldMode})`
          : null;

    const kindLabel = isCompoundPureMetadataDiff(diff)
      ? '重命名 · 权限变更'
      : getDiffKindLabel(diff.kind);

    return {
      title: extractBaseFileName(displayPath),
      displayPath,
      kindLabel,
      renameText,
      modeChangeText,
      hasModeChange,
      hasRename,
    };
  }

  /** 格式化图片单侧元信息（尺寸、体积与格式） */
  export function formatImageSideSummary(side: ImageSideMetadata | null): string {
    if (side === null) {
      return '无此侧文件（新增或已删除）';
    }
    return `${side.format.toUpperCase()} · ${side.width} × ${side.height} · ${formatByteSize(side.byteSize)}`;
  }

  function makeHighlightContextKey(
    diff: DiffResponse,
    theme: ShikiThemeMode,
  ): string {
    return `${diff.repoId}|${diff.repoPath}|${diff.basis}|${diff.ignoreWhitespace ? 'iw1' : 'iw0'}|${diff.sourceFingerprint}|${theme}`;
  }

  function buildHighlightInputsForLines(
    lines: readonly DiffLine[],
    chunkIndex: number,
  ): HighlightInputLine[] {
    const countersByHunk = new Map<string, number>();
    const inputs: HighlightInputLine[] = [];

    for (const line of lines) {
      const idx = countersByHunk.get(line.hunkId) ?? 0;
      countersByHunk.set(line.hunkId, idx + 1);
      inputs.push({
        lineKey: makeDiffLineKey(line.hunkId, chunkIndex, idx, line),
        content: line.content,
        kind: line.kind,
        hunkId: line.hunkId,
      });
    }

    return inputs;
  }

  function parseHunkIndexFromId(hunkId: string, fallbackIndex: number): number {
    const match = /^hunk-(\d+)$/.exec(hunkId);
    if (match) {
      const parsed = Number.parseInt(match[1], 10);
      if (Number.isSafeInteger(parsed) && parsed >= 0) {
        return parsed;
      }
    }
    return fallbackIndex;
  }

  function groupLinesByHunk(
    diff: DiffResponse,
  ): Array<{ hunkId: string; hunkIndex: number; chunkIndex: number; lines: DiffLine[] }> {
    const chunkSlicesByHunkId = new Map<string, DiffChunkSlice[]>();
    for (const slice of diff.chunks) {
      const list = chunkSlicesByHunkId.get(slice.hunkId);
      if (list) {
        list.push(slice);
      } else {
        chunkSlicesByHunkId.set(slice.hunkId, [slice]);
      }
    }

    const groups: Array<{ hunkId: string; hunkIndex: number; lines: DiffLine[] }> = [];
    for (const line of diff.lines) {
      const last = groups[groups.length - 1];
      if (last && last.hunkId === line.hunkId) {
        last.lines.push(line);
      } else {
        const metaSlices = chunkSlicesByHunkId.get(line.hunkId);
        const resolvedIndex =
          metaSlices && metaSlices.length > 0
            ? metaSlices[0].hunkIndex
            : parseHunkIndexFromId(line.hunkId, groups.length);
        groups.push({
          hunkId: line.hunkId,
          hunkIndex: resolvedIndex,
          lines: [line],
        });
      }
    }

    return groups.map((group) => {
      const slices = chunkSlicesByHunkId.get(group.hunkId) ?? [];
      const totalLines =
        slices.length > 0
          ? slices.reduce((acc, s) => acc + s.lineCount, 0)
          : group.lines.length;
      const isSingleChunkView =
        diff.totalChunks > 1 && slices.length > 1 && group.lines.length < totalLines;
      return {
        hunkId: group.hunkId,
        hunkIndex: group.hunkIndex,
        chunkIndex: isSingleChunkView ? diff.chunkIndex : 0,
        lines: group.lines,
      };
    });
  }

  function isSameSelectionTarget(
    a: DiffSelectionTarget | null,
    b: DiffSelectionTarget | null,
  ): boolean {
    if (a === null || b === null) {
      return a === b;
    }
    return (
      a.repoId === b.repoId &&
      a.repoPath === b.repoPath &&
      (a.displayPath ?? a.repoPath) === (b.displayPath ?? b.repoPath) &&
      a.stateVersion === b.stateVersion &&
      a.indexVersion === b.indexVersion
    );
  }

  /**
   * 创建 DiffViewer 状态与竞态控制核心实例：
   * - 管理 Staged/Unstaged 基准切换、Ignore Whitespace 开关、Unified/Split 视图切换；
   * - 为每次请求签发唯一 requestId 并执行严格版本/指纹/代际校验，丢弃一切迟到旧响应；
   * - 调度 Shiki 高亮并在切文件或切基准时取消旧高亮防串色。
   */
  export function createDiffViewerController(
    options: DiffViewerControllerOptions = {},
  ): DiffViewerController {
    const fetcher: DiffFetcher = options.fetcher ?? defaultDiffFetcher;
    const releasePreviewFn: ImagePreviewReleaser =
      options.releasePreview ?? defaultDiffReleasePreview;
    const externalShikiClient = options.shikiClient ?? null;
    let ownedShikiClient: ShikiHighlightClient | null = null;

    let target: DiffSelectionTarget | null = null;
    let basis: DiffBasis = options.initialBasis ?? 'Unstaged';
    let ignoreWhitespace = options.initialIgnoreWhitespace ?? false;
    let viewMode: DiffViewMode = options.initialViewMode ?? 'unified';
    let theme: ShikiThemeMode = options.initialTheme ?? 'light';

    let activeDiff: DiffResponse | null = null;
    let loading = false;
    let error: CommandError | null = null;
    let selectionGeneration = 1;
    let requestCounter = 0;
    let activePending: ExpectedDiffResponseContext | null = null;
    let activeLoadPromise: Promise<DiffResponse | null> | null = null;
    let droppedStaleCount = 0;
    let lastDroppedReason: DiffResponseValidationFailureReason | null = null;

    // P1-03：图片预览句柄单一释放所有权表（防止迟到/被替换/卸载时泄漏，亦杜绝重复释放同一句柄）
    interface OwnedPreviewHandleRecord {
      handle: string;
      repoId: string;
      handedOff: boolean;
    }
    const ownedPreviewHandles = new Map<string, OwnedPreviewHandleRecord>();
    const releasedPreviewHandleSet = new Set<string>();
    const releasedPreviewHandles: string[] = [];

    let expandedChunks = new Map<string, readonly DiffLine[]>();
    let expandingChunkKeys = new Set<string>();
    let chunkErrors = new Map<string, CommandError>();

    let highlightedLines = new Map<string, readonly HighlightedToken[]>();
    let highlightLanguage: string = PLAIN_TEXT_LANGUAGE;
    let highlightPending = false;
    let activeHighlightTasks = 0;
    let highlightSessionEpoch = 0;
    let readyHighlightCheckpoints = new Set<string>();
    let hunkHighlightSeqs = new Map<number, number>();
    let hunkHighlightChains = new Map<number, Promise<void>>();
    const pendingHighlightPromises = new Set<Promise<void>>();
    let disposed = false;

    const listeners = new Set<(state: DiffViewerState) => void>();
    if (options.onChange) {
      listeners.add(options.onChange);
    }

    /** 经去重集合保护后单次释放指定图片预览句柄，确保同一句柄绝不被重复释放 */
    async function releasePreviewHandle(
      previewHandle: string,
      ctx?: { repoId?: string },
    ): Promise<void> {
      if (typeof previewHandle !== 'string') {
        return;
      }
      const normalized = previewHandle.trim();
      if (normalized.length === 0) {
        return;
      }
      if (releasedPreviewHandleSet.has(normalized)) {
        ownedPreviewHandles.delete(normalized);
        return;
      }
      releasedPreviewHandleSet.add(normalized);
      const existing = ownedPreviewHandles.get(normalized);
      ownedPreviewHandles.delete(normalized);
      releasedPreviewHandles.push(normalized);
      const repoId = ctx?.repoId ?? existing?.repoId;
      try {
        await releasePreviewFn(normalized, repoId !== undefined ? { repoId } : undefined);
      } catch {
        // 句柄释放回调异常不阻断主流程
      }
    }

    /** 登记被接纳为 activeDiff 的响应句柄，默认归本控制器持有（未移交） */
    function trackAcceptedDiffHandles(nextDiff: DiffResponse): void {
      const handles = extractDiffPreviewHandles(nextDiff);
      for (const handle of handles) {
        if (releasedPreviewHandleSet.has(handle)) {
          continue;
        }
        if (!ownedPreviewHandles.has(handle)) {
          ownedPreviewHandles.set(handle, {
            handle,
            repoId: nextDiff.repoId,
            handedOff: false,
          });
        }
      }
    }

    /** 释放一切迟到/失配/校验失败/卸载后到达的被拒收响应所携带的双侧图片句柄 */
    function releaseRejectedDiffHandles(rejectedDiff: DiffResponse): void {
      const activeKeepSet = new Set<string>(extractDiffPreviewHandles(activeDiff));
      const handles = extractDiffPreviewHandles(rejectedDiff);
      for (const handle of handles) {
        if (activeKeepSet.has(handle)) {
          continue;
        }
        void releasePreviewHandle(handle, { repoId: rejectedDiff.repoId });
      }
    }

    /** 切文件、切基准或新响应替换旧响应时，释放旧响应中所有尚未移交给独立 imageSlot 的句柄 */
    function releaseReplacedDiffHandles(
      prevDiff: DiffResponse | null,
      nextDiff: DiffResponse | null,
    ): void {
      if (prevDiff === null) {
        return;
      }
      const nextKeepSet = new Set<string>(extractDiffPreviewHandles(nextDiff));
      const prevHandles = extractDiffPreviewHandles(prevDiff);
      for (const handle of prevHandles) {
        if (nextKeepSet.has(handle)) {
          continue;
        }
        const record = ownedPreviewHandles.get(handle);
        if (record !== undefined && record.handedOff) {
          ownedPreviewHandles.delete(handle);
          continue;
        }
        void releasePreviewHandle(handle, { repoId: prevDiff.repoId });
      }
    }

    /** 标记某 DiffResponse 的预览句柄已移交给外部 imageSlot 内 ImageDiff 独立管理释放 */
    function markPreviewHandlesHandedOff(handedDiff: DiffResponse): void {
      const handles = extractDiffPreviewHandles(handedDiff);
      for (const handle of handles) {
        const existing = ownedPreviewHandles.get(handle);
        if (existing !== undefined) {
          existing.handedOff = true;
        } else if (!releasedPreviewHandleSet.has(handle)) {
          ownedPreviewHandles.set(handle, {
            handle,
            repoId: handedDiff.repoId,
            handedOff: true,
          });
        }
      }
    }

    /** 卸载时释放所有本控制器仍持有且未移交给外部 imageSlot 的句柄 */
    function releaseAllUnclaimedHandles(): void {
      const snapshotEntries = [...ownedPreviewHandles.values()];
      ownedPreviewHandles.clear();
      const handedOffSet = new Set<string>();
      for (const entry of snapshotEntries) {
        if (entry.handedOff) {
          handedOffSet.add(entry.handle);
          continue;
        }
        void releasePreviewHandle(entry.handle, { repoId: entry.repoId });
      }
      if (activeDiff !== null) {
        for (const handle of extractDiffPreviewHandles(activeDiff)) {
          if (!handedOffSet.has(handle)) {
            void releasePreviewHandle(handle, { repoId: activeDiff.repoId });
          }
        }
      }
    }

    function getShikiClient(): ShikiHighlightClient {
      if (externalShikiClient !== null) {
        return externalShikiClient;
      }
      if (ownedShikiClient === null) {
        ownedShikiClient = createShikiHighlightClient();
      }
      return ownedShikiClient;
    }

    function snapshotState(): DiffViewerState {
      return {
        target: target ? { ...target } : null,
        basis,
        ignoreWhitespace,
        viewMode,
        theme,
        activeDiff,
        loading,
        error,
        activeRequestId: activePending?.requestId ?? null,
        selectionGeneration,
        droppedStaleCount,
        lastDroppedReason,
        expandedChunks: new Map(expandedChunks),
        expandingChunkKeys: new Set(expandingChunkKeys),
        chunkErrors: new Map(chunkErrors),
        highlightedLines: new Map(highlightedLines),
        highlightLanguage,
        highlightPending,
        releasedPreviewHandles: [...releasedPreviewHandles],
      };
    }

    function emitChange(): void {
      const snap = snapshotState();
      for (const listener of listeners) {
        listener(snap);
      }
    }

    function trackHighlightPromise(task: Promise<void>): Promise<void> {
      pendingHighlightPromises.add(task);
      void task.finally(() => {
        pendingHighlightPromises.delete(task);
      });
      return task;
    }

    async function waitForHighlight(): Promise<void> {
      while (pendingHighlightPromises.size > 0) {
        await Promise.allSettled([...pendingHighlightPromises]);
      }
    }

    function resetContentCaches(nextContextKey: string | null): void {
      expandedChunks = new Map();
      expandingChunkKeys = new Set();
      chunkErrors = new Map();
      highlightedLines = new Map();
      activeHighlightTasks = 0;
      highlightPending = false;
      highlightSessionEpoch += 1;
      readyHighlightCheckpoints = new Set();
      hunkHighlightSeqs = new Map();
      hunkHighlightChains = new Map();
      highlightLanguage =
        target !== null
          ? resolveLanguageFromPath(target.displayPath ?? target.repoPath)
          : PLAIN_TEXT_LANGUAGE;

      const client = externalShikiClient ?? ownedShikiClient;
      if (client !== null) {
        client.beginFileSession(nextContextKey);
      }
    }

    async function scheduleHighlightBatch(params: {
      diff: DiffResponse;
      lines: readonly DiffLine[];
      chunkIndex: number;
      capturedGeneration: number;
      capturedHighlightEpoch: number;
      capturedTheme: ShikiThemeMode;
      hunkIndex?: number;
      capturedHunkSeq?: number;
      resumeFromCheckpoint?: string | null;
      saveCheckpoint?: string | null;
      resetGrammarState?: boolean;
    }): Promise<boolean> {
      if (disposed || params.diff.kind !== 'Text' || params.lines.length === 0) {
        return false;
      }

      const client = getShikiClient();
      const contextKey = makeHighlightContextKey(params.diff, params.capturedTheme);
      const inputs = buildHighlightInputsForLines(params.lines, params.chunkIndex);
      if (inputs.length === 0) {
        return false;
      }

      activeHighlightTasks += 1;
      highlightPending = true;
      highlightLanguage = resolveLanguageFromPath(params.diff.displayPath || params.diff.repoPath);
      emitChange();

      try {
        const outcome = await client.highlightLines({
          contextKey,
          filePath: params.diff.displayPath || params.diff.repoPath,
          theme: params.capturedTheme,
          lines: inputs,
          resumeFromCheckpoint: params.resumeFromCheckpoint,
          saveCheckpoint: params.saveCheckpoint,
          resetGrammarState: params.resetGrammarState,
        });

        // 切文件、切基准、切主题、源指纹变更或同 Hunk 已有更新重算批次时，严禁将旧高亮结果写回视图
        if (
          disposed ||
          params.capturedGeneration !== selectionGeneration ||
          params.capturedHighlightEpoch !== highlightSessionEpoch ||
          params.capturedTheme !== theme ||
          (params.hunkIndex !== undefined &&
            params.capturedHunkSeq !== undefined &&
            hunkHighlightSeqs.get(params.hunkIndex) !== params.capturedHunkSeq) ||
          activeDiff === null ||
          activeDiff.sourceFingerprint !== params.diff.sourceFingerprint ||
          activeDiff.repoId !== params.diff.repoId ||
          activeDiff.repoPath !== params.diff.repoPath ||
          activeDiff.basis !== params.diff.basis ||
          activeDiff.ignoreWhitespace !== params.diff.ignoreWhitespace
        ) {
          return false;
        }

        if (outcome.status === 'ok') {
          const nextMap = new Map(highlightedLines);
          for (const [lineKey, tokens] of Object.entries(outcome.result.lines)) {
            nextMap.set(lineKey, tokens);
          }
          highlightedLines = nextMap;
          highlightLanguage = outcome.result.language;
          if (typeof params.saveCheckpoint === 'string' && params.saveCheckpoint.length > 0) {
            readyHighlightCheckpoints.add(params.saveCheckpoint);
          }
          return true;
        }
        return false;
      } finally {
        if (
          !disposed &&
          params.capturedGeneration === selectionGeneration &&
          params.capturedHighlightEpoch === highlightSessionEpoch
        ) {
          activeHighlightTasks = Math.max(0, activeHighlightTasks - 1);
          highlightPending = activeHighlightTasks > 0;
          emitChange();
        }
      }
    }

    /** 普通 Diff 按 Hunk 彻底隔离语法状态，禁止前一个 Hunk 的未闭合注释/字符串串色到下一 Hunk（P1-13） */
    async function scheduleFullDiffHighlight(
      diff: DiffResponse,
      capturedGeneration: number,
    ): Promise<void> {
      const capturedHighlightEpoch = highlightSessionEpoch;
      const capturedTheme = theme;
      const groups = groupLinesByHunk(diff);

      for (const group of groups) {
        if (
          disposed ||
          capturedGeneration !== selectionGeneration ||
          capturedHighlightEpoch !== highlightSessionEpoch
        ) {
          return;
        }
        const nextSeq = (hunkHighlightSeqs.get(group.hunkIndex) ?? 0) + 1;
        hunkHighlightSeqs.set(group.hunkIndex, nextSeq);
        await scheduleHighlightBatch({
          diff,
          lines: group.lines,
          chunkIndex: group.chunkIndex,
          capturedGeneration,
          capturedHighlightEpoch,
          capturedTheme,
          hunkIndex: group.hunkIndex,
          capturedHunkSeq: nextSeq,
          resumeFromCheckpoint: null,
          saveCheckpoint: makeChunkKey(group.hunkIndex, group.chunkIndex),
          resetGrammarState: false,
        });
      }
    }

    /**
     * 摘要分片按 Hunk 串行高亮并自动级联重算受影响后片（P1-13）：
     * 逆序展开（如先 0:1 后 0:0，或先 0:2 再 0:0/0:1）在前序分片状态就绪后自动按序重算后续已展开分片，
     * 确保高亮结果与顺序展开完全一致，同时按 Hunk 序列号阻断过期旧帧回写。
     */
    function scheduleHunkChunkHighlightCascade(
      diff: DiffResponse,
      hunkIndex: number,
      loadedChunkIndex: number,
      capturedGeneration: number,
    ): Promise<void> {
      const capturedHighlightEpoch = highlightSessionEpoch;
      const capturedTheme = theme;

      let startChunkIndex = loadedChunkIndex;
      while (
        startChunkIndex > 0 &&
        expandedChunks.has(makeChunkKey(hunkIndex, startChunkIndex - 1)) &&
        !readyHighlightCheckpoints.has(makeChunkKey(hunkIndex, startChunkIndex - 1))
      ) {
        startChunkIndex -= 1;
      }

      let endChunkIndex = loadedChunkIndex;
      while (expandedChunks.has(makeChunkKey(hunkIndex, endChunkIndex + 1))) {
        endChunkIndex += 1;
      }

      const nextSeq = (hunkHighlightSeqs.get(hunkIndex) ?? 0) + 1;
      hunkHighlightSeqs.set(hunkIndex, nextSeq);

      for (let idx = startChunkIndex; idx <= endChunkIndex; idx += 1) {
        readyHighlightCheckpoints.delete(makeChunkKey(hunkIndex, idx));
      }

      const previousChain = hunkHighlightChains.get(hunkIndex) ?? Promise.resolve();
      const task = previousChain
        .catch(() => undefined)
        .then(async () => {
          for (let idx = startChunkIndex; idx <= endChunkIndex; idx += 1) {
            if (
              disposed ||
              capturedGeneration !== selectionGeneration ||
              capturedHighlightEpoch !== highlightSessionEpoch ||
              hunkHighlightSeqs.get(hunkIndex) !== nextSeq
            ) {
              return;
            }
            const currentChunkKey = makeChunkKey(hunkIndex, idx);
            const lines = expandedChunks.get(currentChunkKey);
            if (!lines || lines.length === 0) {
              continue;
            }
            const prevCheckpoint = idx > 0 ? makeChunkKey(hunkIndex, idx - 1) : null;
            await scheduleHighlightBatch({
              diff,
              lines,
              chunkIndex: idx,
              capturedGeneration,
              capturedHighlightEpoch,
              capturedTheme,
              hunkIndex,
              capturedHunkSeq: nextSeq,
              resumeFromCheckpoint: prevCheckpoint,
              saveCheckpoint: currentChunkKey,
              resetGrammarState: false,
            });
          }
        });

      hunkHighlightChains.set(hunkIndex, task);
      return trackHighlightPromise(task);
    }

    async function loadDiff(): Promise<DiffResponse | null> {
      if (disposed || target === null) {
        releaseReplacedDiffHandles(activeDiff, null);
        activeDiff = null;
        loading = false;
        error = null;
        activePending = null;
        activeLoadPromise = null;
        emitChange();
        return null;
      }

      const capturedGeneration = selectionGeneration;
      requestCounter += 1;
      const requestId = `diff-req-${capturedGeneration}-${requestCounter}`;
      const expected: ExpectedDiffResponseContext = {
        repoId: target.repoId,
        repoPath: target.repoPath,
        basis,
        ignoreWhitespace,
        stateVersion: target.stateVersion,
        indexVersion: target.indexVersion,
        requestId,
        hunkIndex: null,
        chunkIndex: 0,
        expectedSourceFingerprint: null,
      };
      activePending = expected;
      loading = true;
      error = null;

      const requestPayload: DiffRequest = {
        repoId: expected.repoId,
        repoPath: expected.repoPath,
        basis: expected.basis,
        ignoreWhitespace: expected.ignoreWhitespace,
        stateVersion: expected.stateVersion,
        indexVersion: expected.indexVersion,
        requestId: expected.requestId,
      };

      let loadPromise: Promise<DiffResponse | null> | null = null;
      loadPromise = (async (): Promise<DiffResponse | null> => {
        try {
          const response = await fetcher(requestPayload);

          // 竞态检查 1：期间发生了切文件/切基准/切版本/卸载或新请求已覆盖，必须立刻释放迟到响应双侧句柄
          if (
            disposed ||
            capturedGeneration !== selectionGeneration ||
            activePending === null ||
            activePending.requestId !== requestId
          ) {
            releaseRejectedDiffHandles(response);
            droppedStaleCount += 1;
            lastDroppedReason = 'request_id_mismatch';
            emitChange();
            return null;
          }

          // 竞态检查 2：响应自身字段与当前选中目标/请求上下文严格一致，否则释放该响应携带句柄后拒收
          const validation = validateDiffResponse(response, expected);
          if (!validation.valid) {
            releaseRejectedDiffHandles(response);
            droppedStaleCount += 1;
            lastDroppedReason = validation.reason;
            loading = false;
            emitChange();
            return null;
          }

          releaseReplacedDiffHandles(activeDiff, response);
          activeDiff = response;
          trackAcceptedDiffHandles(response);
          loading = false;
          error = null;
          resetContentCaches(makeHighlightContextKey(response, theme));
          emitChange();

          if (response.kind === 'Text' && !response.summaryOnly && response.lines.length > 0) {
            void trackHighlightPromise(scheduleFullDiffHighlight(response, capturedGeneration));
          }

          return response;
        } catch (err) {
          if (
            disposed ||
            capturedGeneration !== selectionGeneration ||
            activePending === null ||
            activePending.requestId !== requestId
          ) {
            droppedStaleCount += 1;
            lastDroppedReason = 'request_id_mismatch';
            emitChange();
            return null;
          }
          loading = false;
          error = normalizeCommandError(err);
          emitChange();
          return null;
        } finally {
          if (activeLoadPromise === loadPromise) {
            activeLoadPromise = null;
          }
        }
      })();

      activeLoadPromise = loadPromise;
      emitChange();
      return await loadPromise;
    }

    async function setTarget(
      nextTarget: DiffSelectionTarget | null,
      setOptions: { basis?: DiffBasis; ignoreWhitespace?: boolean; autoFetch?: boolean } = {},
    ): Promise<DiffResponse | null> {
      const nextBasis = setOptions.basis ?? basis;
      const nextIgnoreWhitespace = setOptions.ignoreWhitespace ?? ignoreWhitespace;
      const sameParams = basis === nextBasis && ignoreWhitespace === nextIgnoreWhitespace;

      // 1. 空目标幂等去重：避免对 null 目标反复触发 generation 变更与多余状态广播
      if (
        nextTarget === null &&
        target === null &&
        sameParams &&
        activeDiff === null &&
        !loading &&
        error === null &&
        activePending === null &&
        activeLoadPromise === null
      ) {
        return null;
      }

      const sameTarget =
        target !== null &&
        nextTarget !== null &&
        sameParams &&
        isSameSelectionTarget(target, nextTarget);

      // 2. 已有同目标有效 Diff 时直接幂等返回
      if (sameTarget && activeDiff !== null) {
        return activeDiff;
      }

      // 3. 首个同目标请求仍在 pending（activeDiff === null）期间复用在途 Promise，严禁作废重发（P0-01）
      if (
        sameTarget &&
        loading &&
        activeLoadPromise !== null &&
        activePending !== null &&
        activePending.repoId === nextTarget.repoId &&
        activePending.repoPath === nextTarget.repoPath &&
        activePending.basis === nextBasis &&
        activePending.ignoreWhitespace === nextIgnoreWhitespace &&
        activePending.stateVersion === nextTarget.stateVersion &&
        activePending.indexVersion === nextTarget.indexVersion
      ) {
        return await activeLoadPromise;
      }

      if (sameTarget && setOptions.autoFetch === false && !loading) {
        return activeDiff;
      }

      selectionGeneration += 1;
      target = nextTarget ? { ...nextTarget } : null;
      basis = nextBasis;
      ignoreWhitespace = nextIgnoreWhitespace;
      activePending = null;
      activeLoadPromise = null;
      releaseReplacedDiffHandles(activeDiff, null);
      activeDiff = null;
      error = null;
      loading = false;
      resetContentCaches(null);
      emitChange();

      if (target === null || setOptions.autoFetch === false) {
        return null;
      }
      return await loadDiff();
    }

    async function setBasis(nextBasis: DiffBasis): Promise<DiffResponse | null> {
      if (basis === nextBasis) {
        return activeLoadPromise !== null ? await activeLoadPromise : activeDiff;
      }
      selectionGeneration += 1;
      basis = nextBasis;
      activePending = null;
      activeLoadPromise = null;
      releaseReplacedDiffHandles(activeDiff, null);
      activeDiff = null;
      error = null;
      loading = false;
      resetContentCaches(null);
      emitChange();

      if (target === null) {
        return null;
      }
      return await loadDiff();
    }

    async function setIgnoreWhitespace(nextValue: boolean): Promise<DiffResponse | null> {
      if (ignoreWhitespace === nextValue) {
        return activeLoadPromise !== null ? await activeLoadPromise : activeDiff;
      }
      selectionGeneration += 1;
      ignoreWhitespace = nextValue;
      activePending = null;
      activeLoadPromise = null;
      releaseReplacedDiffHandles(activeDiff, null);
      activeDiff = null;
      error = null;
      loading = false;
      resetContentCaches(null);
      emitChange();

      if (target === null) {
        return null;
      }
      return await loadDiff();
    }

    function setViewMode(nextMode: DiffViewMode): void {
      if (viewMode === nextMode) {
        return;
      }
      viewMode = nextMode;
      emitChange();
    }

    async function setTheme(nextTheme: ShikiThemeMode): Promise<void> {
      if (theme === nextTheme) {
        return;
      }
      theme = nextTheme;
      highlightedLines = new Map();
      activeHighlightTasks = 0;
      highlightPending = false;
      highlightSessionEpoch += 1;
      readyHighlightCheckpoints = new Set();
      hunkHighlightSeqs = new Map();
      hunkHighlightChains = new Map();
      const currentDiff = activeDiff;
      const capturedGeneration = selectionGeneration;
      const capturedHighlightEpoch = highlightSessionEpoch;
      const capturedTheme = theme;

      if (currentDiff === null || currentDiff.kind !== 'Text') {
        emitChange();
        return;
      }

      const client = externalShikiClient ?? ownedShikiClient;
      if (client !== null) {
        client.beginFileSession(makeHighlightContextKey(currentDiff, theme));
      }
      emitChange();

      if (!currentDiff.summaryOnly && currentDiff.lines.length > 0) {
        await trackHighlightPromise(scheduleFullDiffHighlight(currentDiff, capturedGeneration));
        return;
      }

      // 摘要模式下按 Hunk 与分片升序重算已展开分片的高亮并隔离跨 Hunk 语法状态
      const orderedSlices = [...currentDiff.chunks].sort((a, b) =>
        a.hunkIndex !== b.hunkIndex ? a.hunkIndex - b.hunkIndex : a.chunkIndex - b.chunkIndex,
      );
      for (const slice of orderedSlices) {
        if (
          disposed ||
          capturedGeneration !== selectionGeneration ||
          capturedHighlightEpoch !== highlightSessionEpoch
        ) {
          return;
        }
        const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
        const lines = expandedChunks.get(chunkKey);
        if (!lines || lines.length === 0) {
          continue;
        }
        const nextSeq = (hunkHighlightSeqs.get(slice.hunkIndex) ?? 0) + 1;
        hunkHighlightSeqs.set(slice.hunkIndex, nextSeq);
        const prevCheckpoint =
          slice.chunkIndex > 0 ? makeChunkKey(slice.hunkIndex, slice.chunkIndex - 1) : null;
        await scheduleHighlightBatch({
          diff: currentDiff,
          lines,
          chunkIndex: slice.chunkIndex,
          capturedGeneration,
          capturedHighlightEpoch,
          capturedTheme,
          hunkIndex: slice.hunkIndex,
          capturedHunkSeq: nextSeq,
          resumeFromCheckpoint: prevCheckpoint,
          saveCheckpoint: chunkKey,
          resetGrammarState: false,
        });
      }
    }

    async function expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null> {
      if (disposed || target === null || activeDiff === null) {
        return null;
      }

      const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
      if (expandedChunks.has(chunkKey) || expandingChunkKeys.has(chunkKey)) {
        return null;
      }

      const capturedGeneration = selectionGeneration;
      const capturedBaseDiff = activeDiff;
      requestCounter += 1;
      const requestId = `diff-chunk-${capturedGeneration}-${requestCounter}`;

      const expected: ExpectedDiffResponseContext = {
        repoId: capturedBaseDiff.repoId,
        repoPath: capturedBaseDiff.repoPath,
        basis: capturedBaseDiff.basis,
        ignoreWhitespace: capturedBaseDiff.ignoreWhitespace,
        stateVersion: capturedBaseDiff.stateVersion,
        indexVersion: capturedBaseDiff.indexVersion,
        requestId,
        hunkIndex: slice.hunkIndex,
        chunkIndex: slice.chunkIndex,
        expectedSourceFingerprint: capturedBaseDiff.sourceFingerprint,
      };

      const nextExpanding = new Set(expandingChunkKeys);
      nextExpanding.add(chunkKey);
      expandingChunkKeys = nextExpanding;

      const nextErrors = new Map(chunkErrors);
      nextErrors.delete(chunkKey);
      chunkErrors = nextErrors;
      emitChange();

      const requestPayload: DiffRequest = {
        repoId: expected.repoId,
        repoPath: expected.repoPath,
        basis: expected.basis,
        ignoreWhitespace: expected.ignoreWhitespace,
        stateVersion: expected.stateVersion,
        indexVersion: expected.indexVersion,
        requestId: expected.requestId,
        hunkIndex: slice.hunkIndex,
        chunkIndex: slice.chunkIndex,
      };

      try {
        const response = await fetcher(requestPayload);

        if (
          disposed ||
          capturedGeneration !== selectionGeneration ||
          activeDiff === null ||
          activeDiff.sourceFingerprint !== capturedBaseDiff.sourceFingerprint
        ) {
          releaseRejectedDiffHandles(response);
          droppedStaleCount += 1;
          lastDroppedReason = 'source_fingerprint_mismatch';
          emitChange();
          return null;
        }

        const validation = validateDiffResponse(response, expected);
        if (!validation.valid) {
          releaseRejectedDiffHandles(response);
          droppedStaleCount += 1;
          lastDroppedReason = validation.reason;
          const cleanedExpanding = new Set(expandingChunkKeys);
          cleanedExpanding.delete(chunkKey);
          expandingChunkKeys = cleanedExpanding;
          emitChange();
          return null;
        }

        const nextExpanded = new Map(expandedChunks);
        nextExpanded.set(chunkKey, response.lines);
        expandedChunks = nextExpanded;

        const cleanedExpanding = new Set(expandingChunkKeys);
        cleanedExpanding.delete(chunkKey);
        expandingChunkKeys = cleanedExpanding;
        emitChange();

        if (response.kind === 'Text' && response.lines.length > 0) {
          void scheduleHunkChunkHighlightCascade(
            capturedBaseDiff,
            slice.hunkIndex,
            slice.chunkIndex,
            capturedGeneration,
          );
        }

        return response;
      } catch (err) {
        if (disposed || capturedGeneration !== selectionGeneration) {
          droppedStaleCount += 1;
          lastDroppedReason = 'request_id_mismatch';
          emitChange();
          return null;
        }

        const cleanedExpanding = new Set(expandingChunkKeys);
        cleanedExpanding.delete(chunkKey);
        expandingChunkKeys = cleanedExpanding;

        const updatedErrors = new Map(chunkErrors);
        updatedErrors.set(chunkKey, normalizeCommandError(err));
        chunkErrors = updatedErrors;
        emitChange();
        return null;
      }
    }

    function applyExternalResponse(
      response: DiffResponse,
      expectedOverride?: Partial<ExpectedDiffResponseContext>,
    ): DiffResponseValidationResult {
      const baseExpected: ExpectedDiffResponseContext | null =
        activePending !== null
          ? { ...activePending, ...expectedOverride }
          : target !== null
            ? {
                repoId: target.repoId,
                repoPath: target.repoPath,
                basis,
                ignoreWhitespace,
                stateVersion: target.stateVersion,
                indexVersion: target.indexVersion,
                requestId: expectedOverride?.requestId ?? '',
                hunkIndex: expectedOverride?.hunkIndex ?? null,
                chunkIndex: expectedOverride?.chunkIndex ?? 0,
                expectedSourceFingerprint:
                  expectedOverride?.expectedSourceFingerprint ??
                  activeDiff?.sourceFingerprint ??
                  null,
              }
            : null;

      const validation = validateDiffResponse(response, baseExpected);
      if (!validation.valid) {
        releaseRejectedDiffHandles(response);
        droppedStaleCount += 1;
        lastDroppedReason = validation.reason;
        emitChange();
        return validation;
      }

      releaseReplacedDiffHandles(activeDiff, response);
      activeDiff = response;
      trackAcceptedDiffHandles(response);
      loading = false;
      error = null;
      resetContentCaches(makeHighlightContextKey(response, theme));
      emitChange();
      return validation;
    }

    function subscribe(listener: (state: DiffViewerState) => void): () => void {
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
      selectionGeneration += 1;
      highlightSessionEpoch += 1;
      activePending = null;
      activeLoadPromise = null;
      releaseAllUnclaimedHandles();
      activeDiff = null;
      listeners.clear();
      if (ownedShikiClient !== null) {
        ownedShikiClient.dispose();
        ownedShikiClient = null;
      }
    }

    return {
      getState: snapshotState,
      subscribe,
      setTarget,
      setBasis,
      setIgnoreWhitespace,
      setViewMode,
      setTheme,
      loadDiff,
      expandChunk,
      applyExternalResponse,
      markPreviewHandlesHandedOff,
      releasePreviewHandle,
      waitForHighlight,
      dispose,
    };
  }
</script>

<script lang="ts">
  // Diff 检视器主组件：双基准切换、Ignore Whitespace、严格竞态保护、按 DiffKind 分发渲染与媒体/元数据/Split 预留槽
  import { onDestroy, untrack, type Component, type Snippet } from 'svelte';
  import type {
    ImageDiffProps,
    ImagePreviewResolver,
    ImagePreviewSourceInput,
  } from './ImageDiff.svelte';
  import type { MetadataDiffProps } from './MetadataDiff.svelte';
  import UnifiedDiff from './UnifiedDiff.svelte';

  interface DiffViewerProps {
    /** 可注入外部控制器实例（单测或父级共享状态） */
    controller?: DiffViewerController;
    /** 当前选中目标文件与快照版本，变化时自动拉取并作废旧请求 */
    target?: DiffSelectionTarget | null;
    /** 受控直传 DiffResponse（用于 SSR 或纯展示模式） */
    diff?: DiffResponse | null;
    /** 非受控初始对比基准（默认 Unstaged；受控模式请配合 basis + onBasisChange） */
    initialBasis?: DiffBasis;
    /** 非受控初始 Ignore Whitespace 状态（默认 false；受控模式请配合 ignoreWhitespace + onIgnoreWhitespaceChange） */
    initialIgnoreWhitespace?: boolean;
    /** 非受控初始 Diff 视图模式（默认 unified；受控模式请配合 viewMode + onViewModeChange） */
    initialViewMode?: DiffViewMode;
    /** 受控对比基准（同时传入 onBasisChange 时为严格受控；未传回调时作初始值并仅在 prop 变化时同步） */
    basis?: DiffBasis;
    /** 受控 Ignore Whitespace 状态（同时传入 onIgnoreWhitespaceChange 时为严格受控） */
    ignoreWhitespace?: boolean;
    /** 受控 Diff 视图模式（同时传入 onViewModeChange 时为严格受控） */
    viewMode?: DiffViewMode;
    /** 高亮明暗主题模式 */
    theme?: ShikiThemeMode;
    /** 自定义 Diff 请求执行器 */
    fetcher?: DiffFetcher;
    /** 自定义 Shiki 高亮客户端 */
    shikiClient?: ShikiHighlightClient;
    /** 虚拟滚动视口高度 */
    viewportHeight?: number;
    /** 虚拟滚动单行高度 */
    rowHeight?: number;
    /** 虚拟滚动上下缓冲区行数 */
    overscan?: number;
    /** 初始滚动偏移 */
    initialScrollTop?: number;
    /** 基准切换通知回调 */
    onBasisChange?: (basis: DiffBasis) => void;
    /** Ignore Whitespace 切换通知回调 */
    onIgnoreWhitespaceChange?: (ignoreWhitespace: boolean) => void;
    /** Unified / Split 模式切换回调 */
    onViewModeChange?: (viewMode: DiffViewMode) => void;
    /** 自定义按块展开回调（缺省走控制器 expandChunk） */
    onExpandChunk?: (slice: DiffChunkSlice) => void | Promise<void>;
    /** 透传给内置 ImageDiff 的异步二进制预览解析器 */
    resolvePreview?: ImagePreviewResolver;
    /** 释放不再使用的图片预览句柄（同时用于 DiffViewer 迟到/被拒收/卸载清理与透传 ImageDiff） */
    releasePreview?: ImagePreviewReleaser;
    /** 可选透传给内置 ImageDiff 的同步预览来源（仍强制经字节审计，严禁裸 blob: URL） */
    previewSources?: Readonly<Record<string, ImagePreviewSourceInput>>;
    /** 预留给 10F.2 ImageDiff.svelte 的 Svelte 5 Snippet 渲染槽 */
    imageSlot?: Snippet<[DiffResponse]>;
    /** 预留给 10F.2 MetadataDiff.svelte（ModeOnly / RenameOnly / 复合纯元数据）的 Svelte 5 Snippet 渲染槽 */
    metadataSlot?: Snippet<[DiffResponse]>;
    /** 预留给自定义 Binary 摘要渲染的 Svelte 5 Snippet 渲染槽 */
    binarySlot?: Snippet<[DiffResponse]>;
    /** 预留给 12A.3 SplitDiff.svelte 的 Svelte 5 Snippet 渲染槽 */
    splitSlot?: Snippet<[DiffViewerSplitSlotContext]>;
  }

  let {
    controller,
    target,
    diff,
    initialBasis,
    initialIgnoreWhitespace,
    initialViewMode,
    basis,
    ignoreWhitespace,
    viewMode,
    theme = 'light',
    fetcher,
    shikiClient,
    viewportHeight = DEFAULT_DIFF_VIEWPORT_HEIGHT,
    rowHeight = DEFAULT_DIFF_ROW_HEIGHT,
    overscan = DEFAULT_DIFF_OVERSCAN,
    initialScrollTop = 0,
    onBasisChange,
    onIgnoreWhitespaceChange,
    onViewModeChange,
    onExpandChunk,
    resolvePreview,
    releasePreview,
    previewSources,
    imageSlot,
    metadataSlot,
    binarySlot,
    splitSlot,
  }: DiffViewerProps = $props();

  let ownedController = $state<DiffViewerController | null>(null);
  let controllerVersion = $state<number>(0);

  // 无控制器纯展示模式下的本地非受控状态覆盖，避免旧 prop 阻止用户切回
  let localBasisOverride = $state<DiffBasis | null>(null);
  let localIgnoreWhitespaceOverride = $state<boolean | null>(null);
  let localViewModeOverride = $state<DiffViewMode | null>(null);

  // 非受控但传入单向 prop 时记录上次已同步值，仅在外部 prop 真正变化时覆盖内部状态（P1-12）
  let lastSyncedController: DiffViewerController | null = null;
  let lastAppliedBasisProp: DiffBasis | undefined = undefined;
  let lastAppliedIgnoreWhitespaceProp: boolean | undefined = undefined;
  let lastAppliedViewModeProp: DiffViewMode | undefined = undefined;

  // 严格受控模式判定：外部同时提供值与更新回调时，由外部状态作为唯一权威源
  const isBasisControlled = $derived<boolean>(
    basis !== undefined && onBasisChange !== undefined,
  );
  const isIgnoreWhitespaceControlled = $derived<boolean>(
    ignoreWhitespace !== undefined && onIgnoreWhitespaceChange !== undefined,
  );
  const isViewModeControlled = $derived<boolean>(
    viewMode !== undefined && onViewModeChange !== undefined,
  );

  // 仅由“是否需要自建控制器”及外部依赖实例决定生命周期，避免切文件/切基准/切视图/切主题销毁重建 Worker
  const shouldOwnController = $derived<boolean>(
    controller === undefined && target !== undefined,
  );

  // 浏览器运行时按需自建内部控制器（外部已传 controller 或纯受控 diff 展示时不额外创建）
  $effect(() => {
    if (!shouldOwnController) {
      ownedController = null;
      return;
    }
    const currentFetcher = fetcher;
    const currentShikiClient = shikiClient;
    const initialOptions = untrack(() => ({
      fetcher: currentFetcher,
      shikiClient: currentShikiClient,
      releasePreview: (previewHandle: string, ctx?: { repoId?: string }) => {
        const currentReleaser = untrack(() => releasePreview);
        return (currentReleaser ?? defaultDiffReleasePreview)(previewHandle, ctx);
      },
      initialBasis: basis ?? initialBasis ?? 'Unstaged',
      initialIgnoreWhitespace: ignoreWhitespace ?? initialIgnoreWhitespace ?? false,
      initialViewMode: viewMode ?? initialViewMode ?? 'unified',
      initialTheme: theme,
    }));
    const created = createDiffViewerController(initialOptions);
    ownedController = created;
    return () => {
      created.dispose();
      if (ownedController === created) {
        ownedController = null;
      }
    };
  });

  const activeController = $derived<DiffViewerController | null>(
    controller ?? ownedController,
  );

  // 订阅控制器状态变更并确保卸载时解绑；使用 untrack 隔离 controllerVersion 读写防无限响应式循环（P0-01）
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

  // 联合同步外部 target / basis / ignoreWhitespace 到控制器，全程以 untrack 隔离控制器调用（P0-01 & P1-12）
  $effect(() => {
    const current = activeController;
    const nextTarget = target;
    const targetRepoId = nextTarget?.repoId;
    const targetRepoPath = nextTarget?.repoPath;
    const targetDisplayPath = nextTarget?.displayPath;
    const targetStateVersion = nextTarget?.stateVersion;
    const targetIndexVersion = nextTarget?.indexVersion;
    const nextBasisProp = basis;
    const nextIgnoreWhitespaceProp = ignoreWhitespace;
    const basisControlled = isBasisControlled;
    const iwControlled = isIgnoreWhitespaceControlled;

    void targetRepoId;
    void targetRepoPath;
    void targetDisplayPath;
    void targetStateVersion;
    void targetIndexVersion;

    untrack(() => {
      const controllerChanged = current !== lastSyncedController;
      if (controllerChanged) {
        lastSyncedController = current;
        if (current !== null && current === ownedController) {
          // 自建控制器构造时已采纳当前 prop 作为初值，避免冗余覆盖
          lastAppliedBasisProp = nextBasisProp;
          lastAppliedIgnoreWhitespaceProp = nextIgnoreWhitespaceProp;
        } else {
          lastAppliedBasisProp = undefined;
          lastAppliedIgnoreWhitespaceProp = undefined;
        }
      }

      const shouldSyncBasis =
        nextBasisProp !== undefined &&
        (basisControlled || nextBasisProp !== lastAppliedBasisProp);
      const shouldSyncIw =
        nextIgnoreWhitespaceProp !== undefined &&
        (iwControlled || nextIgnoreWhitespaceProp !== lastAppliedIgnoreWhitespaceProp);

      if (shouldSyncBasis) {
        lastAppliedBasisProp = nextBasisProp;
      }
      if (shouldSyncIw) {
        lastAppliedIgnoreWhitespaceProp = nextIgnoreWhitespaceProp;
      }

      if (current === null) {
        if (shouldSyncBasis && !basisControlled) {
          localBasisOverride = nextBasisProp;
        }
        if (shouldSyncIw && !iwControlled) {
          localIgnoreWhitespaceOverride = nextIgnoreWhitespaceProp;
        }
        return;
      }

      if (nextTarget !== undefined) {
        void current.setTarget(nextTarget, {
          basis: shouldSyncBasis ? nextBasisProp : undefined,
          ignoreWhitespace: shouldSyncIw ? nextIgnoreWhitespaceProp : undefined,
        });
        return;
      }

      if (shouldSyncBasis) {
        void current.setBasis(nextBasisProp);
      }
      if (shouldSyncIw) {
        void current.setIgnoreWhitespace(nextIgnoreWhitespaceProp);
      }
    });
  });

  // 同步外部 viewMode prop（严格受控或外部值真正变化时才驱动切换）
  $effect(() => {
    const current = activeController;
    const nextViewModeProp = viewMode;
    const vmControlled = isViewModeControlled;

    untrack(() => {
      const shouldSyncViewMode =
        nextViewModeProp !== undefined &&
        (vmControlled || nextViewModeProp !== lastAppliedViewModeProp);
      if (!shouldSyncViewMode) {
        return;
      }
      lastAppliedViewModeProp = nextViewModeProp;

      if (current === null) {
        if (!vmControlled) {
          localViewModeOverride = nextViewModeProp;
        }
        return;
      }
      current.setViewMode(nextViewModeProp);
    });
  });

  // 同步高亮主题到控制器（untrack 隔离订阅回调）
  $effect(() => {
    const current = activeController;
    const nextTheme = theme;
    if (current === null) {
      return;
    }
    untrack(() => {
      void current.setTheme(nextTheme);
    });
  });

  const controllerState = $derived.by<DiffViewerState | null>(() => {
    void controllerVersion;
    return activeController !== null ? activeController.getState() : null;
  });

  const activeDiff = $derived<DiffResponse | null>(
    diff !== undefined ? diff : (controllerState?.activeDiff ?? null),
  );

  // 受控 diff 模式（无控制器）下用于与内置 ImageDiff 去重协调单次释放的句柄集合
  const controlledReleasedHandles = new Set<string>();

  async function releaseControlledHandleOnce(
    previewHandle: string,
    ctx?: { repoId?: string },
  ): Promise<void> {
    if (typeof previewHandle !== 'string') {
      return;
    }
    const normalized = previewHandle.trim();
    if (normalized.length === 0 || controlledReleasedHandles.has(normalized)) {
      return;
    }
    controlledReleasedHandles.add(normalized);
    const currentReleaser = untrack(() => releasePreview);
    await (currentReleaser ?? defaultDiffReleasePreview)(normalized, ctx);
  }

  // 透传给内置 ImageDiff 的统一去重释放器：与当前控制器共享同一已释放句柄集合，杜绝重复释放
  const coordinatedImageReleasePreview: ImagePreviewReleaser = (
    previewHandle: string,
    ctx?: { repoId?: string },
  ): Promise<void> => {
    const ctrl = untrack(() => activeController);
    if (ctrl !== null) {
      return ctrl.releasePreviewHandle(previewHandle, ctx);
    }
    return releaseControlledHandleOnce(previewHandle, ctx);
  };

  // 当使用外部自定义 imageSlot 渲染图片 Diff 时，将当前已交付视图的句柄标记为已移交，避免与外部 ImageDiff 重复释放
  $effect(() => {
    const ctrl = activeController;
    const currentDiff = activeDiff;
    const hasCustomImageSlot = imageSlot !== undefined;
    if (ctrl !== null && hasCustomImageSlot && currentDiff !== null && currentDiff.kind === 'Image') {
      untrack(() => {
        ctrl.markPreviewHandlesHandedOff(currentDiff);
      });
    }
  });

  // 受控 diff 展示且无自定义 imageSlot 时，按句柄身份键追踪，避免对象浅拷贝误释放，在句柄切换或卸载时释放旧句柄
  const controlledImageHandlesKey = $derived.by<string>(() => {
    if (
      activeController !== null ||
      imageSlot !== undefined ||
      diff === undefined ||
      diff === null ||
      diff.kind !== 'Image'
    ) {
      return '';
    }
    return extractDiffPreviewHandles(diff).join('|');
  });

  $effect(() => {
    const key = controlledImageHandlesKey;
    if (key.length === 0) {
      return;
    }
    const handles = key.split('|').filter((h) => h.length > 0);
    const repoId = untrack(() => diff?.repoId);
    return () => {
      const nextKey = untrack(() => controlledImageHandlesKey);
      const handedToCustomSlot = untrack(() => imageSlot !== undefined);
      if (handedToCustomSlot) {
        return;
      }
      // nextKey === key 仅发生在组件卸载时（释放全部）；nextKey !== key 为句柄切换（仅释放不再保留的旧句柄）
      const keepSet =
        nextKey === key
          ? new Set<string>()
          : new Set<string>(nextKey.split('|').filter((h) => h.length > 0));
      for (const handle of handles) {
        if (!keepSet.has(handle)) {
          void releaseControlledHandleOnce(handle, repoId !== undefined ? { repoId } : undefined);
        }
      }
    };
  });

  // 浏览器运行时按需懒加载默认 ImageDiff / MetadataDiff（SSR 阶段保持回退卡片确保 10E.1 兼容）
  let LoadedImageDiff = $state<Component<ImageDiffProps> | null>(null);
  let LoadedMetadataDiff = $state<Component<MetadataDiffProps> | null>(null);
  let imageDiffLoading = false;
  let metadataDiffLoading = false;
  let componentAlive = true;

  onDestroy(() => {
    componentAlive = false;
  });

  $effect(() => {
    const currentDiff = activeDiff;
    const kind = currentDiff?.kind ?? null;
    const isPureMeta = currentDiff !== null && isPureMetadataDiff(currentDiff);
    const hasImageSlot = imageSlot !== undefined;
    const hasMetadataSlot = metadataSlot !== undefined;

    if (kind === 'Image' && !hasImageSlot && LoadedImageDiff === null && !imageDiffLoading) {
      imageDiffLoading = true;
      void import('./ImageDiff.svelte')
        .then((mod) => {
          if (componentAlive) {
            LoadedImageDiff = mod.default;
          }
        })
        .catch(() => {
          // 动态加载失败时保留回退卡片展示，不中断视图渲染
        })
        .finally(() => {
          imageDiffLoading = false;
        });
    }

    if (isPureMeta && !hasMetadataSlot && LoadedMetadataDiff === null && !metadataDiffLoading) {
      metadataDiffLoading = true;
      void import('./MetadataDiff.svelte')
        .then((mod) => {
          if (componentAlive) {
            LoadedMetadataDiff = mod.default;
          }
        })
        .catch(() => {
          // 动态加载失败时保留回退卡片展示，不中断视图渲染
        })
        .finally(() => {
          metadataDiffLoading = false;
        });
    }
  });

  // 基准、忽略空白与视图模式统一共享单一权威状态来源，确保标题/按钮选中态与实际请求参数完全一致（P1-12）
  const activeBasis = $derived<DiffBasis>(
    isBasisControlled
      ? (basis ?? 'Unstaged')
      : activeController !== null
        ? (controllerState?.basis ?? basis ?? initialBasis ?? activeDiff?.basis ?? 'Unstaged')
        : (localBasisOverride ?? basis ?? initialBasis ?? activeDiff?.basis ?? 'Unstaged'),
  );

  const activeIgnoreWhitespace = $derived<boolean>(
    isIgnoreWhitespaceControlled
      ? (ignoreWhitespace ?? false)
      : activeController !== null
        ? (controllerState?.ignoreWhitespace ??
            ignoreWhitespace ??
            initialIgnoreWhitespace ??
            activeDiff?.ignoreWhitespace ??
            false)
        : (localIgnoreWhitespaceOverride ??
            ignoreWhitespace ??
            initialIgnoreWhitespace ??
            activeDiff?.ignoreWhitespace ??
            false),
  );

  const activeViewMode = $derived<DiffViewMode>(
    isViewModeControlled
      ? (viewMode ?? 'unified')
      : activeController !== null
        ? (controllerState?.viewMode ?? viewMode ?? initialViewMode ?? 'unified')
        : (localViewModeOverride ?? viewMode ?? initialViewMode ?? 'unified'),
  );

  const isLoading = $derived<boolean>(controllerState?.loading ?? false);
  const activeError = $derived(controllerState?.error ?? null);

  const headerMeta = $derived<DiffHeaderMetaSummary | null>(
    activeDiff !== null ? buildDiffHeaderMeta(activeDiff) : null,
  );

  const fallbackPathTitle = $derived<string | null>(
    target?.displayPath ?? target?.repoPath ?? controllerState?.target?.displayPath ?? controllerState?.target?.repoPath ?? null,
  );

  const isBasisSwitchable = $derived<boolean>(activeBasis !== 'Commit');

  const handleChunkExpand = async (slice: DiffChunkSlice): Promise<void> => {
    if (onExpandChunk) {
      await onExpandChunk(slice);
      return;
    }
    if (activeController !== null) {
      await activeController.expandChunk(slice);
    }
  };

  const splitSlotContext = $derived.by<DiffViewerSplitSlotContext | null>(() => {
    if (activeDiff === null) {
      return null;
    }
    return {
      diff: activeDiff,
      highlightedLines: controllerState?.highlightedLines ?? new Map(),
      expandedChunks: controllerState?.expandedChunks ?? new Map(),
      expandingChunkKeys: controllerState?.expandingChunkKeys ?? new Set(),
      chunkErrors: controllerState?.chunkErrors ?? new Map(),
      onExpandChunk: handleChunkExpand,
      ignoreWhitespace: activeIgnoreWhitespace,
      highlightLanguage: controllerState?.highlightLanguage ?? '',
      highlightPending: controllerState?.highlightPending ?? false,
    };
  });

  function selectBasis(nextBasis: DiffBasis): void {
    if (activeBasis === nextBasis) {
      return;
    }
    onBasisChange?.(nextBasis);
    // 严格受控模式下仅触发外部回调，避免擅自修改 controller 导致显示与请求分裂
    if (isBasisControlled) {
      return;
    }
    if (activeController !== null) {
      void activeController.setBasis(nextBasis);
    } else {
      localBasisOverride = nextBasis;
    }
  }

  function toggleIgnoreWhitespace(): void {
    const nextValue = !activeIgnoreWhitespace;
    onIgnoreWhitespaceChange?.(nextValue);
    if (isIgnoreWhitespaceControlled) {
      return;
    }
    if (activeController !== null) {
      void activeController.setIgnoreWhitespace(nextValue);
    } else {
      localIgnoreWhitespaceOverride = nextValue;
    }
  }

  function selectViewMode(nextMode: DiffViewMode): void {
    if (activeViewMode === nextMode) {
      return;
    }
    onViewModeChange?.(nextMode);
    if (isViewModeControlled) {
      return;
    }
    if (activeController !== null) {
      activeController.setViewMode(nextMode);
    } else {
      localViewModeOverride = nextMode;
    }
  }

  function retryLoad(): void {
    if (activeController !== null) {
      void activeController.loadDiff();
    }
  }
</script>

<section
  class="diff-viewer-root"
  data-focus-scope="diff_viewer"
  data-testid="diff-viewer-root"
  data-basis={activeBasis}
  data-view-mode={activeViewMode}
  data-ignore-whitespace={activeIgnoreWhitespace ? 'true' : 'false'}
  data-diff-kind={activeDiff?.kind ?? 'none'}
  aria-label="文件 Diff 检视器"
>
  <!-- 顶部 Diff 工具条：文件标题、元信息、双基准切换、视图模式与忽略空白开关 -->
  <header class="diff-toolbar" data-testid="diff-viewer-toolbar">
    <div class="diff-file-identity">
      {#if headerMeta !== null}
        <div class="file-title-row">
          <strong class="file-title" data-testid="diff-file-title">{headerMeta.title}</strong>
          <span class="kind-badge" data-testid="diff-kind-badge">{headerMeta.kindLabel}</span>
          {#if activeDiff !== null && activeDiff.kind === 'Text' && controllerState?.highlightLanguage}
            <span class="lang-badge" data-testid="diff-lang-badge">
              {controllerState.highlightLanguage}
            </span>
          {/if}
        </div>
        <div class="file-meta-row">
          <span class="file-path" data-testid="diff-file-path">{headerMeta.displayPath}</span>
          {#if headerMeta.renameText !== null}
            <span class="meta-pill meta-pill-rename" data-testid="diff-meta-rename">
              重命名: {headerMeta.renameText}
            </span>
          {/if}
          {#if headerMeta.modeChangeText !== null}
            <span class="meta-pill meta-pill-mode" data-testid="diff-meta-mode">
              权限: {headerMeta.modeChangeText}
            </span>
          {/if}
        </div>
      {:else if fallbackPathTitle !== null}
        <div class="file-title-row">
          <strong class="file-title" data-testid="diff-file-title">{fallbackPathTitle}</strong>
        </div>
      {:else}
        <div class="file-title-row">
          <strong class="file-title file-title-muted" data-testid="diff-file-title">
            未选择变更文件
          </strong>
        </div>
      {/if}
    </div>

    <div class="diff-toolbar-controls">
      <!-- 双基准切换（Unstaged: Index -> Working Tree / Staged: HEAD -> Index） -->
      {#if isBasisSwitchable}
        <div class="segmented-group" role="group" aria-label="Diff 对比基准">
          <button
            type="button"
            class={['segmented-btn', activeBasis === 'Unstaged' && 'segmented-btn-active']}
            data-testid="diff-basis-unstaged"
            aria-pressed={activeBasis === 'Unstaged'}
            onclick={() => selectBasis('Unstaged')}
          >
            Unstaged
          </button>
          <button
            type="button"
            class={['segmented-btn', activeBasis === 'Staged' && 'segmented-btn-active']}
            data-testid="diff-basis-staged"
            aria-pressed={activeBasis === 'Staged'}
            onclick={() => selectBasis('Staged')}
          >
            Staged
          </button>
        </div>
      {:else}
        <span class="readonly-basis-badge" data-testid="diff-basis-commit">Commit</span>
      {/if}

      <!-- 视图切换：Unified / Split（为 12A.3 SplitDiff 预留） -->
      <div class="segmented-group" role="group" aria-label="Diff 展示模式">
        <button
          type="button"
          class={['segmented-btn', activeViewMode === 'unified' && 'segmented-btn-active']}
          data-testid="diff-view-unified"
          aria-pressed={activeViewMode === 'unified'}
          onclick={() => selectViewMode('unified')}
        >
          Unified
        </button>
        <button
          type="button"
          class={['segmented-btn', activeViewMode === 'split' && 'segmented-btn-active']}
          data-testid="diff-view-split"
          aria-pressed={activeViewMode === 'split'}
          onclick={() => selectViewMode('split')}
        >
          Split
        </button>
      </div>

      <!-- Ignore Whitespace 开关 -->
      <button
        type="button"
        class={['toggle-btn', activeIgnoreWhitespace && 'toggle-btn-active']}
        data-testid="diff-ignore-whitespace-toggle"
        aria-pressed={activeIgnoreWhitespace}
        title="忽略行内空白变更（开启期间仅阅读，不执行局部 Patch 写入）"
        onclick={toggleIgnoreWhitespace}
      >
        Ignore Whitespace
      </button>
    </div>
  </header>

  <!-- 主内容区：按加载/错误/空态与 DiffKind 分发至对应视图或预留渲染槽 -->
  <div class="diff-viewer-body" data-testid="diff-viewer-body">
    {#if isLoading && activeDiff === null}
      <div class="state-card" data-testid="diff-viewer-loading" role="status" aria-live="polite">
        正在加载 {activeBasis} Diff...
      </div>
    {:else if activeError !== null}
      <div
        class="state-card state-card-error"
        data-testid="diff-viewer-error"
        data-error-code={activeError.code}
        role="alert"
      >
        <div class="state-card-header">
          <strong>无法读取 Diff [{activeError.code}]</strong>
          {#if activeController !== null}
            <button
              type="button"
              class="card-action-btn"
              data-testid="diff-retry-button"
              onclick={retryLoad}
            >
              重试
            </button>
          {/if}
        </div>
        <p class="state-card-desc">{activeError.message}</p>
      </div>
    {:else if activeDiff === null}
      <div class="state-card state-card-empty" data-testid="diff-viewer-empty">
        请从左侧文件列表选择变更文件以查看差异。
      </div>
    {:else if activeDiff.kind === 'Image'}
      {#if imageSlot}
        <div class="slot-host" data-testid="diff-slot-image">
          {@render imageSlot(activeDiff)}
        </div>
      {:else if LoadedImageDiff !== null}
        <div class="slot-host" data-testid="diff-fallback-image" aria-label="图片变更摘要">
          <LoadedImageDiff
            diff={activeDiff}
            {resolvePreview}
            releasePreview={coordinatedImageReleasePreview}
            {previewSources}
          />
        </div>
      {:else}
        <article class="fallback-card" data-testid="diff-fallback-image" aria-label="图片变更摘要">
          <h3 class="fallback-title">图片差异预览槽（Image）</h3>
          <p class="fallback-desc">
            当前文件为图片资源（{activeDiff.displayPath}），完整新旧可视化对比将由图片对比视图提供。
          </p>
          <dl class="meta-kv-list">
            <dt>旧版本</dt>
            <dd data-testid="diff-image-old-summary">
              {formatImageSideSummary(activeDiff.imageDiff?.oldSide ?? null)}
            </dd>
            <dt>新版本</dt>
            <dd data-testid="diff-image-new-summary">
              {formatImageSideSummary(activeDiff.imageDiff?.newSide ?? null)}
            </dd>
            <dt>对比基准</dt>
            <dd>{activeDiff.basis}</dd>
          </dl>
        </article>
      {/if}
    {:else if isPureMetadataDiff(activeDiff)}
      {#if metadataSlot}
        <div class="slot-host slot-host-metadata" data-testid="diff-slot-metadata">
          {@render metadataSlot(activeDiff)}
        </div>
      {:else if LoadedMetadataDiff !== null}
        <div
          class="slot-host slot-host-metadata"
          data-testid="diff-fallback-metadata"
          data-metadata-kind={activeDiff.kind}
          data-metadata-compound={isCompoundPureMetadataDiff(activeDiff) ? 'true' : 'false'}
          aria-label="文件元数据变更卡片"
        >
          <LoadedMetadataDiff diff={activeDiff} />
        </div>
      {:else}
        <div class="slot-host slot-host-metadata">
          <article
            class="fallback-card"
            data-testid="diff-fallback-metadata"
            data-metadata-kind={activeDiff.kind}
            data-metadata-compound={isCompoundPureMetadataDiff(activeDiff) ? 'true' : 'false'}
            aria-label="文件元数据变更卡片"
          >
            <h3 class="fallback-title">
              {#if isCompoundPureMetadataDiff(activeDiff)}
                纯文件重命名与权限变更（无内容差异）
              {:else if activeDiff.kind === 'ModeOnly'}
                文件权限变更（ModeOnly）
              {:else}
                纯文件重命名（RenameOnly）
              {/if}
            </h3>
            <p class="fallback-desc">
              {#if isCompoundPureMetadataDiff(activeDiff)}
                文件内容 100% 相同，仅文件路径重命名且 Git 文件模式同步变更，不生成虚假文本 Hunk。
              {:else if activeDiff.kind === 'ModeOnly'}
                文件内容未发生变化，仅 Git 文件模式发生变更，不生成虚假文本 Hunk。
              {:else}
                文件内容 100% 相同，仅文件路径发生重命名，不生成虚假文本 Hunk。
              {/if}
            </p>
            <dl class="meta-kv-list">
              {#if activeDiff.oldPath !== null || activeDiff.newPath !== null}
                <dt>路径变更</dt>
                <dd
                  class="diff-content"
                  data-testid="diff-metadata-path-change"
                  data-allow-contextmenu="true"
                >
                  {activeDiff.oldPath ?? '(无)'} → {activeDiff.newPath ?? '(无)'}
                </dd>
              {/if}
              {#if activeDiff.oldMode !== null || activeDiff.newMode !== null}
                <dt>模式变更</dt>
                <dd
                  class="diff-content"
                  data-testid="diff-metadata-mode-change"
                  data-allow-contextmenu="true"
                >
                  {describeGitFileMode(activeDiff.oldMode)} → {describeGitFileMode(activeDiff.newMode)}
                </dd>
              {/if}
              <dt>对比基准</dt>
              <dd>{activeDiff.basis}</dd>
            </dl>
          </article>
        </div>
      {/if}
    {:else if activeDiff.kind === 'Binary'}
      {#if binarySlot}
        <div class="slot-host" data-testid="diff-slot-binary">
          {@render binarySlot(activeDiff)}
        </div>
      {:else}
        <article class="fallback-card" data-testid="diff-fallback-binary" aria-label="二进制文件差异摘要">
          <h3 class="fallback-title">二进制文件变更（Binary）</h3>
          <p class="fallback-desc" data-testid="diff-binary-summary-text">
            {activeDiff.contentText ?? '该文件为二进制内容，已省略原始文本 Diff。'}
          </p>
          <dl class="meta-kv-list">
            <dt>文件体积</dt>
            <dd>{formatByteSize(activeDiff.totalBytes)}</dd>
            {#if activeDiff.oldMode !== null || activeDiff.newMode !== null}
              <dt>文件模式</dt>
              <dd>
                {describeGitFileMode(activeDiff.oldMode)} → {describeGitFileMode(activeDiff.newMode)}
              </dd>
            {/if}
            <dt>对比基准</dt>
            <dd>{activeDiff.basis}</dd>
          </dl>
        </article>
      {/if}
    {:else if activeViewMode === 'split'}
      {#if splitSlot && splitSlotContext !== null}
        <div class="slot-host" data-testid="diff-slot-split">
          {@render splitSlot(splitSlotContext)}
        </div>
      {:else}
        <article class="fallback-card" data-testid="diff-fallback-split" aria-label="Split Diff 预留视图">
          <h3 class="fallback-title">Split 左右对齐视图槽</h3>
          <p class="fallback-desc">
            当前未注入 Split 视图实现（计划波次 12A.3 接入左右对齐虚拟滚动组件），可先切回 Unified 视图查看完整文本差异。
          </p>
          <div class="fallback-actions">
            <button
              type="button"
              class="card-action-btn"
              data-testid="diff-fallback-switch-unified"
              onclick={() => selectViewMode('unified')}
            >
              切回 Unified 视图
            </button>
          </div>
        </article>
      {/if}
    {:else}
      <UnifiedDiff
        diff={activeDiff}
        highlightedLines={controllerState?.highlightedLines}
        expandedChunks={controllerState?.expandedChunks}
        expandingChunkKeys={controllerState?.expandingChunkKeys}
        chunkErrors={controllerState?.chunkErrors}
        onExpandChunk={handleChunkExpand}
        {viewportHeight}
        {rowHeight}
        {overscan}
        {initialScrollTop}
        highlightPending={controllerState?.highlightPending ?? false}
        highlightLanguage={controllerState?.highlightLanguage}
        ignoreWhitespace={activeIgnoreWhitespace}
      />
    {/if}
  </div>
</section>

<style>
  .diff-viewer-root {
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

  .diff-toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    min-height: var(--toolbar-height);
    padding: var(--space-2) var(--space-3);
    background: var(--bg-toolbar);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .diff-file-identity {
    display: flex;
    flex-direction: column;
    gap: var(--space-half);
    min-width: 0;
    flex: 1;
  }

  .file-title-row {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .file-title {
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .file-title-muted {
    color: var(--text-muted);
    font-weight: 500;
  }

  .kind-badge,
  .lang-badge,
  .readonly-basis-badge {
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    border: var(--space-hairline) solid var(--border-subtle);
    background: var(--bg-surface);
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    white-space: nowrap;
    flex-shrink: 0;
  }

  .file-meta-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1);
    min-width: 0;
  }

  .file-path {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    color: var(--text-secondary);
    min-width: 0;
    max-width: 100%;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .meta-pill {
    padding: var(--space-half) var(--space-1);
    border-radius: var(--radius-sm);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    background: var(--bg-surface);
    color: var(--text-secondary);
    border: var(--space-hairline) solid var(--border-subtle);
    max-width: 100%;
    overflow-wrap: anywhere;
  }

  .meta-pill-rename {
    background: var(--bg-selected);
    color: var(--text-primary);
  }

  .meta-pill-mode {
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
  }

  .diff-toolbar-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    flex-shrink: 0;
  }

  .segmented-group {
    display: inline-flex;
    align-items: center;
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    overflow: hidden;
    background: var(--bg-surface);
  }

  .segmented-btn {
    padding: var(--space-1) var(--space-2);
    border: none;
    background: transparent;
    color: var(--text-secondary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .segmented-btn + .segmented-btn {
    border-left: var(--space-hairline) solid var(--border-subtle);
  }

  .segmented-btn:hover {
    background: var(--bg-surface-hover);
    color: var(--text-primary);
  }

  .segmented-btn-active {
    background: var(--accent-primary);
    color: var(--accent-contrast);
    font-weight: 600;
  }

  .segmented-btn-active:hover {
    background: var(--accent-primary);
    color: var(--accent-contrast);
  }

  .toggle-btn,
  .card-action-btn {
    padding: var(--space-1) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-surface);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
  }

  .toggle-btn:hover,
  .card-action-btn:hover {
    background: var(--bg-surface-hover);
  }

  .toggle-btn-active {
    background: var(--bg-selected);
    border-color: var(--accent-primary);
    color: var(--text-primary);
    font-weight: 600;
  }

  .segmented-btn:focus-visible,
  .toggle-btn:focus-visible,
  .card-action-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .diff-viewer-body {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }

  .slot-host {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    min-width: 0;
    overflow: hidden;
  }

  .slot-host-metadata {
    overflow-y: auto;
    overflow-x: hidden;
    overscroll-behavior: contain;
  }

  .state-card,
  .fallback-card {
    margin: var(--space-3);
    padding: var(--space-3);
    border: var(--space-hairline) solid var(--border-subtle);
    border-radius: var(--radius-md);
    background: var(--bg-surface);
    color: var(--text-primary);
    display: flex;
    flex-direction: column;
    gap: var(--space-2);
    min-width: 0;
    overflow-y: auto;
    overflow-x: hidden;
  }

  .state-card-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
    border-color: var(--border-strong);
  }

  .state-card-empty {
    color: var(--text-muted);
  }

  .state-card-header {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .state-card-desc,
  .fallback-desc {
    margin: 0;
    font-size: var(--font-size-sm);
    color: var(--text-secondary);
  }

  .state-card-error .state-card-desc {
    color: var(--status-error-text);
  }

  .fallback-title {
    margin: 0;
    font-size: var(--font-size-md);
    font-weight: 600;
    color: var(--text-primary);
  }

  .fallback-actions {
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }

  .meta-kv-list {
    display: grid;
    grid-template-columns: minmax(0, var(--meta-label-width)) minmax(0, 1fr);
    gap: var(--space-1) var(--space-3);
    margin: 0;
    min-width: 0;
    font-size: var(--font-size-sm);
  }

  .meta-kv-list dt {
    color: var(--text-muted);
    font-weight: 500;
    min-width: 0;
  }

  .meta-kv-list dd {
    margin: 0;
    min-width: 0;
    font-family: var(--font-mono);
    color: var(--text-primary);
    overflow-wrap: anywhere;
    word-break: break-word;
    user-select: text;
    -webkit-user-select: text;
  }
</style>
