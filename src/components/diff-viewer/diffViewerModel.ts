import { IPC_COMMANDS, getIpcTransportAdapter, invokeCommand, isTauriRuntime } from '$lib/ipc';
import type {
  CommandError,
  DiffBasis,
  DiffChunkSlice,
  DiffKind,
  DiffLine,
  DiffRequest,
  DiffResponse,
  ImageSideMetadata,
} from '$lib/ipc';
import type { ImagePreviewReleaser } from './imagePreviewModel';
import type { HighlightInputLine, HighlightedToken, ShikiHighlightClient, ShikiThemeMode } from './shiki.worker';
import { formatByteSize, makeDiffLineKey } from './unifiedDiffFormat';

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
export async function defaultDiffReleasePreview(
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
export function hasDiffPathChange(diff: DiffResponse): boolean {
  return (
    diff.oldPath !== null &&
    diff.newPath !== null &&
    diff.oldPath.length > 0 &&
    diff.newPath.length > 0 &&
    diff.oldPath !== diff.newPath
  );
}

/** 判定 DiffResponse 是否包含 Git 文件权限位变更 */
export function hasDiffModeChange(diff: DiffResponse): boolean {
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
export function extractBaseFileName(displayPath: string): string {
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

export function makeHighlightContextKey(
  diff: DiffResponse,
  theme: ShikiThemeMode,
): string {
  return `${diff.repoId}|${diff.repoPath}|${diff.basis}|${diff.ignoreWhitespace ? 'iw1' : 'iw0'}|${diff.sourceFingerprint}|${theme}`;
}

export function buildHighlightInputsForLines(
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

export function parseHunkIndexFromId(hunkId: string, fallbackIndex: number): number {
  const match = /^hunk-(\d+)$/.exec(hunkId);
  if (match) {
    const parsed = Number.parseInt(match[1], 10);
    if (Number.isSafeInteger(parsed) && parsed >= 0) {
      return parsed;
    }
  }
  return fallbackIndex;
}

export function groupLinesByHunk(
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

export function isSameSelectionTarget(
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
