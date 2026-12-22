<script module lang="ts">
  // Unified Diff 虚拟行模型构造、视口窗口切片与高亮样式格式化纯逻辑（供组件与单测共用）
  import type {
    CommandError,
    DiffChunkSlice,
    DiffLine,
    DiffLineKind,
    DiffResponse,
    DiffTruncatedReason,
  } from '$lib/ipc';
  import type { HighlightedToken } from './shiki.worker';

  /** 默认等高虚拟行高度（逻辑像素） */
  export const DEFAULT_DIFF_ROW_HEIGHT = 22;

  /** 默认滚动视口高度（逻辑像素，用于 SSR 与首帧估算） */
  export const DEFAULT_DIFF_VIEWPORT_HEIGHT = 480;

  /** 默认视口上下缓冲区行数 */
  export const DEFAULT_DIFF_OVERSCAN = 10;

  /** Hunk 头部虚拟行 */
  export interface UnifiedDiffHunkHeaderRow {
    key: string;
    kind: 'hunk_header';
    hunkId: string;
    hunkIndex: number;
    title: string;
    lineCount: number;
    byteSize: number;
    totalChunks: number;
    loadedChunks: number;
    firstUnloadedSlice: DiffChunkSlice | null;
    isExpanding: boolean;
    error: CommandError | null;
  }

  /** 单条代码内容虚拟行 */
  export interface UnifiedDiffCodeLineRow {
    key: string;
    kind: 'code_line';
    lineKey: string;
    hunkId: string;
    hunkIndex: number;
    chunkIndex: number;
    lineIndexInChunk: number;
    line: DiffLine;
  }

  /** 摘要模式或超大 Hunk 的按块展开触发行 */
  export interface UnifiedDiffChunkExpandRow {
    key: string;
    kind: 'chunk_expand';
    slice: DiffChunkSlice;
    hunkId: string;
    hunkIndex: number;
    chunkIndex: number;
    totalChunks: number;
    offsetLines: number;
    lineCount: number;
    byteSize: number;
    isExpanding: boolean;
    error: CommandError | null;
  }

  /** Unified Diff 展平后的全部虚拟行联合类型 */
  export type UnifiedDiffRow =
    | UnifiedDiffHunkHeaderRow
    | UnifiedDiffCodeLineRow
    | UnifiedDiffChunkExpandRow;

  /** 构造虚拟行列表的可选展开态输入 */
  export interface BuildUnifiedDiffRowsOptions {
    expandedChunks?: ReadonlyMap<string, readonly DiffLine[]>;
    expandingChunkKeys?: ReadonlySet<string>;
    chunkErrors?: ReadonlyMap<string, CommandError>;
  }

  /** 虚拟窗口计算入参 */
  export interface VirtualWindowOptions {
    scrollTop?: number;
    viewportHeight?: number;
    rowHeight?: number;
    overscan?: number;
  }

  /** 虚拟窗口中的单条渲染项 */
  export interface VirtualWindowItem<T> {
    index: number;
    top: number;
    size: number;
    row: T;
  }

  /** 虚拟窗口计算结果 */
  export interface VirtualWindowSlice<T> {
    startIndex: number;
    endIndex: number;
    totalCount: number;
    totalHeight: number;
    offsetTop: number;
    items: VirtualWindowItem<T>[];
  }

  /** 高亮 Token 映射容器类型（同时兼容 Map 与普通字典对象） */
  export type HighlightedLinesSource =
    | ReadonlyMap<string, readonly HighlightedToken[]>
    | Readonly<Record<string, readonly HighlightedToken[]>>;

  /** 生成稳定的 Hunk/Chunk 索引键 */
  export function makeChunkKey(hunkIndex: number, chunkIndex: number): string {
    return `${hunkIndex}:${chunkIndex}`;
  }

  /** 生成稳定的代码行唯一键（兼容超长行拆分为同旧/新行号多续片的场景） */
  export function makeDiffLineKey(
    hunkId: string,
    chunkIndex: number,
    lineIndexInChunk: number,
    line: DiffLine,
  ): string {
    const oldNo = line.oldLineNumber ?? 'n';
    const newNo = line.newLineNumber ?? 'n';
    return `${hunkId}:c${chunkIndex}:i${lineIndexInChunk}:${line.kind}:${oldNo}:${newNo}`;
  }

  /** 将三维阈值截断原因映射为可读中文说明 */
  export function formatTruncatedReasonLabel(reason: DiffTruncatedReason): string {
    switch (reason) {
      case 'MaxLines':
        return '总行数超过保护阈值';
      case 'MaxBytes':
        return '总字节体积超过保护阈值';
      case 'MaxLineChars':
        return '存在超长单行（如压缩产物或锁文件）';
    }
  }

  /** 将字节数格式化为紧凑人类可读体积 */
  export function formatByteSize(bytes: number): string {
    if (!Number.isFinite(bytes) || bytes < 0) {
      return '0 B';
    }
    if (bytes < 1024) {
      return `${Math.round(bytes)} B`;
    }
    if (bytes < 1024 * 1024) {
      return `${(bytes / 1024).toFixed(1)} KiB`;
    }
    return `${(bytes / (1024 * 1024)).toFixed(2)} MiB`;
  }

  /** 返回 Diff 行前缀符号 */
  export function getDiffLinePrefix(kind: DiffLineKind): string {
    switch (kind) {
      case 'Addition':
        return '+';
      case 'Deletion':
        return '-';
      case 'Context':
        return ' ';
      case 'NoNewline':
        return '\\';
    }
  }

  /** 基于完整 Hunk 行号推断标准 @@ -oldStart,oldCount +newStart,newCount @@ 头部摘要 */
  export function formatHunkRangeHeader(
    lines: readonly DiffLine[],
    hunkId: string,
    hunkIndex: number,
  ): string {
    let oldStart: number | null = null;
    let oldCount = 0;
    let lastOldLineNo: number | null = null;
    let newStart: number | null = null;
    let newCount = 0;
    let lastNewLineNo: number | null = null;

    for (const line of lines) {
      if (line.oldLineNumber !== null) {
        if (oldStart === null || line.oldLineNumber < oldStart) {
          oldStart = line.oldLineNumber;
        }
        // 兼容超长单行拆分续片共享同一原始行号的场景，避免重复累计原始行数
        if (line.oldLineNumber !== lastOldLineNo) {
          oldCount += 1;
          lastOldLineNo = line.oldLineNumber;
        }
      }
      if (line.newLineNumber !== null) {
        if (newStart === null || line.newLineNumber < newStart) {
          newStart = line.newLineNumber;
        }
        if (line.newLineNumber !== lastNewLineNo) {
          newCount += 1;
          lastNewLineNo = line.newLineNumber;
        }
      }
    }

    if (oldStart !== null || newStart !== null) {
      const oldPart = oldStart !== null ? `-${oldStart},${oldCount}` : '-0,0';
      const newPart = newStart !== null ? `+${newStart},${newCount}` : '+0,0';
      return `@@ ${oldPart} ${newPart} @@ (${hunkId})`;
    }

    return `Hunk #${hunkIndex + 1} (${hunkId})`;
  }

  const SAFE_HEX_COLOR_RE = /^#[0-9a-fA-F]{3,8}$/;

  /** 将 Shiki Token 样式安全转换为内联 style 字符串（仅允许合法十六进制色值与字形位标志） */
  export function formatTokenStyle(token: HighlightedToken): string | undefined {
    const parts: string[] = [];
    if (typeof token.color === 'string' && SAFE_HEX_COLOR_RE.test(token.color)) {
      parts.push(`color:${token.color}`);
    }
    const fontStyle = token.fontStyle ?? 0;
    if ((fontStyle & 1) !== 0) {
      parts.push('font-style:italic');
    }
    if ((fontStyle & 2) !== 0) {
      parts.push('font-weight:600');
    }
    const decorations: string[] = [];
    if ((fontStyle & 4) !== 0) {
      decorations.push('underline');
    }
    if ((fontStyle & 8) !== 0) {
      decorations.push('line-through');
    }
    if (decorations.length > 0) {
      parts.push(`text-decoration:${decorations.join(' ')}`);
    }
    return parts.length > 0 ? parts.join(';') : undefined;
  }

  function isReadonlyTokenMap(
    source: HighlightedLinesSource,
  ): source is ReadonlyMap<string, readonly HighlightedToken[]> {
    return source instanceof Map;
  }

  /** 安全查询某行对应的高亮 Token 列表 */
  export function lookupHighlightedTokens(
    source: HighlightedLinesSource | undefined,
    lineKey: string,
  ): readonly HighlightedToken[] | undefined {
    if (source === undefined) {
      return undefined;
    }
    if (isReadonlyTokenMap(source)) {
      return source.get(lineKey);
    }
    return Object.prototype.hasOwnProperty.call(source, lineKey)
      ? source[lineKey]
      : undefined;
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
</script>

<script lang="ts">
  // Unified Diff 虚拟化渲染组件：支持等高虚拟滚动、Hunk 头、旧/新双行号、语法高亮 Token、大体积摘要与按块展开
  import { untrack } from 'svelte';
  import {
    createVirtualizer,
    type SvelteVirtualizer,
    type VirtualItem,
  } from '@tanstack/svelte-virtual';

  interface UnifiedDiffProps {
    /** 当前渲染的文本 Diff 响应 */
    diff: DiffResponse;
    /** 按 lineKey 映射的 Shiki 高亮 Token 集合 */
    highlightedLines?: HighlightedLinesSource;
    /** 摘要模式下已按需加载的分片行表（key 为 `${hunkIndex}:${chunkIndex}`） */
    expandedChunks?: ReadonlyMap<string, readonly DiffLine[]>;
    /** 当前正在加载中的分片键集合 */
    expandingChunkKeys?: ReadonlySet<string>;
    /** 按分片键记录的展开失败错误表 */
    chunkErrors?: ReadonlyMap<string, CommandError>;
    /** 点击展开单个 Hunk/Chunk 分片回调 */
    onExpandChunk?: (slice: DiffChunkSlice) => void | Promise<void>;
    /** 滚动容器高度（逻辑像素，缺省使用默认值或实测高度） */
    viewportHeight?: number;
    /** 单行固定高度（逻辑像素） */
    rowHeight?: number;
    /** 视口上下预渲染缓冲区行数 */
    overscan?: number;
    /** 初始滚动位置（逻辑像素，便于视口跳转测试与恢复） */
    initialScrollTop?: number;
    /** 是否正在后台执行 Shiki 语法高亮 */
    highlightPending?: boolean;
    /** 当前识别的高亮语言名称 */
    highlightLanguage?: string;
    /** 当前是否启用忽略空白显示模式 */
    ignoreWhitespace?: boolean;
  }

  let {
    diff,
    highlightedLines,
    expandedChunks,
    expandingChunkKeys,
    chunkErrors,
    onExpandChunk,
    viewportHeight = DEFAULT_DIFF_VIEWPORT_HEIGHT,
    rowHeight = DEFAULT_DIFF_ROW_HEIGHT,
    overscan = DEFAULT_DIFF_OVERSCAN,
    initialScrollTop = 0,
    highlightPending = false,
    highlightLanguage,
    ignoreWhitespace = false,
  }: UnifiedDiffProps = $props();

  let scrollContainerEl = $state<HTMLDivElement | null>(null);
  let userScrollTop = $state<number | null>(null);
  let tanstackItems = $state<readonly VirtualItem[] | null>(null);
  let tanstackTotalSize = $state<number | null>(null);
  let virtualizerReady = $state<boolean>(false);
  let virtualizerRef: SvelteVirtualizer<HTMLDivElement, HTMLDivElement> | null = null;
  let lastDiffIdentity = '';

  const safeRowHeight = $derived<number>(
    Number.isFinite(rowHeight) && rowHeight > 0 ? rowHeight : DEFAULT_DIFF_ROW_HEIGHT,
  );
  const safeViewportHeight = $derived<number>(
    Number.isFinite(viewportHeight) && viewportHeight > 0
      ? viewportHeight
      : DEFAULT_DIFF_VIEWPORT_HEIGHT,
  );
  const safeOverscan = $derived<number>(
    Number.isFinite(overscan) && overscan >= 0 ? Math.floor(overscan) : DEFAULT_DIFF_OVERSCAN,
  );

  const allRows = $derived<UnifiedDiffRow[]>(
    buildUnifiedDiffRows(diff, {
      expandedChunks,
      expandingChunkKeys,
      chunkErrors,
    }),
  );

  const effectiveScrollTop = $derived<number>(userScrollTop ?? initialScrollTop);

  const fallbackWindow = $derived<VirtualWindowSlice<UnifiedDiffRow>>(
    computeVirtualWindow(allRows, {
      scrollTop: effectiveScrollTop,
      viewportHeight: safeViewportHeight,
      rowHeight: safeRowHeight,
      overscan: safeOverscan,
    }),
  );

  const renderedItems = $derived.by<VirtualWindowItem<UnifiedDiffRow>[]>(() => {
    if (tanstackItems !== null && tanstackItems.length > 0) {
      const mapped: VirtualWindowItem<UnifiedDiffRow>[] = [];
      for (const vItem of tanstackItems) {
        const row = allRows[vItem.index];
        if (row !== undefined) {
          mapped.push({
            index: vItem.index,
            top: vItem.start,
            size: vItem.size,
            row,
          });
        }
      }
      if (mapped.length > 0) {
        return mapped;
      }
    }
    return fallbackWindow.items;
  });

  const totalHeight = $derived<number>(
    tanstackTotalSize !== null && tanstackItems !== null && tanstackItems.length > 0
      ? tanstackTotalSize
      : fallbackWindow.totalHeight,
  );

  const renderedStartIndex = $derived<number>(
    renderedItems.length > 0 ? renderedItems[0].index : 0,
  );
  const renderedEndIndex = $derived<number>(
    renderedItems.length > 0 ? renderedItems[renderedItems.length - 1].index : -1,
  );

  const loadedChunkCount = $derived.by<number>(() => {
    if (!diff.summaryOnly) {
      return diff.chunks.length;
    }
    let count = 0;
    for (const slice of diff.chunks) {
      if (expandedChunks?.has(makeChunkKey(slice.hunkIndex, slice.chunkIndex))) {
        count += 1;
      }
    }
    return count;
  });

  const showSummaryBanner = $derived<boolean>(
    diff.summaryOnly || diff.truncatedReasons.length > 0,
  );

  const effectiveIgnoreWhitespace = $derived<boolean>(
    diff.ignoreWhitespace || ignoreWhitespace,
  );

  // 切换文件/基准/源指纹时重置滚动偏移，避免新文件沿用旧文件的深处滚位
  $effect(() => {
    const nextIdentity = `${diff.repoId}|${diff.repoPath}|${diff.basis}|${diff.sourceFingerprint}`;
    if (lastDiffIdentity !== '' && lastDiffIdentity !== nextIdentity) {
      userScrollTop = null;
      if (scrollContainerEl !== null) {
        scrollContainerEl.scrollTop = initialScrollTop;
      }
    }
    lastDiffIdentity = nextIdentity;
  });

  // 浏览器运行时挂载 @tanstack/svelte-virtual 驱动真实容器虚拟化，卸载时自动清理订阅
  $effect(() => {
    if (typeof window === 'undefined' || scrollContainerEl === null) {
      virtualizerRef = null;
      virtualizerReady = false;
      tanstackItems = null;
      tanstackTotalSize = null;
      return;
    }

    const hostEl = scrollContainerEl;
    const initCount = untrack(() => allRows.length);
    const initSize = untrack(() => safeRowHeight);
    const initScan = untrack(() => safeOverscan);
    const initHeight = untrack(() => safeViewportHeight);
    const initOffset = untrack(() => effectiveScrollTop);

    const virtualizerStore = createVirtualizer<HTMLDivElement, HTMLDivElement>({
      count: initCount,
      getScrollElement: () => hostEl,
      estimateSize: () => initSize,
      overscan: initScan,
      initialRect: { width: 800, height: initHeight },
      initialOffset: initOffset,
    });

    const unsubscribe = virtualizerStore.subscribe(
      (instance: SvelteVirtualizer<HTMLDivElement, HTMLDivElement>) => {
        virtualizerRef = instance;
        virtualizerReady = true;
        tanstackItems = instance.getVirtualItems();
        tanstackTotalSize = instance.getTotalSize();
      },
    );

    return () => {
      unsubscribe();
      virtualizerRef = null;
      virtualizerReady = false;
      tanstackItems = null;
      tanstackTotalSize = null;
    };
  });

  // 行数或行高/视口尺寸变更时增量更新虚拟化器参数，不重建滚动实例
  $effect(() => {
    if (!virtualizerReady) {
      return;
    }
    const count = allRows.length;
    const estSize = safeRowHeight;
    const scan = safeOverscan;
    const vpHeight = safeViewportHeight;
    untrack(() => {
      virtualizerRef?.setOptions({
        count,
        estimateSize: () => estSize,
        overscan: scan,
        initialRect: { width: 800, height: vpHeight },
      });
    });
  });

  function handleViewportScroll(event: UIEvent & { currentTarget: HTMLDivElement }): void {
    userScrollTop = event.currentTarget.scrollTop;
  }

  function triggerExpandChunk(slice: DiffChunkSlice): void {
    if (!onExpandChunk) {
      return;
    }
    void onExpandChunk(slice);
  }
</script>

<div
  class="unified-diff-root"
  data-testid="unified-diff-root"
  data-summary-only={diff.summaryOnly ? 'true' : 'false'}
  data-highlight-pending={highlightPending ? 'true' : 'false'}
  data-highlight-lang={highlightLanguage ?? ''}
>
  {#if showSummaryBanner}
    <section
      class="summary-banner"
      data-testid="unified-diff-summary-banner"
      role="status"
      aria-live="polite"
    >
      <div class="summary-banner-header">
        <strong class="summary-title">大体积 Diff 摘要保护已启用</strong>
        <span class="summary-metrics" data-testid="unified-diff-summary-metrics">
          {diff.totalLines} 行 · {formatByteSize(diff.totalBytes)} · 最长单行 {diff.maxLineChars} 字符
          {#if diff.chunks.length > 0}
            · 已展开 {loadedChunkCount} / {diff.chunks.length} 分片
          {/if}
        </span>
      </div>

      {#if diff.truncatedReasons.length > 0}
        <ul class="truncated-reason-list" data-testid="unified-diff-truncated-reasons">
          {#each diff.truncatedReasons as reason (reason)}
            <li class="truncated-reason-pill" data-truncated-reason={reason}>
              {formatTruncatedReasonLabel(reason)} ({reason})
            </li>
          {/each}
        </ul>
      {/if}

      {#if diff.contentText}
        <p class="summary-content-text" data-testid="unified-diff-summary-text">
          {diff.contentText}
        </p>
      {:else if diff.chunks.length > 0}
        <p class="summary-hint">
          默认折叠以避免 IPC 与渲染阻塞，点击下方各 Hunk/分片按钮即可按需展开查看完整内容。
        </p>
      {/if}
    </section>
  {/if}

  {#if effectiveIgnoreWhitespace}
    <div class="whitespace-banner" data-testid="unified-diff-ignore-whitespace-banner" role="note">
      当前已开启「忽略空白变更 (Ignore Whitespace)」，仅用于阅读对比，局部 Patch 写入已禁用以防行号偏移。
    </div>
  {/if}

  {#if allRows.length === 0}
    <div class="empty-diff-state" data-testid="unified-diff-empty">
      {#if diff.summaryOnly && diff.contentText}
        <span>此文件超出按片索引上限，仅提供上方统计摘要。</span>
      {:else}
        <span>当前对比基准（{diff.basis}）下无文本差异内容。</span>
      {/if}
    </div>
  {:else}
    <div
      {@attach (node) => { scrollContainerEl = node; return () => { scrollContainerEl = null; }; }}
      class="diff-viewport"
      data-testid="unified-diff-viewport"
      data-total-rows={allRows.length}
      data-rendered-rows={renderedItems.length}
      data-start-index={renderedStartIndex}
      data-end-index={renderedEndIndex}
      style={`height: ${safeViewportHeight}px;`}
      onscroll={handleViewportScroll}
      role="region"
      aria-label="Unified Diff 虚拟滚动内容区"
    >
      <div class="diff-virtual-canvas" style={`height: ${totalHeight}px;`}>
        {#each renderedItems as vItem (vItem.row.key)}
          {@const row = vItem.row}
          <div
            class="diff-virtual-row"
            data-virtual-index={vItem.index}
            style={`transform: translateY(${vItem.top}px); height: ${vItem.size}px;`}
          >
            {#if row.kind === 'hunk_header'}
              <div
                class="diff-hunk-header"
                data-testid="diff-hunk-header"
                data-hunk-id={row.hunkId}
                data-hunk-index={row.hunkIndex}
              >
                <span class="hunk-title">{row.title}</span>
                <span class="hunk-meta">
                  {row.lineCount} 行 · {formatByteSize(row.byteSize)}
                  {#if row.totalChunks > 1}
                    · 分片 {row.loadedChunks}/{row.totalChunks}
                  {/if}
                </span>
                {#if row.firstUnloadedSlice !== null && onExpandChunk}
                  <button
                    type="button"
                    class="diff-inline-btn"
                    data-testid={`diff-hunk-expand-btn-${row.hunkIndex}`}
                    disabled={row.isExpanding}
                    aria-busy={row.isExpanding ? 'true' : undefined}
                    onclick={() => {
                      if (row.firstUnloadedSlice !== null) {
                        triggerExpandChunk(row.firstUnloadedSlice);
                      }
                    }}
                  >
                    {row.isExpanding ? '展开中...' : '展开此块'}
                  </button>
                {/if}
              </div>
            {:else if row.kind === 'chunk_expand'}
              <div
                class={['diff-chunk-expand', row.error !== null && 'diff-chunk-expand-error']}
                data-testid="diff-chunk-expand-row"
                data-hunk-id={row.hunkId}
                data-hunk-index={row.hunkIndex}
                data-chunk-index={row.chunkIndex}
              >
                <span class="chunk-expand-info">
                  分片 {row.chunkIndex + 1}/{row.totalChunks}（起始行偏移 {row.offsetLines} · {row.lineCount} 行 · {formatByteSize(row.byteSize)}）
                </span>
                {#if row.error !== null}
                  <span
                    class="chunk-error-text"
                    role="alert"
                    data-testid={`diff-chunk-error-${row.hunkIndex}-${row.chunkIndex}`}
                  >
                    [{row.error.code}] {row.error.message}
                  </span>
                {/if}
                <button
                  type="button"
                  class="diff-inline-btn"
                  data-testid={`diff-expand-chunk-btn-${row.hunkIndex}-${row.chunkIndex}`}
                  disabled={row.isExpanding || !onExpandChunk}
                  aria-busy={row.isExpanding ? 'true' : undefined}
                  onclick={() => triggerExpandChunk(row.slice)}
                >
                  {#if row.isExpanding}
                    正在加载分片...
                  {:else if row.error !== null}
                    重试展开分片
                  {:else}
                    展开分片
                  {/if}
                </button>
              </div>
            {:else}
              {@const tokens = lookupHighlightedTokens(highlightedLines, row.lineKey)}
              <div
                class={[
                  'diff-code-row',
                  row.line.kind === 'Addition' && 'diff-line-addition',
                  row.line.kind === 'Deletion' && 'diff-line-deletion',
                  row.line.kind === 'Context' && 'diff-line-context',
                  row.line.kind === 'NoNewline' && 'diff-line-nonewline',
                ]}
                data-testid="diff-line-row"
                data-line-kind={row.line.kind}
                data-hunk-id={row.line.hunkId}
                data-line-key={row.lineKey}
                data-old-line={row.line.oldLineNumber ?? ''}
                data-new-line={row.line.newLineNumber ?? ''}
              >
                <span class="gutter-num gutter-old" aria-hidden="true">
                  {row.line.oldLineNumber ?? ''}
                </span>
                <span class="gutter-num gutter-new" aria-hidden="true">
                  {row.line.newLineNumber ?? ''}
                </span>
                <span class="gutter-prefix" aria-hidden="true">
                  {getDiffLinePrefix(row.line.kind)}
                </span>
                <code class="diff-line-code diff-content">
                  {#if tokens && tokens.length > 0}
                    {#each tokens as token, tokenIdx (`${tokenIdx}:${token.offset}`)}
                      {@const tokenStyle = formatTokenStyle(token)}
                      <span class="diff-token" style={tokenStyle}>{token.content}</span>
                    {/each}
                  {:else}
                    {row.line.content}
                  {/if}
                </code>
              </div>
            {/if}
          </div>
        {/each}
      </div>
    </div>
  {/if}
</div>

<style>
  .unified-diff-root {
    display: flex;
    flex-direction: column;
    flex: 1;
    min-height: 0;
    background: var(--bg-panel);
    color: var(--text-primary);
    font-family: var(--font-sans);
    font-size: var(--font-size-sm);
  }

  .summary-banner {
    display: flex;
    flex-direction: column;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
    background: var(--status-warning-bg);
    color: var(--status-warning-text);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
  }

  .summary-banner-header {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }

  .summary-title {
    font-size: var(--font-size-sm);
    font-weight: 600;
  }

  .summary-metrics {
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
  }

  .truncated-reason-list {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
    list-style: none;
    margin: 0;
    padding: 0;
  }

  .truncated-reason-pill {
    padding: var(--space-half) var(--space-2);
    border-radius: var(--radius-pill);
    border: var(--space-hairline) solid var(--border-strong);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
  }

  .summary-content-text,
  .summary-hint {
    margin: 0;
    font-size: var(--font-size-xs);
  }

  .whitespace-banner {
    padding: var(--space-1) var(--space-3);
    background: var(--bg-surface);
    color: var(--text-secondary);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    flex-shrink: 0;
  }

  .empty-diff-state {
    padding: var(--space-3);
    color: var(--text-muted);
    font-size: var(--font-size-sm);
  }

  .diff-viewport {
    position: relative;
    overflow: auto;
    flex: 1;
    min-height: 0;
    background: var(--bg-panel);
    overscroll-behavior: none;
  }

  .diff-virtual-canvas {
    position: relative;
    width: 100%;
    min-width: max-content;
  }

  .diff-virtual-row {
    position: absolute;
    top: 0;
    left: 0;
    width: 100%;
    box-sizing: border-box;
  }

  .diff-hunk-header {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    height: 100%;
    padding: 0 var(--space-2);
    background: var(--bg-surface);
    color: var(--text-secondary);
    border-top: var(--space-hairline) solid var(--border-subtle);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-family: var(--font-mono);
    font-size: var(--font-size-xs);
    user-select: none;
    -webkit-user-select: none;
  }

  .hunk-title {
    font-weight: 600;
    color: var(--text-primary);
    white-space: nowrap;
  }

  .hunk-meta {
    color: var(--text-muted);
    white-space: nowrap;
  }

  .diff-chunk-expand {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    height: 100%;
    padding: 0 var(--space-3);
    background: var(--bg-surface-hover);
    color: var(--text-secondary);
    border-bottom: var(--space-hairline) solid var(--border-subtle);
    font-size: var(--font-size-xs);
    user-select: none;
    -webkit-user-select: none;
  }

  .diff-chunk-expand-error {
    background: var(--status-error-bg);
    color: var(--status-error-text);
  }

  .chunk-expand-info {
    font-family: var(--font-mono);
    white-space: nowrap;
  }

  .chunk-error-text {
    color: var(--status-error-text);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .diff-inline-btn {
    margin-left: auto;
    padding: var(--space-half) var(--space-2);
    border: var(--space-hairline) solid var(--border-strong);
    border-radius: var(--radius-sm);
    background: var(--bg-panel);
    color: var(--text-primary);
    font-size: var(--font-size-xs);
    cursor: pointer;
    flex-shrink: 0;
  }

  .diff-inline-btn:hover:not(:disabled) {
    background: var(--bg-surface-hover);
  }

  .diff-inline-btn:focus-visible {
    outline: none;
    box-shadow: var(--focus-ring);
  }

  .diff-inline-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }

  .diff-code-row {
    display: flex;
    align-items: center;
    height: 100%;
    font-family: var(--font-mono);
    font-size: var(--font-size-sm);
    white-space: pre;
  }

  .diff-line-context {
    background: var(--bg-panel);
    color: var(--text-primary);
  }

  .diff-line-addition {
    background: var(--diff-add-bg);
    color: var(--diff-add-text);
  }

  .diff-line-deletion {
    background: var(--diff-del-bg);
    color: var(--diff-del-text);
  }

  .diff-line-nonewline {
    background: var(--bg-surface);
    color: var(--text-muted);
    font-style: italic;
  }

  .gutter-num {
    display: inline-block;
    width: 5ch;
    padding: 0 var(--space-1);
    text-align: right;
    color: var(--text-muted);
    border-right: var(--space-hairline) solid var(--border-subtle);
    flex-shrink: 0;
    user-select: none;
    -webkit-user-select: none;
  }

  .gutter-prefix {
    display: inline-block;
    width: 2ch;
    text-align: center;
    font-weight: 600;
    flex-shrink: 0;
    user-select: none;
    -webkit-user-select: none;
  }

  .diff-line-code {
    display: inline-block;
    padding: 0 var(--space-2);
    font-family: var(--font-mono);
    white-space: pre;
    flex: 1;
  }

  .diff-token {
    white-space: pre;
  }
</style>
