// Split Diff 左右共用对齐行模型（12A.3）：
// - 基于 buildUnifiedDiffRows 的输出生成左右两列严格共享的等高对齐虚拟行；
// - 连续删除行与新增行按顺序两两配对，纯增/纯删及左右行数不等区段在较短一侧补空占位单元格；
// - 占位单元格在类型层面明确禁止任何操作能力（无行号、不可选、不可暂存/丢弃）；
// - 保留 Hunk 跨列头、分片展开行、旧/新行号及 NoNewline 语义，并提供与 Unified 视图双向滚动锚点映射。

import {
  DEFAULT_DIFF_THRESHOLDS,
  type CommandError,
  type DiffChunkSlice,
  type DiffLine,
  type DiffResponse,
} from '$lib/ipc';
import {
  DEFAULT_DIFF_ROW_HEIGHT,
  type BuildUnifiedDiffRowsOptions,
  type DiffScrollAnchor,
  type UnifiedDiffChunkExpandRow,
  type UnifiedDiffCodeLineRow,
  type UnifiedDiffRow,
} from './unifiedDiffFormat';
import { measureMonospaceDisplayColumns } from './splitHorizontalMetrics';
import { buildUnifiedDiffRows } from './unifiedDiffRows';

/** Split 视图单侧真实代码单元格（含原始 DiffLine 与行号信息） */
export interface AlignedCodeCell {
  readonly kind: 'code';
  /** 非占位单元格标识 */
  readonly isPlaceholder: false;
  /** 仅真实行具备行级可读/可操作身份（占位行恒为 false） */
  readonly interactive: true;
  /** 与 UnifiedDiff / Shiki 高亮表共用的行唯一键 */
  readonly lineKey: string;
  /** 对应 UnifiedDiffRow 数组中的索引 */
  readonly unifiedRowIndex: number;
  /** 所属 Hunk 标识 */
  readonly hunkId: string;
  /** 所属 Hunk 序号 */
  readonly hunkIndex: number;
  /** 所属分片序号 */
  readonly chunkIndex: number;
  /** 分片内行偏移 */
  readonly lineIndexInChunk: number;
  /** 当前侧展示行号（左侧取 oldLineNumber，右侧取 newLineNumber；NoNewline 通常为 null） */
  readonly lineNumber: number | null;
  /** 是否为超过 128 KiB 超长单行拆出的非首片续片 */
  readonly isContinuation: boolean;
  /** 原始 DiffLine 对象 */
  readonly line: DiffLine;
}

/** Split 视图单侧空占位单元格（仅作对齐补齐，严禁挂载行号、选区或任何写操作） */
export interface AlignedPlaceholderCell {
  readonly kind: 'placeholder';
  /** 类型级空占位标识 */
  readonly isPlaceholder: true;
  /** 类型级禁用操作标识：不可选、不可暂存/丢弃、无操作按钮 */
  readonly interactive: false;
  /** 占位行恒无行号 */
  readonly lineNumber: null;
  /** 占位行恒无行键 */
  readonly lineKey: null;
  /** 占位行恒无原始 DiffLine */
  readonly line: null;
}

/** Split 视图单侧单元格联合类型 */
export type AlignedDiffCell = AlignedCodeCell | AlignedPlaceholderCell;

/** Split 视图跨列 Hunk 头部行 */
export interface AlignedHunkHeaderRow {
  readonly key: string;
  readonly kind: 'hunk_header';
  readonly unifiedRowIndex: number;
  readonly hunkId: string;
  readonly hunkIndex: number;
  readonly title: string;
  readonly lineCount: number;
  readonly byteSize: number;
  readonly totalChunks: number;
  readonly loadedChunks: number;
  readonly firstUnloadedSlice: DiffChunkSlice | null;
  readonly isExpanding: boolean;
  readonly error: CommandError | null;
}

/** Split 视图跨列分片按需展开行 */
export interface AlignedChunkExpandRow {
  readonly key: string;
  readonly kind: 'chunk_expand';
  readonly unifiedRowIndex: number;
  readonly slice: DiffChunkSlice;
  readonly hunkId: string;
  readonly hunkIndex: number;
  readonly chunkIndex: number;
  readonly totalChunks: number;
  readonly offsetLines: number;
  readonly lineCount: number;
  readonly byteSize: number;
  readonly isExpanding: boolean;
  readonly error: CommandError | null;
}

/** Split 对齐配对行语义分类 */
export type AlignedPairKind = 'context' | 'modified' | 'deletion' | 'addition' | 'no_newline';

/** Split 视图左右对齐代码配对行 */
export interface AlignedSplitPairRow {
  readonly key: string;
  readonly kind: 'pair';
  readonly pairKind: AlignedPairKind;
  readonly hunkId: string;
  readonly hunkIndex: number;
  /** 锚点回溯主 Unified 行索引（左侧有真实行时优先左侧，否则取右侧） */
  readonly primaryUnifiedRowIndex: number;
  /** 构成该对齐行的全部原始 Unified 行索引 */
  readonly unifiedRowIndices: readonly number[];
  readonly left: AlignedDiffCell;
  readonly right: AlignedDiffCell;
}

/** Split 视图全部虚拟行联合类型 */
export type AlignedDiffRow =
  | AlignedHunkHeaderRow
  | AlignedChunkExpandRow
  | AlignedSplitPairRow;

/** 左右两列行宽统计信息（用于长行横向滚动条范围计算） */
export interface AlignedColumnMetrics {
  /** 左列最长单行字符数（UTF-16 长度，兼容既有指标） */
  readonly maxLeftChars: number;
  /** 右列最长单行字符数（UTF-16 长度，兼容既有指标） */
  readonly maxRightChars: number;
  /** 左列最长单行等宽显示列宽（计入 CJK/全角双宽与 Tab 制表位展开） */
  readonly maxLeftDisplayColumns: number;
  /** 右列最长单行等宽显示列宽（计入 CJK/全角双宽与 Tab 制表位展开） */
  readonly maxRightDisplayColumns: number;
  /** 占位单元格总数（用于诊断与测试校验） */
  readonly placeholderCount: number;
}

interface IndexedCodeLine {
  readonly row: UnifiedDiffCodeLineRow;
  readonly unifiedRowIndex: number;
}

/** 由 1 个或多个连续超长行续片归并构成的单个逻辑行 */
interface IndexedLogicalLine {
  readonly segments: IndexedCodeLine[];
  /** 首片段是否紧跟未展开的 128 KiB 满载分片且本身属于续片尾片/中间片 */
  readonly startsAsContinuation: boolean;
}

/** `buildAlignedDiffRows` 可选配置 */
export interface BuildAlignedDiffRowsOptions {
  /**
   * 指示当前 Diff 是否可能存在超过单分片字节上限（128 KiB）并被拆分的超长单行。
   * 默认为 `true`，确保直接传入 `UnifiedDiffRow[]` 时仍能按前置未展开分片的字节边界识别续片。
   */
  readonly mayHaveSplitLongLines?: boolean;
}

/** 后端 UTF-8 安全切分单行时，非尾片距离 128 KiB 上限的最大回退字节数（4 字节标量最多回退 3 字节） */
const MAX_UTF8_SPLIT_BACKOFF_BYTES = 3;

/** 按 UTF-8 字节边界判断前置分片字节数与当前行相加是否严格超过单分片字节上限（最多扫描前 4 个字节即可提前退出） */
function exceedsChunkByteLimitWithPrev(prevBytes: number, text: string): boolean {
  const maxBytes = DEFAULT_DIFF_THRESHOLDS.diffChunkMaxBytes;
  if (prevBytes > maxBytes) {
    return true;
  }
  const remainingBudget = maxBytes - prevBytes;
  let acc = 0;
  for (let i = 0; i < text.length; i += 1) {
    const code = text.charCodeAt(i);
    if (code <= 0x7f) {
      acc += 1;
    } else if (code <= 0x7ff) {
      acc += 2;
    } else if (code >= 0xd800 && code <= 0xdbff && i + 1 < text.length) {
      const next = text.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        acc += 4;
        i += 1;
      } else {
        acc += 3;
      }
    } else {
      acc += 3;
    }
    if (acc > remainingBudget) {
      return true;
    }
  }
  return false;
}

/** 共享的不可变空占位单元格常量 */
const PLACEHOLDER_CELL: AlignedPlaceholderCell = Object.freeze({
  kind: 'placeholder',
  isPlaceholder: true,
  interactive: false,
  lineNumber: null,
  lineKey: null,
  line: null,
});

/** 返回不可变空占位单元格 */
export function createPlaceholderCell(): AlignedPlaceholderCell {
  return PLACEHOLDER_CELL;
}

/** 类型守卫：判断单元格是否为空占位行 */
export function isPlaceholderCell(cell: AlignedDiffCell): cell is AlignedPlaceholderCell {
  return cell.kind === 'placeholder' && cell.isPlaceholder;
}

/** 类型守卫：判断单元格是否为真实代码行 */
export function isCodeCell(cell: AlignedDiffCell): cell is AlignedCodeCell {
  return cell.kind === 'code' && !cell.isPlaceholder;
}

/** 判断单元格是否允许承载操作能力（占位行永远返回 false） */
export function canOperateAlignedCell(cell: AlignedDiffCell): boolean {
  return cell.kind === 'code' && cell.interactive;
}

function createCodeCell(
  entry: IndexedCodeLine,
  side: 'left' | 'right',
  isContinuation: boolean = false,
): AlignedCodeCell {
  const { row, unifiedRowIndex } = entry;
  return {
    kind: 'code',
    isPlaceholder: false,
    interactive: true,
    lineKey: row.lineKey,
    unifiedRowIndex,
    hunkId: row.hunkId,
    hunkIndex: row.hunkIndex,
    chunkIndex: row.chunkIndex,
    lineIndexInChunk: row.lineIndexInChunk,
    lineNumber: side === 'left' ? row.line.oldLineNumber : row.line.newLineNumber,
    isContinuation,
    line: row.line,
  };
}

/**
 * 判断两条连续代码行是否属于后端 `expand_hunk_lines_utf8_safe` 拆出的同一超长逻辑行续片：
 * - 共享连续相同的 `(kind, hunkId, oldLineNumber, newLineNumber)`，允许跨分片边界（不限定 chunkIndex）；
 * - 排除 `NoNewline` 及双侧行号均为 null 的元数据行，避免误归并。
 */
function isSameLogicalLineContinuation(
  prev: UnifiedDiffCodeLineRow,
  next: UnifiedDiffCodeLineRow,
): boolean {
  if (prev.line.kind === 'NoNewline' || next.line.kind === 'NoNewline') {
    return false;
  }
  if (prev.line.oldLineNumber === null && prev.line.newLineNumber === null) {
    return false;
  }
  return (
    prev.line.kind === next.line.kind &&
    prev.hunkId === next.hunkId &&
    prev.line.oldLineNumber === next.line.oldLineNumber &&
    prev.line.newLineNumber === next.line.newLineNumber
  );
}

function appendToLogicalLines(
  bucket: IndexedLogicalLine[],
  entry: IndexedCodeLine,
  startsAsContinuation: boolean = false,
): void {
  const lastLogical = bucket[bucket.length - 1];
  const lastSegment = lastLogical?.segments[lastLogical.segments.length - 1];
  if (
    lastLogical !== undefined &&
    lastSegment !== undefined &&
    isSameLogicalLineContinuation(lastSegment.row, entry.row)
  ) {
    lastLogical.segments.push(entry);
    return;
  }
  bucket.push({ segments: [entry], startsAsContinuation });
}

/**
 * 将 Unified 虚拟行模型转换为 Split 左右共用对齐行模型：
 * - Hunk 头与分片展开行跨两列原样保留；
 * - Context 行在左右两侧同时呈现并各自保留旧/新行号及超长续片标记；
 * - 连续 Deletion 与 Addition 先按 `(kind, hunkId, oldLineNumber, newLineNumber)` 归并为逻辑行再两两配对，
 *   单个逻辑行内的超长续片在较短一侧补空占位，保留续片原 lineKey 与 Unified 索引，不导致后续修改行错配；
 * - 当修改区段前置分片尚未完整展开（存在未加载 `chunk_expand` 空洞且中间未出现 Context 分隔）时，
 *   先保持单侧展示（左删右占位、左占位右增），待前置分片加载完成后再建立确定左右配对；
 * - 紧随满载 128 KiB 未展开分片的首行按后端 `diff_lines.rs` 分片边界识别为续片，不误判为新逻辑行起点；
 * - NoNewline 标记严格区分仅旧侧、仅新侧与双侧共有，且不打断相邻 Deletion/Addition 配对。
 */
export function buildAlignedDiffRows(
  unifiedRows: readonly UnifiedDiffRow[],
  options: BuildAlignedDiffRowsOptions = {},
): AlignedDiffRow[] {
  const mayHaveSplitLongLines = options.mayHaveSplitLongLines ?? true;
  const minSplitChunkBytes =
    DEFAULT_DIFF_THRESHOLDS.diffChunkMaxBytes - MAX_UTF8_SPLIT_BACKOFF_BYTES;
  const aligned: AlignedDiffRow[] = [];
  let deletions: IndexedLogicalLine[] = [];
  let additions: IndexedLogicalLine[] = [];
  let pendingLeftNoNewline: IndexedCodeLine | null = null;
  let pendingRightNoNewline: IndexedCodeLine | null = null;
  let currentChangeHunkId: string | null = null;
  let blockHasUnloadedPrefix = false;
  let lastContextRow: UnifiedDiffCodeLineRow | null = null;
  let activeHunkId: string | null = null;
  let hasUnloadedChunkInCurrentBlock = false;
  let lastUnloadedChunkRow: UnifiedDiffChunkExpandRow | null = null;
  let unloadedGapLineCount = 0;
  let lastLoadedOldLineNumber: number | null = null;
  let lastLoadedNewLineNumber: number | null = null;
  let pairSeq = 0;

  const resetHunkGapTracking = (nextHunkId: string | null): void => {
    activeHunkId = nextHunkId;
    hasUnloadedChunkInCurrentBlock = false;
    lastUnloadedChunkRow = null;
    unloadedGapLineCount = 0;
    lastLoadedOldLineNumber = null;
    lastLoadedNewLineNumber = null;
  };

  /**
   * 依据 `diff_lines.rs` 的 `expand_hunk_lines_utf8_safe` 与 `slice_hunk_into_chunks` 规则，
   * 判定紧跟未展开分片后的首条代码行是否为超长单行的续片（非首片）：
   * 1. 必须位于紧邻分片（`prev.chunkIndex + 1 === row.chunkIndex`）的首行（`lineIndexInChunk === 0`）；
   * 2. 前置未展开分片字节数必须达到 128 KiB UTF-8 回退下界且与当前行相加严格超过 128 KiB；
   * 3. 若空洞前存在同 Hunk 已加载行，结合空洞总行数上界排除不可能共享同一行号的新逻辑行。
   */
  const inferContinuationAfterUnloadedChunk = (row: UnifiedDiffCodeLineRow): boolean => {
    if (!mayHaveSplitLongLines || lastUnloadedChunkRow === null) {
      return false;
    }
    if (row.line.kind === 'NoNewline') {
      return false;
    }
    if (row.line.oldLineNumber === null && row.line.newLineNumber === null) {
      return false;
    }
    if (
      lastUnloadedChunkRow.hunkId !== row.hunkId ||
      lastUnloadedChunkRow.chunkIndex + 1 !== row.chunkIndex ||
      row.lineIndexInChunk !== 0
    ) {
      return false;
    }
    if (
      lastUnloadedChunkRow.byteSize < minSplitChunkBytes ||
      !exceedsChunkByteLimitWithPrev(lastUnloadedChunkRow.byteSize, row.line.content)
    ) {
      return false;
    }
    if (
      lastLoadedOldLineNumber !== null &&
      row.line.oldLineNumber !== null &&
      row.line.oldLineNumber > lastLoadedOldLineNumber + unloadedGapLineCount
    ) {
      return false;
    }
    if (
      lastLoadedNewLineNumber !== null &&
      row.line.newLineNumber !== null &&
      row.line.newLineNumber > lastLoadedNewLineNumber + unloadedGapLineCount
    ) {
      return false;
    }
    return true;
  };

  const pushPairRow = (params: {
    pairKind: AlignedPairKind;
    hunkId: string;
    hunkIndex: number;
    left: AlignedDiffCell;
    right: AlignedDiffCell;
    unifiedRowIndices: readonly number[];
  }): void => {
    const seq = pairSeq;
    pairSeq += 1;
    const leftKey = params.left.kind === 'code' ? params.left.lineKey : '_';
    const rightKey = params.right.kind === 'code' ? params.right.lineKey : '_';
    const primaryUnifiedRowIndex =
      params.left.kind === 'code'
        ? params.left.unifiedRowIndex
        : params.right.kind === 'code'
          ? params.right.unifiedRowIndex
          : (params.unifiedRowIndices[0] ?? 0);

    aligned.push({
      key: `aligned-pair:${params.hunkIndex}:${seq}:${leftKey}|${rightKey}`,
      kind: 'pair',
      pairKind: params.pairKind,
      hunkId: params.hunkId,
      hunkIndex: params.hunkIndex,
      primaryUnifiedRowIndex,
      unifiedRowIndices: params.unifiedRowIndices,
      left: params.left,
      right: params.right,
    });
  };

  const flushChangeBlock = (): void => {
    if (blockHasUnloadedPrefix) {
      // 前置修改分片尚未完整展开：无法确定缺失逻辑行数量，严格保持单侧展示避免左右错配
      for (const logical of deletions) {
        for (let s = 0; s < logical.segments.length; s += 1) {
          const delEntry = logical.segments[s];
          const isCont = logical.startsAsContinuation || s > 0;
          pushPairRow({
            pairKind: 'deletion',
            hunkId: delEntry.row.hunkId,
            hunkIndex: delEntry.row.hunkIndex,
            left: createCodeCell(delEntry, 'left', isCont),
            right: createPlaceholderCell(),
            unifiedRowIndices: [delEntry.unifiedRowIndex],
          });
        }
      }
      if (pendingLeftNoNewline !== null) {
        pushPairRow({
          pairKind: 'no_newline',
          hunkId: pendingLeftNoNewline.row.hunkId,
          hunkIndex: pendingLeftNoNewline.row.hunkIndex,
          left: createCodeCell(pendingLeftNoNewline, 'left'),
          right: createPlaceholderCell(),
          unifiedRowIndices: [pendingLeftNoNewline.unifiedRowIndex],
        });
      }
      for (const logical of additions) {
        for (let s = 0; s < logical.segments.length; s += 1) {
          const addEntry = logical.segments[s];
          const isCont = logical.startsAsContinuation || s > 0;
          pushPairRow({
            pairKind: 'addition',
            hunkId: addEntry.row.hunkId,
            hunkIndex: addEntry.row.hunkIndex,
            left: createPlaceholderCell(),
            right: createCodeCell(addEntry, 'right', isCont),
            unifiedRowIndices: [addEntry.unifiedRowIndex],
          });
        }
      }
      if (pendingRightNoNewline !== null) {
        pushPairRow({
          pairKind: 'no_newline',
          hunkId: pendingRightNoNewline.row.hunkId,
          hunkIndex: pendingRightNoNewline.row.hunkIndex,
          left: createPlaceholderCell(),
          right: createCodeCell(pendingRightNoNewline, 'right'),
          unifiedRowIndices: [pendingRightNoNewline.unifiedRowIndex],
        });
      }
    } else {
      const maxLogicalLen = Math.max(deletions.length, additions.length);
      for (let k = 0; k < maxLogicalLen; k += 1) {
        const delLogical = deletions[k];
        const addLogical = additions[k];
        const delSegments = delLogical?.segments ?? [];
        const addSegments = addLogical?.segments ?? [];
        const maxSegLen = Math.max(delSegments.length, addSegments.length);

        for (let s = 0; s < maxSegLen; s += 1) {
          const delEntry = delSegments[s];
          const addEntry = addSegments[s];
          const delIsCont = (delLogical?.startsAsContinuation ?? false) || s > 0;
          const addIsCont = (addLogical?.startsAsContinuation ?? false) || s > 0;

          if (delEntry && addEntry) {
            pushPairRow({
              pairKind: 'modified',
              hunkId: delEntry.row.hunkId,
              hunkIndex: delEntry.row.hunkIndex,
              left: createCodeCell(delEntry, 'left', delIsCont),
              right: createCodeCell(addEntry, 'right', addIsCont),
              unifiedRowIndices: [delEntry.unifiedRowIndex, addEntry.unifiedRowIndex],
            });
          } else if (delEntry) {
            pushPairRow({
              pairKind: 'deletion',
              hunkId: delEntry.row.hunkId,
              hunkIndex: delEntry.row.hunkIndex,
              left: createCodeCell(delEntry, 'left', delIsCont),
              right: createPlaceholderCell(),
              unifiedRowIndices: [delEntry.unifiedRowIndex],
            });
          } else if (addEntry) {
            pushPairRow({
              pairKind: 'addition',
              hunkId: addEntry.row.hunkId,
              hunkIndex: addEntry.row.hunkIndex,
              left: createPlaceholderCell(),
              right: createCodeCell(addEntry, 'right', addIsCont),
              unifiedRowIndices: [addEntry.unifiedRowIndex],
            });
          }
        }
      }

      if (pendingLeftNoNewline !== null || pendingRightNoNewline !== null) {
        const leftEntry = pendingLeftNoNewline;
        const rightEntry = pendingRightNoNewline;
        const refEntry = leftEntry ?? rightEntry;
        if (refEntry !== null) {
          const indices: number[] = [];
          if (leftEntry !== null) {
            indices.push(leftEntry.unifiedRowIndex);
          }
          if (rightEntry !== null && rightEntry.unifiedRowIndex !== leftEntry?.unifiedRowIndex) {
            indices.push(rightEntry.unifiedRowIndex);
          }
          pushPairRow({
            pairKind: 'no_newline',
            hunkId: refEntry.row.hunkId,
            hunkIndex: refEntry.row.hunkIndex,
            left: leftEntry !== null ? createCodeCell(leftEntry, 'left') : createPlaceholderCell(),
            right: rightEntry !== null ? createCodeCell(rightEntry, 'right') : createPlaceholderCell(),
            unifiedRowIndices: indices,
          });
        }
      }
    }

    deletions = [];
    additions = [];
    pendingLeftNoNewline = null;
    pendingRightNoNewline = null;
    currentChangeHunkId = null;
    blockHasUnloadedPrefix = false;
  };

  for (let idx = 0; idx < unifiedRows.length; idx += 1) {
    const row = unifiedRows[idx];

    if (row.kind === 'hunk_header') {
      flushChangeBlock();
      lastContextRow = null;
      resetHunkGapTracking(row.hunkId);
      aligned.push({
        key: row.key,
        kind: 'hunk_header',
        unifiedRowIndex: idx,
        hunkId: row.hunkId,
        hunkIndex: row.hunkIndex,
        title: row.title,
        lineCount: row.lineCount,
        byteSize: row.byteSize,
        totalChunks: row.totalChunks,
        loadedChunks: row.loadedChunks,
        firstUnloadedSlice: row.firstUnloadedSlice,
        isExpanding: row.isExpanding,
        error: row.error,
      });
      continue;
    }

    if (row.kind === 'chunk_expand') {
      flushChangeBlock();
      lastContextRow = null;
      if (activeHunkId !== row.hunkId) {
        resetHunkGapTracking(row.hunkId);
      }
      hasUnloadedChunkInCurrentBlock = true;
      lastUnloadedChunkRow = row;
      unloadedGapLineCount += Math.max(0, row.lineCount);
      aligned.push({
        key: row.key,
        kind: 'chunk_expand',
        unifiedRowIndex: idx,
        slice: row.slice,
        hunkId: row.hunkId,
        hunkIndex: row.hunkIndex,
        chunkIndex: row.chunkIndex,
        totalChunks: row.totalChunks,
        offsetLines: row.offsetLines,
        lineCount: row.lineCount,
        byteSize: row.byteSize,
        isExpanding: row.isExpanding,
        error: row.error,
      });
      continue;
    }

    // 跨 Hunk 边界时先刷出旧块并重置未展开分片状态，防止不同 Hunk 的删/增或续片误配对
    if (activeHunkId !== null && activeHunkId !== row.hunkId) {
      flushChangeBlock();
      lastContextRow = null;
      resetHunkGapTracking(row.hunkId);
    } else if (activeHunkId === null) {
      activeHunkId = row.hunkId;
    } else if (currentChangeHunkId !== null && currentChangeHunkId !== row.hunkId) {
      flushChangeBlock();
    }

    const isLeadingContinuationAfterGap = inferContinuationAfterUnloadedChunk(row);
    lastUnloadedChunkRow = null;
    unloadedGapLineCount = 0;

    const indexed: IndexedCodeLine = { row, unifiedRowIndex: idx };

    switch (row.line.kind) {
      case 'Context': {
        flushChangeBlock();
        const isContextContinuation =
          (lastContextRow !== null && isSameLogicalLineContinuation(lastContextRow, row)) ||
          isLeadingContinuationAfterGap;
        pushPairRow({
          pairKind: 'context',
          hunkId: row.hunkId,
          hunkIndex: row.hunkIndex,
          left: createCodeCell(indexed, 'left', isContextContinuation),
          right: createCodeCell(indexed, 'right', isContextContinuation),
          unifiedRowIndices: [idx],
        });
        lastContextRow = row;
        // Context 行必然终结其前置任何不完整修改块，后续新修改区段起点确定
        hasUnloadedChunkInCurrentBlock = false;
        break;
      }

      case 'Deletion': {
        lastContextRow = null;
        // 若前一段已收集新增行或右无换行标记，先结束上一段再开新删除块（新块起点完整确定）
        if (additions.length > 0 || pendingRightNoNewline !== null) {
          flushChangeBlock();
          hasUnloadedChunkInCurrentBlock = false;
        }
        if (deletions.length === 0 && additions.length === 0 && pendingLeftNoNewline === null) {
          blockHasUnloadedPrefix = hasUnloadedChunkInCurrentBlock;
        }
        currentChangeHunkId = row.hunkId;
        appendToLogicalLines(deletions, indexed, isLeadingContinuationAfterGap);
        break;
      }

      case 'Addition': {
        lastContextRow = null;
        if (deletions.length === 0 && additions.length === 0 && pendingLeftNoNewline === null) {
          blockHasUnloadedPrefix = hasUnloadedChunkInCurrentBlock;
        }
        currentChangeHunkId = row.hunkId;
        appendToLogicalLines(additions, indexed, isLeadingContinuationAfterGap);
        break;
      }

      case 'NoNewline': {
        lastContextRow = null;
        if (additions.length > 0) {
          // 紧跟新增行：标记为右侧无末尾换行
          currentChangeHunkId = row.hunkId;
          pendingRightNoNewline = indexed;
        } else if (deletions.length > 0) {
          // 紧跟删除行且尚未进入新增行：暂存为左侧无末尾换行，不打断随后 Addition 配对
          currentChangeHunkId = row.hunkId;
          pendingLeftNoNewline = indexed;
        } else {
          // 紧跟 Context 或独立出现：根据行号语义决定单侧或双侧呈现
          const onlyOld = row.line.oldLineNumber !== null && row.line.newLineNumber === null;
          const onlyNew = row.line.newLineNumber !== null && row.line.oldLineNumber === null;
          pushPairRow({
            pairKind: 'no_newline',
            hunkId: row.hunkId,
            hunkIndex: row.hunkIndex,
            left: onlyNew ? createPlaceholderCell() : createCodeCell(indexed, 'left'),
            right: onlyOld ? createPlaceholderCell() : createCodeCell(indexed, 'right'),
            unifiedRowIndices: [idx],
          });
        }
        break;
      }
    }

    if (row.line.oldLineNumber !== null) {
      lastLoadedOldLineNumber = row.line.oldLineNumber;
    }
    if (row.line.newLineNumber !== null) {
      lastLoadedNewLineNumber = row.line.newLineNumber;
    }
  }

  flushChangeBlock();
  return aligned;
}

/** 直接从 DiffResponse 与已展开分片表构造 Split 左右对齐行模型 */
export function buildAlignedDiffRowsFromDiff(
  diff: DiffResponse,
  options: BuildUnifiedDiffRowsOptions = {},
): AlignedDiffRow[] {
  // 即使全部为 4 字节 UTF-8 标量，单行也至少需超过 diffChunkMaxBytes / 4 个标量才可能触发后端 128 KiB 续片拆分
  const minCharsForSplitLine = Math.floor(DEFAULT_DIFF_THRESHOLDS.diffChunkMaxBytes / 4);
  const mayHaveSplitLongLines =
    diff.maxLineChars <= 0 || diff.maxLineChars > minCharsForSplitLine;
  return buildAlignedDiffRows(buildUnifiedDiffRows(diff, options), {
    mayHaveSplitLongLines,
  });
}

/** 统计对齐行左右两列的最长行字符数、实际等宽显示列宽及占位单元格总数 */
export function computeAlignedColumnMetrics(
  rows: readonly AlignedDiffRow[],
): AlignedColumnMetrics {
  let maxLeftChars = 0;
  let maxRightChars = 0;
  let maxLeftDisplayColumns = 0;
  let maxRightDisplayColumns = 0;
  let placeholderCount = 0;

  for (const row of rows) {
    if (row.kind !== 'pair') {
      continue;
    }
    if (row.left.kind === 'code') {
      const len = row.left.line.content.length;
      if (len > maxLeftChars) {
        maxLeftChars = len;
      }
      const cols = measureMonospaceDisplayColumns(row.left.line.content);
      if (cols > maxLeftDisplayColumns) {
        maxLeftDisplayColumns = cols;
      }
    } else {
      placeholderCount += 1;
    }
    if (row.right.kind === 'code') {
      const len = row.right.line.content.length;
      if (len > maxRightChars) {
        maxRightChars = len;
      }
      const cols = measureMonospaceDisplayColumns(row.right.line.content);
      if (cols > maxRightDisplayColumns) {
        maxRightDisplayColumns = cols;
      }
    } else {
      placeholderCount += 1;
    }
  }

  return {
    maxLeftChars,
    maxRightChars,
    maxLeftDisplayColumns,
    maxRightDisplayColumns,
    placeholderCount,
  };
}

/** 根据当前 Split 滚动偏移提取视口顶部对应的逻辑行锚点（用于切回 Unified 精准保留位置） */
export function captureAlignedScrollAnchor(
  rows: readonly AlignedDiffRow[],
  scrollTop: number,
  rowHeight: number = DEFAULT_DIFF_ROW_HEIGHT,
): DiffScrollAnchor | null {
  if (rows.length === 0) {
    return null;
  }
  const safeRowHeight =
    Number.isFinite(rowHeight) && rowHeight > 0 ? rowHeight : DEFAULT_DIFF_ROW_HEIGHT;
  const safeScrollTop = Number.isFinite(scrollTop) && scrollTop > 0 ? scrollTop : 0;
  const rawIndex = Math.floor(safeScrollTop / safeRowHeight);
  const clampedIndex = Math.min(rows.length - 1, Math.max(0, rawIndex));
  const offsetWithinRow = Math.min(
    Math.max(0, safeScrollTop - clampedIndex * safeRowHeight),
    Math.max(0, safeRowHeight - 1),
  );
  const row = rows[clampedIndex];

  if (row.kind === 'hunk_header') {
    return {
      kind: 'hunk_header',
      hunkId: row.hunkId,
      hunkIndex: row.hunkIndex,
      unifiedRowIndex: row.unifiedRowIndex,
      offsetWithinRow,
    };
  }
  if (row.kind === 'chunk_expand') {
    return {
      kind: 'chunk_expand',
      hunkId: row.hunkId,
      hunkIndex: row.hunkIndex,
      chunkIndex: row.chunkIndex,
      unifiedRowIndex: row.unifiedRowIndex,
      offsetWithinRow,
    };
  }

  // 配对行优先选取左侧真实代码行作为锚点，左侧为占位行时取右侧真实代码行
  const representative =
    row.left.kind === 'code'
      ? row.left
      : row.right.kind === 'code'
        ? row.right
        : null;

  if (representative === null) {
    return {
      kind: 'code_line',
      hunkId: row.hunkId,
      hunkIndex: row.hunkIndex,
      unifiedRowIndex: row.primaryUnifiedRowIndex,
      offsetWithinRow,
    };
  }

  return {
    kind: 'code_line',
    hunkId: representative.hunkId,
    hunkIndex: representative.hunkIndex,
    lineKey: representative.lineKey,
    oldLineNumber: representative.line.oldLineNumber,
    newLineNumber: representative.line.newLineNumber,
    unifiedRowIndex: representative.unifiedRowIndex,
    offsetWithinRow,
  };
}

/** 根据逻辑滚动锚点在 Split 对齐行列表中定位目标行索引 */
export function resolveAlignedRowIndexForAnchor(
  rows: readonly AlignedDiffRow[],
  anchor: DiffScrollAnchor | null | undefined,
): number | null {
  if (!anchor || rows.length === 0) {
    return null;
  }

  if (anchor.kind === 'code_line' && anchor.lineKey) {
    const byLineKey = rows.findIndex(
      (row) =>
        row.kind === 'pair' &&
        ((row.left.kind === 'code' && row.left.lineKey === anchor.lineKey) ||
          (row.right.kind === 'code' && row.right.lineKey === anchor.lineKey)),
    );
    if (byLineKey >= 0) {
      return byLineKey;
    }
  } else if (anchor.kind === 'chunk_expand') {
    const byChunk = rows.findIndex(
      (row) =>
        row.kind === 'chunk_expand' &&
        row.hunkIndex === anchor.hunkIndex &&
        row.chunkIndex === anchor.chunkIndex,
    );
    if (byChunk >= 0) {
      return byChunk;
    }
  } else if (anchor.kind === 'hunk_header') {
    const byHunk = rows.findIndex(
      (row) => row.kind === 'hunk_header' && row.hunkId === anchor.hunkId,
    );
    if (byHunk >= 0) {
      return byHunk;
    }
  }

  // 行键未命中时，优先按包含该 unifiedRowIndex 的行精确匹配
  if (Number.isFinite(anchor.unifiedRowIndex)) {
    const targetUnifiedIdx = Math.floor(anchor.unifiedRowIndex);
    const byUnifiedExact = rows.findIndex((row) =>
      row.kind === 'pair'
        ? row.unifiedRowIndices.includes(targetUnifiedIdx)
        : row.unifiedRowIndex === targetUnifiedIdx,
    );
    if (byUnifiedExact >= 0) {
      return byUnifiedExact;
    }

    // 退化为最近的前导或后继对齐行
    let bestIndex = 0;
    let bestDistance = Number.POSITIVE_INFINITY;
    for (let i = 0; i < rows.length; i += 1) {
      const row = rows[i];
      const refIdx = row.kind === 'pair' ? row.primaryUnifiedRowIndex : row.unifiedRowIndex;
      const dist = Math.abs(refIdx - targetUnifiedIdx);
      if (dist < bestDistance) {
        bestDistance = dist;
        bestIndex = i;
      }
    }
    return bestIndex;
  }

  return 0;
}

/** 将逻辑滚动锚点还原为 Split 视图中的精确像素滚动偏移 */
export function resolveAlignedScrollTopForAnchor(
  rows: readonly AlignedDiffRow[],
  anchor: DiffScrollAnchor | null | undefined,
  rowHeight: number = DEFAULT_DIFF_ROW_HEIGHT,
): number | null {
  const matchedIndex = resolveAlignedRowIndexForAnchor(rows, anchor);
  if (matchedIndex === null || !anchor) {
    return null;
  }
  const safeRowHeight =
    Number.isFinite(rowHeight) && rowHeight > 0 ? rowHeight : DEFAULT_DIFF_ROW_HEIGHT;
  const safeOffset =
    Number.isFinite(anchor.offsetWithinRow) && anchor.offsetWithinRow > 0
      ? Math.min(anchor.offsetWithinRow, Math.max(0, safeRowHeight - 1))
      : 0;
  return matchedIndex * safeRowHeight + safeOffset;
}
