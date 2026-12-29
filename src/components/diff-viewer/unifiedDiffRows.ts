import type { CommandError, DiffChunkSlice, DiffLine, DiffResponse } from '$lib/ipc';
import {
  DEFAULT_DIFF_ROW_HEIGHT,
  DEFAULT_DIFF_VIEWPORT_HEIGHT,
  DEFAULT_DIFF_OVERSCAN,
  makeChunkKey,
  makeDiffLineKey,
  formatHunkRangeHeader,
} from './unifiedDiffFormat';
import type {
  UnifiedDiffRow,
  BuildUnifiedDiffRowsOptions,
  VirtualWindowOptions,
  VirtualWindowItem,
  VirtualWindowSlice,
  DiffScrollAnchor,
} from './unifiedDiffFormat';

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

/** 将 DiffResponse 与已按需展开的分片表展平为等高虚拟行列表 */
export function buildUnifiedDiffRows(
  diff: DiffResponse,
  options: BuildUnifiedDiffRowsOptions = {},
): UnifiedDiffRow[] {
  const expandedChunks = options.expandedChunks;
  const expandingChunkKeys = options.expandingChunkKeys;
  const chunkErrors = options.chunkErrors;
  const rows: UnifiedDiffRow[] = [];

  // 1. 摘要模式：按 Hunk 分组 chunks，已展开分片直接渲染代码行，未展开分片渲染点击展开行
  if (diff.summaryOnly) {
    if (diff.chunks.length === 0) {
      return rows;
    }

    const groupedByHunk = new Map<number, DiffChunkSlice[]>();
    for (const slice of diff.chunks) {
      const list = groupedByHunk.get(slice.hunkIndex);
      if (list) {
        list.push(slice);
      } else {
        groupedByHunk.set(slice.hunkIndex, [slice]);
      }
    }

    const sortedHunkIndices = [...groupedByHunk.keys()].sort((a, b) => a - b);
    for (const hunkIndex of sortedHunkIndices) {
      const slices = [...(groupedByHunk.get(hunkIndex) ?? [])].sort(
        (a, b) => a.chunkIndex - b.chunkIndex,
      );
      if (slices.length === 0) {
        continue;
      }
      const firstSlice = slices[0];
      const totalLines = slices.reduce((acc, item) => acc + item.lineCount, 0);
      const totalBytes = slices.reduce((acc, item) => acc + item.byteSize, 0);

      let loadedChunks = 0;
      let firstUnloadedSlice: DiffChunkSlice | null = null;
      let firstHunkExpanding = false;
      let firstHunkError: CommandError | null = null;
      const allLoadedLines: DiffLine[] = [];

      for (const slice of slices) {
        const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
        const loaded = expandedChunks?.get(chunkKey);
        if (loaded !== undefined) {
          loadedChunks += 1;
          if (loaded.length > 0) {
            allLoadedLines.push(...loaded);
          }
        } else if (firstUnloadedSlice === null) {
          firstUnloadedSlice = slice;
          firstHunkExpanding = expandingChunkKeys?.has(chunkKey) ?? false;
          firstHunkError = chunkErrors?.get(chunkKey) ?? null;
        }
      }

      // 仅在全部分片完整展开后按完整行号计算 @@ 头部，未完整展开时不基于单片推算虚假总数（P2-03）
      const isFullyLoaded = loadedChunks === slices.length;
      const headerTitle =
        isFullyLoaded && allLoadedLines.length > 0
          ? formatHunkRangeHeader(allLoadedLines, firstSlice.hunkId, hunkIndex)
          : `Hunk #${hunkIndex + 1} (${firstSlice.hunkId})`;

      rows.push({
        key: `hunk-header:${hunkIndex}:${firstSlice.hunkId}`,
        kind: 'hunk_header',
        hunkId: firstSlice.hunkId,
        hunkIndex,
        title: headerTitle,
        lineCount: totalLines,
        byteSize: totalBytes,
        totalChunks: slices.length,
        loadedChunks,
        firstUnloadedSlice,
        isExpanding: firstHunkExpanding,
        error: firstHunkError,
      });

      for (const slice of slices) {
        const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
        const loadedLines = expandedChunks?.get(chunkKey);
        if (loadedLines !== undefined) {
          for (let i = 0; i < loadedLines.length; i += 1) {
            const line = loadedLines[i];
            const lineKey = makeDiffLineKey(slice.hunkId, slice.chunkIndex, i, line);
            rows.push({
              key: `line:${chunkKey}:${i}:${lineKey}`,
              kind: 'code_line',
              lineKey,
              hunkId: slice.hunkId,
              hunkIndex: slice.hunkIndex,
              chunkIndex: slice.chunkIndex,
              lineIndexInChunk: i,
              line,
            });
          }
        } else {
          rows.push({
            key: `chunk-expand:${chunkKey}`,
            kind: 'chunk_expand',
            slice,
            hunkId: slice.hunkId,
            hunkIndex: slice.hunkIndex,
            chunkIndex: slice.chunkIndex,
            totalChunks: slice.totalChunks,
            offsetLines: slice.offsetLines,
            lineCount: slice.lineCount,
            byteSize: slice.byteSize,
            isExpanding: expandingChunkKeys?.has(chunkKey) ?? false,
            error: chunkErrors?.get(chunkKey) ?? null,
          });
        }
      }
    }

    return rows;
  }

  // 2. 非摘要模式：按 hunkId 分组主响应 lines，并在存在未加载后续分片时追加展开行
  const chunkSlicesByHunkId = new Map<string, DiffChunkSlice[]>();
  for (const slice of diff.chunks) {
    const list = chunkSlicesByHunkId.get(slice.hunkId);
    if (list) {
      list.push(slice);
    } else {
      chunkSlicesByHunkId.set(slice.hunkId, [slice]);
    }
  }

  const lineGroups: Array<{ hunkId: string; hunkIndex: number; lines: DiffLine[] }> = [];
  for (const line of diff.lines) {
    const last = lineGroups[lineGroups.length - 1];
    if (last && last.hunkId === line.hunkId) {
      last.lines.push(line);
    } else {
      const metaSlices = chunkSlicesByHunkId.get(line.hunkId);
      const resolvedIndex =
        metaSlices && metaSlices.length > 0
          ? metaSlices[0].hunkIndex
          : parseHunkIndexFromId(line.hunkId, lineGroups.length);
      lineGroups.push({
        hunkId: line.hunkId,
        hunkIndex: resolvedIndex,
        lines: [line],
      });
    }
  }

  for (const group of lineGroups) {
    const slices = [...(chunkSlicesByHunkId.get(group.hunkId) ?? [])].sort(
      (a, b) => a.chunkIndex - b.chunkIndex,
    );
    const totalBytes =
      slices.length > 0
        ? slices.reduce((acc, s) => acc + s.byteSize, 0)
        : group.lines.reduce((acc, l) => acc + l.content.length, 0);
    const totalLines =
      slices.length > 0
        ? slices.reduce((acc, s) => acc + s.lineCount, 0)
        : group.lines.length;

    // 当主响应是单分片视图（如直接传入某分片响应）时，识别后续未加载分片
    const isSingleChunkView =
      diff.totalChunks > 1 && slices.length > 1 && group.lines.length < totalLines;
    let loadedChunks = isSingleChunkView ? 1 : Math.max(1, slices.length);
    let firstUnloadedSlice: DiffChunkSlice | null = null;
    let firstUnloadedExpanding = false;
    let firstUnloadedError: CommandError | null = null;
    const mergedSingleChunkLines: DiffLine[] = [];

    if (isSingleChunkView) {
      for (const slice of slices) {
        if (slice.chunkIndex === diff.chunkIndex) {
          mergedSingleChunkLines.push(...group.lines);
          continue;
        }
        const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
        const extraLines = expandedChunks?.get(chunkKey);
        if (extraLines !== undefined) {
          loadedChunks += 1;
          mergedSingleChunkLines.push(...extraLines);
        } else if (firstUnloadedSlice === null) {
          firstUnloadedSlice = slice;
          firstUnloadedExpanding = expandingChunkKeys?.has(chunkKey) ?? false;
          firstUnloadedError = chunkErrors?.get(chunkKey) ?? null;
        }
      }
    }

    const singleChunkFullyLoaded = !isSingleChunkView || loadedChunks === slices.length;
    const headerTitle = !isSingleChunkView
      ? formatHunkRangeHeader(group.lines, group.hunkId, group.hunkIndex)
      : singleChunkFullyLoaded && mergedSingleChunkLines.length > 0
        ? formatHunkRangeHeader(mergedSingleChunkLines, group.hunkId, group.hunkIndex)
        : `Hunk #${group.hunkIndex + 1} (${group.hunkId})`;

    rows.push({
      key: `hunk-header:${group.hunkIndex}:${group.hunkId}`,
      kind: 'hunk_header',
      hunkId: group.hunkId,
      hunkIndex: group.hunkIndex,
      title: headerTitle,
      lineCount: totalLines,
      byteSize: totalBytes,
      totalChunks: Math.max(1, slices.length),
      loadedChunks,
      firstUnloadedSlice,
      isExpanding: firstUnloadedExpanding,
      error: firstUnloadedError,
    });

    const baseChunkIndex = isSingleChunkView ? diff.chunkIndex : 0;
    const hasMainSliceInOrder =
      isSingleChunkView && slices.some((slice) => slice.chunkIndex === diff.chunkIndex);

    if (hasMainSliceInOrder) {
      // 单分片视图严格按 chunkIndex 升序输出，确保非首片（chunkIndex > 0）前置未展开分片排在前面
      for (const slice of slices) {
        if (slice.chunkIndex === diff.chunkIndex) {
          for (let i = 0; i < group.lines.length; i += 1) {
            const line = group.lines[i];
            const lineKey = makeDiffLineKey(group.hunkId, baseChunkIndex, i, line);
            rows.push({
              key: `line:${group.hunkIndex}:${baseChunkIndex}:${i}:${lineKey}`,
              kind: 'code_line',
              lineKey,
              hunkId: group.hunkId,
              hunkIndex: group.hunkIndex,
              chunkIndex: baseChunkIndex,
              lineIndexInChunk: i,
              line,
            });
          }
          continue;
        }
        const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
        const extraLines = expandedChunks?.get(chunkKey);
        if (extraLines !== undefined) {
          for (let i = 0; i < extraLines.length; i += 1) {
            const line = extraLines[i];
            const lineKey = makeDiffLineKey(slice.hunkId, slice.chunkIndex, i, line);
            rows.push({
              key: `line:${chunkKey}:${i}:${lineKey}`,
              kind: 'code_line',
              lineKey,
              hunkId: slice.hunkId,
              hunkIndex: slice.hunkIndex,
              chunkIndex: slice.chunkIndex,
              lineIndexInChunk: i,
              line,
            });
          }
        } else {
          rows.push({
            key: `chunk-expand:${chunkKey}`,
            kind: 'chunk_expand',
            slice,
            hunkId: slice.hunkId,
            hunkIndex: slice.hunkIndex,
            chunkIndex: slice.chunkIndex,
            totalChunks: slice.totalChunks,
            offsetLines: slice.offsetLines,
            lineCount: slice.lineCount,
            byteSize: slice.byteSize,
            isExpanding: expandingChunkKeys?.has(chunkKey) ?? false,
            error: chunkErrors?.get(chunkKey) ?? null,
          });
        }
      }
    } else {
      for (let i = 0; i < group.lines.length; i += 1) {
        const line = group.lines[i];
        const lineKey = makeDiffLineKey(group.hunkId, baseChunkIndex, i, line);
        rows.push({
          key: `line:${group.hunkIndex}:${baseChunkIndex}:${i}:${lineKey}`,
          kind: 'code_line',
          lineKey,
          hunkId: group.hunkId,
          hunkIndex: group.hunkIndex,
          chunkIndex: baseChunkIndex,
          lineIndexInChunk: i,
          line,
        });
      }

      if (isSingleChunkView) {
        for (const slice of slices) {
          if (slice.chunkIndex === diff.chunkIndex) {
            continue;
          }
          const chunkKey = makeChunkKey(slice.hunkIndex, slice.chunkIndex);
          const extraLines = expandedChunks?.get(chunkKey);
          if (extraLines !== undefined) {
            for (let i = 0; i < extraLines.length; i += 1) {
              const line = extraLines[i];
              const lineKey = makeDiffLineKey(slice.hunkId, slice.chunkIndex, i, line);
              rows.push({
                key: `line:${chunkKey}:${i}:${lineKey}`,
                kind: 'code_line',
                lineKey,
                hunkId: slice.hunkId,
                hunkIndex: slice.hunkIndex,
                chunkIndex: slice.chunkIndex,
                lineIndexInChunk: i,
                line,
              });
            }
          } else {
            rows.push({
              key: `chunk-expand:${chunkKey}`,
              kind: 'chunk_expand',
              slice,
              hunkId: slice.hunkId,
              hunkIndex: slice.hunkIndex,
              chunkIndex: slice.chunkIndex,
              totalChunks: slice.totalChunks,
              offsetLines: slice.offsetLines,
              lineCount: slice.lineCount,
              byteSize: slice.byteSize,
              isExpanding: expandingChunkKeys?.has(chunkKey) ?? false,
              error: chunkErrors?.get(chunkKey) ?? null,
            });
          }
        }
      }
    }
  }

  return rows;
}

/** 等高虚拟行窗口计算器：仅输出当前视口及 overscan 缓冲区内的行切片，避免大 Diff 全量挂载 DOM */
export function computeVirtualWindow<T>(
  rows: readonly T[],
  options: VirtualWindowOptions = {},
): VirtualWindowSlice<T> {
  const totalCount = rows.length;
  const rowHeight = Math.max(
    1,
    typeof options.rowHeight === 'number' && Number.isFinite(options.rowHeight)
      ? options.rowHeight
      : DEFAULT_DIFF_ROW_HEIGHT,
  );
  const viewportHeight = Math.max(
    rowHeight,
    typeof options.viewportHeight === 'number' && Number.isFinite(options.viewportHeight)
      ? options.viewportHeight
      : DEFAULT_DIFF_VIEWPORT_HEIGHT,
  );
  const overscan = Math.max(
    0,
    Math.floor(
      typeof options.overscan === 'number' && Number.isFinite(options.overscan)
        ? options.overscan
        : DEFAULT_DIFF_OVERSCAN,
    ),
  );

  if (totalCount === 0) {
    return {
      startIndex: 0,
      endIndex: -1,
      totalCount: 0,
      totalHeight: 0,
      offsetTop: 0,
      items: [],
    };
  }

  const totalHeight = totalCount * rowHeight;
  const maxScrollTop = Math.max(0, totalHeight - viewportHeight);
  const rawScrollTop =
    typeof options.scrollTop === 'number' && Number.isFinite(options.scrollTop)
      ? options.scrollTop
      : 0;
  const scrollTop = Math.min(Math.max(0, rawScrollTop), maxScrollTop);

  const visibleStart = Math.floor(scrollTop / rowHeight);
  const visibleEnd = Math.ceil((scrollTop + viewportHeight) / rowHeight) - 1;

  const startIndex = Math.max(0, visibleStart - overscan);
  const endIndex = Math.min(totalCount - 1, Math.max(visibleStart, visibleEnd) + overscan);

  const items: VirtualWindowItem<T>[] = [];
  for (let idx = startIndex; idx <= endIndex; idx += 1) {
    items.push({
      index: idx,
      top: idx * rowHeight,
      size: rowHeight,
      row: rows[idx],
    });
  }

  return {
    startIndex,
    endIndex,
    totalCount,
    totalHeight,
    offsetTop: startIndex * rowHeight,
    items,
  };
}

/** 根据当前 Unified 滚动偏移提取顶部逻辑行锚点（用于切换至 Split 后保留同一逻辑位置） */
export function captureUnifiedScrollAnchor(
  rows: readonly UnifiedDiffRow[],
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
      unifiedRowIndex: clampedIndex,
      offsetWithinRow,
    };
  }
  if (row.kind === 'chunk_expand') {
    return {
      kind: 'chunk_expand',
      hunkId: row.hunkId,
      hunkIndex: row.hunkIndex,
      chunkIndex: row.chunkIndex,
      unifiedRowIndex: clampedIndex,
      offsetWithinRow,
    };
  }
  return {
    kind: 'code_line',
    hunkId: row.hunkId,
    hunkIndex: row.hunkIndex,
    lineKey: row.lineKey,
    oldLineNumber: row.line.oldLineNumber,
    newLineNumber: row.line.newLineNumber,
    unifiedRowIndex: clampedIndex,
    offsetWithinRow,
  };
}

/** 将跨视图滚动锚点还原为 Unified 视图中的精确滚动像素位置 */
export function resolveUnifiedScrollTopForAnchor(
  rows: readonly UnifiedDiffRow[],
  anchor: DiffScrollAnchor | null | undefined,
  rowHeight: number = DEFAULT_DIFF_ROW_HEIGHT,
): number | null {
  if (!anchor || rows.length === 0) {
    return null;
  }
  const safeRowHeight =
    Number.isFinite(rowHeight) && rowHeight > 0 ? rowHeight : DEFAULT_DIFF_ROW_HEIGHT;

  let matchedIndex = -1;

  if (anchor.kind === 'code_line' && anchor.lineKey) {
    matchedIndex = rows.findIndex(
      (row) => row.kind === 'code_line' && row.lineKey === anchor.lineKey,
    );
  } else if (anchor.kind === 'chunk_expand') {
    matchedIndex = rows.findIndex(
      (row) =>
        row.kind === 'chunk_expand' &&
        row.hunkIndex === anchor.hunkIndex &&
        row.chunkIndex === anchor.chunkIndex,
    );
  } else if (anchor.kind === 'hunk_header') {
    matchedIndex = rows.findIndex(
      (row) => row.kind === 'hunk_header' && row.hunkId === anchor.hunkId,
    );
  }

  // 行键未命中时，按旧/新行号在同一 Hunk 内回退匹配
  if (matchedIndex < 0 && anchor.kind === 'code_line') {
    matchedIndex = rows.findIndex(
      (row) =>
        row.kind === 'code_line' &&
        row.hunkId === anchor.hunkId &&
        ((anchor.oldLineNumber !== null &&
          anchor.oldLineNumber !== undefined &&
          row.line.oldLineNumber === anchor.oldLineNumber) ||
          (anchor.newLineNumber !== null &&
            anchor.newLineNumber !== undefined &&
            row.line.newLineNumber === anchor.newLineNumber)),
    );
  }

  // 最终按原始 Unified 行索引夹紧保底
  if (matchedIndex < 0 && Number.isFinite(anchor.unifiedRowIndex)) {
    matchedIndex = Math.min(rows.length - 1, Math.max(0, Math.floor(anchor.unifiedRowIndex)));
  }

  if (matchedIndex < 0) {
    return null;
  }

  const safeOffset =
    Number.isFinite(anchor.offsetWithinRow) && anchor.offsetWithinRow > 0
      ? Math.min(anchor.offsetWithinRow, Math.max(0, safeRowHeight - 1))
      : 0;
  return matchedIndex * safeRowHeight + safeOffset;
}
