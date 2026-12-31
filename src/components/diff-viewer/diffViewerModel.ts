import { IPC_COMMANDS, getIpcTransportAdapter, invokeCommand, isTauriRuntime } from '$lib/ipc';
import type {
  CommandError,
  DiffBasis,
  DiffChunkSlice,
  DiffKind,
  DiffLine,
  DiffRequest,
  DiffResponse,
  HunkAction,
  ImageSideMetadata,
} from '$lib/ipc';
import type { DiffBasisAvailability } from './diffBasisModel';
import type { HunkHeaderTarget } from './hunkActionsModel';
import type { ImagePreviewReleaser } from './imagePreviewModel';
import type { HighlightInputLine, HighlightedToken, ShikiHighlightClient, ShikiThemeMode } from './shiki.worker';
import {
  formatByteSize,
  formatTruncatedReasonLabel,
  makeChunkKey,
  makeDiffLineKey,
  type DiffScrollAnchor,
} from './unifiedDiffFormat';

export type DiffViewMode = 'unified' | 'split';

/** 大 Diff 默认折叠摘要保护的行数阈值 */
export const LARGE_DIFF_LINE_THRESHOLD = 400;

/** 大 Diff 默认折叠摘要保护的字节体积阈值（128 KiB） */
export const LARGE_DIFF_BYTE_THRESHOLD = 128 * 1024;

/** 大 Diff 默认折叠摘要保护的单 Hunk 拆分片数阈值 */
export const LARGE_DIFF_CHUNK_THRESHOLD = 2;

/** 大 Diff 摘要保护形态：无需保护 / 默认折叠预览 / 后端分片摘要 */
export type LargeDiffSummaryMode = 'none' | 'folded_preview' | 'chunked_summary';

/** 大 Diff 摘要评估结果 */
export interface LargeDiffSummaryEvaluation {
  /** 是否触发大 Diff 按需展开保护 */
  isLarge: boolean;
  /** 保护形态 */
  mode: LargeDiffSummaryMode;
  /** 绑定仓库、提交、父节点、路径、空白设置与源指纹的唯一身份键 */
  diffKey: string;
  /** 总行数 */
  totalLines: number;
  /** 总字节体积 */
  totalBytes: number;
  /** 最长单行字符数 */
  maxLineChars: number;
  /** Hunk 数量 */
  hunkCount: number;
  /** 分片总数 */
  totalChunks: number;
  /** 已按需展开的分片数 */
  loadedChunks: number;
  /** 下一个待按需展开的分片切片（无未加载分片时为 null） */
  nextUnloadedSlice: DiffChunkSlice | null;
  /** 触发保护的中文原因列表 */
  reasons: string[];
  /** 紧凑统计指标文案 */
  metricsText: string;
  /** 当前保护状态中文说明 */
  protectionHint: string;
}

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

/** Split 视图槽（12A.3 SplitDiff 与外部自定义注入共用）的完整上下文载荷 */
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
  /** 可选跨视图逻辑滚动锚点（Unified ↔ Split 切换保留滚动位置） */
  scrollAnchor?: DiffScrollAnchor | null;
  /** 可选滚动锚点变更回调 */
  onScrollAnchorChange?: (anchor: DiffScrollAnchor | null) => void;
  /** 可选虚拟滚动视口与行高配置 */
  viewportHeight?: number;
  rowHeight?: number;
  overscan?: number;
  initialScrollTop?: number;
  /** 可选双基准存在性与切基准回调 */
  basisAvailability?: DiffBasisAvailability;
  onSwitchBasis?: (nextBasis: DiffBasis) => void;
  /** 可选 Hunk 局部写入上下文（12B.3） */
  hunkActionsEnabled?: boolean;
  hunkActionBusy?: boolean;
  pendingHunkKey?: string | null;
  hunkAllowedActions?: readonly HunkAction[];
  hunkUntrackedDiscardHint?: string | null;
  hunkDisabledReason?: string | null;
  /** 当前展示 Diff 绑定的完整身份键（含仓库代次、文件代次、路径、指纹与双版本，用于重挂载与旧监听作废） */
  hunkIdentityKey?: string;
  onRequestHunkAction?: (target: HunkHeaderTarget, action: HunkAction) => void;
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
  /** 控制器每次真正校验通过并接纳新 Diff 批次时单调递增（区分同版本同指纹新旧加载批次，R3-P1-03） */
  acceptedDiffGeneration?: number;
  /** 当前在途 Diff 请求绑定的恢复锁与刷新批次元数据（非恢复期请求或无在途请求时为 null，R6-P1-03） */
  activeRecoveryBinding?: DiffLoadRecoveryBinding | null;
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

/** 恢复期 Diff 请求绑定的仓库会话、锁代次、显式刷新尝试代次与快照接纳批次元数据（R6-P1-03） */
export interface DiffLoadRecoveryBinding {
  readonly repoId: string;
  readonly selectionGeneration: number | null;
  readonly lockSeq: number;
  readonly refreshSeq: number;
  readonly refreshAttemptSeq: number;
  readonly confirmSeq: number;
}

/** 严格比对两份恢复期 Diff 请求绑定是否完全一致（R6-P1-03） */
export function isSameDiffLoadRecoveryBinding(
  a: DiffLoadRecoveryBinding | null | undefined,
  b: DiffLoadRecoveryBinding | null | undefined,
): boolean {
  if (a == null || b == null) {
    return false;
  }
  return (
    a.repoId === b.repoId &&
    a.selectionGeneration === b.selectionGeneration &&
    a.lockSeq === b.lockSeq &&
    a.refreshSeq === b.refreshSeq &&
    a.refreshAttemptSeq === b.refreshAttemptSeq &&
    a.confirmSeq === b.confirmSeq
  );
}

/** Diff 控制器单次加载请求的明确落定终态（包含请求 ID、接纳代次、恢复绑定与丢弃原因，供补偿刷新严格核验，R2-P1-03 / R3-P1-02 / R6-P1-03） */
export interface DiffLoadSettlement {
  readonly status:
    | 'accepted'
    | 'empty'
    | 'error'
    | 'dropped'
    | 'superseded'
    | 'disposed';
  readonly requestId: string | null;
  readonly acceptedDiffGeneration: number | null;
  readonly diff: DiffResponse | null;
  readonly error: CommandError | null;
  readonly droppedReason: DiffResponseValidationFailureReason | null;
  readonly recoveryBinding?: DiffLoadRecoveryBinding | null;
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
  /** 触发一次新 Diff 加载并返回本次请求的明确落定终态（可绑定恢复锁代次与刷新批次，R3-P1-02 / R6-P1-03） */
  loadDiffWithSettlement?(options?: {
    readonly recoveryBinding?: DiffLoadRecoveryBinding | null;
  }): Promise<DiffLoadSettlement>;
  /** 同步读取控制器最近一次已落定加载的终态快照（无在途加载时避免额外微任务跳数，R3-P1-02） */
  getLastLoadSettlement?(): DiffLoadSettlement;
  /** 等待当前在途 Diff 加载（含期间切到新目标触发的最新加载）落定并返回明确终态（R2-P1-03 / R3-P1-02） */
  waitForActiveLoad?(): Promise<DiffLoadSettlement>;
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

/** 构造绑定仓库、提交、父节点、路径、基准、忽略空白与源指纹的唯一 Diff 身份键 */
export function buildLargeDiffIdentityKey(diff: DiffResponse): string {
  return [
    diff.repoId,
    diff.commitOid ?? '',
    diff.parentOid ?? '',
    diff.repoPath,
    diff.basis,
    diff.ignoreWhitespace ? 'iw1' : 'iw0',
    diff.sourceFingerprint,
  ].join('|');
}

/**
 * 判定单个 DiffResponse 是否属于大 Diff / 分片 Diff 并生成结构化保护摘要：
 * - 仅针对 Text 差异生效（Image / ModeOnly / RenameOnly / Binary 保持其专属视图）；
 * - 后端已启用 `summaryOnly: true` 时返回 `chunked_summary`，保留现有分片目录并支持逐片增量展开；
 * - 未进入 `summaryOnly` 时，仅在行数、字节体积、截断标记、单 Hunk 超限拆片（`slice.totalChunks > 1`）
 *   或未全量加载的单分片响应（`diff.lines.length < totalLines`）任一命中时返回 `folded_preview`，
 *   不会将常规多 Hunk 小文本改动误判为大 Diff。
 */
export function evaluateLargeDiffSummary(
  diff: DiffResponse | null,
  expandedChunks?: ReadonlyMap<string, readonly DiffLine[]>,
): LargeDiffSummaryEvaluation {
  if (diff === null || diff.kind !== 'Text') {
    return {
      isLarge: false,
      mode: 'none',
      diffKey: '',
      totalLines: 0,
      totalBytes: 0,
      maxLineChars: 0,
      hunkCount: 0,
      totalChunks: 0,
      loadedChunks: 0,
      nextUnloadedSlice: null,
      reasons: [],
      metricsText: '',
      protectionHint: '',
    };
  }

  const diffKey = buildLargeDiffIdentityKey(diff);
  const totalLines = Math.max(diff.totalLines, diff.lines.length);
  const totalBytes = Math.max(0, diff.totalBytes);
  const maxLineChars = Math.max(0, diff.maxLineChars);
  const sortedChunks = [...diff.chunks].sort((a, b) =>
    a.hunkIndex !== b.hunkIndex ? a.hunkIndex - b.hunkIndex : a.chunkIndex - b.chunkIndex,
  );
  const totalChunks = Math.max(diff.totalChunks, sortedChunks.length);
  const hunkCount = Math.max(
    diff.hunkCount,
    new Set(sortedChunks.map((slice) => slice.hunkIndex)).size,
  );

  const reasons: string[] = [];
  for (const truncated of diff.truncatedReasons) {
    const label = formatTruncatedReasonLabel(truncated);
    if (!reasons.includes(label)) {
      reasons.push(label);
    }
  }

  if (diff.summaryOnly) {
    let loadedChunks = 0;
    let nextUnloadedSlice: DiffChunkSlice | null = null;
    for (const slice of sortedChunks) {
      const key = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
      if (expandedChunks?.has(key)) {
        loadedChunks += 1;
      } else if (nextUnloadedSlice === null) {
        nextUnloadedSlice = slice;
      }
    }
    if (reasons.length === 0) {
      reasons.push('已启用分片摘要保护');
    }

    const chunkSummary =
      sortedChunks.length > 0
        ? ` · 已展开 ${loadedChunks}/${sortedChunks.length} 分片`
        : totalChunks > 1
          ? ` · 共 ${totalChunks} 分片`
          : '';
    const metricsText = `${totalLines} 行 · ${formatByteSize(totalBytes)}${chunkSummary}`;
    const protectionHint =
      nextUnloadedSlice !== null
        ? '已启用按分片增量展开保护，点击下方按钮或分片条目按需加载，不一次性渲染全部内容。'
        : sortedChunks.length > 0
          ? '当前文件的全部分片已按需展开完成。'
          : '此大文件超出按片索引上限，当前仅展示统计摘要。';

    return {
      isLarge: true,
      mode: 'chunked_summary',
      diffKey,
      totalLines,
      totalBytes,
      maxLineChars,
      hunkCount,
      totalChunks: Math.max(sortedChunks.length, totalChunks),
      loadedChunks,
      nextUnloadedSlice,
      reasons,
      metricsText,
      protectionHint,
    };
  }

  const hasSplitHunkChunk = sortedChunks.some(
    (slice) => slice.totalChunks >= LARGE_DIFF_CHUNK_THRESHOLD,
  );
  const isPartialChunkResponse = diff.lines.length < totalLines;

  if (totalLines >= LARGE_DIFF_LINE_THRESHOLD) {
    reasons.push(`变更行数较多（${totalLines} 行）`);
  }
  if (totalBytes >= LARGE_DIFF_BYTE_THRESHOLD) {
    reasons.push(`差异体积较大（${formatByteSize(totalBytes)}）`);
  }
  if (hasSplitHunkChunk) {
    reasons.push(`单区块已拆分为多分片（共 ${totalChunks} 分片）`);
  }
  if (isPartialChunkResponse) {
    reasons.push(`当前仅加载部分分片（${diff.lines.length}/${totalLines} 行）`);
  }

  if (reasons.length === 0) {
    return {
      isLarge: false,
      mode: 'none',
      diffKey,
      totalLines,
      totalBytes,
      maxLineChars,
      hunkCount,
      totalChunks,
      loadedChunks: totalChunks,
      nextUnloadedSlice: null,
      reasons: [],
      metricsText: '',
      protectionHint: '',
    };
  }

  let loadedChunks = totalChunks;
  let nextUnloadedSlice: DiffChunkSlice | null = null;

  if (isPartialChunkResponse) {
    if (sortedChunks.length > 0) {
      const lineCountByHunkId = new Map<string, number>();
      for (const line of diff.lines) {
        lineCountByHunkId.set(line.hunkId, (lineCountByHunkId.get(line.hunkId) ?? 0) + 1);
      }

      const slicesByHunkId = new Map<string, DiffChunkSlice[]>();
      for (const slice of sortedChunks) {
        const list = slicesByHunkId.get(slice.hunkId);
        if (list) {
          list.push(slice);
        } else {
          slicesByHunkId.set(slice.hunkId, [slice]);
        }
      }

      loadedChunks = 0;
      for (const slice of sortedChunks) {
        const presentLines = lineCountByHunkId.get(slice.hunkId) ?? 0;
        const hunkSlices = slicesByHunkId.get(slice.hunkId) ?? [];
        const hunkTotalLines = hunkSlices.reduce((sum, item) => sum + item.lineCount, 0);
        // 按 hunkId 精确归属主响应已载入切片，避免跨 Hunk 误跳过其他 Hunk 的 chunkIndex === 0 切片
        const isInPrimaryLines =
          presentLines > 0 &&
          (slice.totalChunks <= 1 ||
            (hunkSlices.length >= slice.totalChunks && presentLines >= hunkTotalLines) ||
            slice.chunkIndex === diff.chunkIndex);
        const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
        if (isInPrimaryLines || expandedChunks?.has(chunkKey)) {
          loadedChunks += 1;
        } else if (nextUnloadedSlice === null) {
          nextUnloadedSlice = slice;
        }
      }
    } else {
      const primaryLoaded = diff.lines.length > 0 ? 1 : 0;
      loadedChunks = Math.min(totalChunks, primaryLoaded + (expandedChunks?.size ?? 0));
    }
  }

  const chunkPart =
    isPartialChunkResponse && totalChunks > 0
      ? ` · 已展开 ${loadedChunks}/${totalChunks} 分片`
      : hasSplitHunkChunk && totalChunks > 1
        ? ` · ${totalChunks} 分片`
        : hunkCount > 0
          ? ` · ${hunkCount} 区块`
          : '';
  const metricsText = `${totalLines} 行 · ${formatByteSize(totalBytes)}${chunkPart}`;
  const protectionHint =
    nextUnloadedSlice !== null
      ? '大文件差异已默认折叠保护；展开后仍保持按分片增量加载，不一次性渲染全部内容。'
      : '大文件差异已默认折叠以保持滚动流畅，点击“展开查看差异”按需渲染。';

  return {
    isLarge: true,
    mode: 'folded_preview',
    diffKey,
    totalLines,
    totalBytes,
    maxLineChars,
    hunkCount,
    totalChunks,
    loadedChunks,
    nextUnloadedSlice,
    reasons,
    metricsText,
    protectionHint,
  };
}
