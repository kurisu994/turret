import type { CommandError, DiffChunkSlice, DiffLine, DiffLineKind, DiffTruncatedReason } from '$lib/ipc';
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

/** Unified ↔ Split 视图切换时用于精准保持逻辑滚动位置的锚点 */
export interface DiffScrollAnchor {
  /** 锚点对应虚拟行类别 */
  kind: 'hunk_header' | 'chunk_expand' | 'code_line';
  /** 所属 Hunk 标识 */
  hunkId: string;
  /** 所属 Hunk 序号 */
  hunkIndex: number;
  /** 代码行唯一键（kind === 'code_line' 时提供） */
  lineKey?: string;
  /** 分片序号（kind === 'chunk_expand' 时提供） */
  chunkIndex?: number;
  /** 旧侧行号（回退匹配用） */
  oldLineNumber?: number | null;
  /** 新侧行号（回退匹配用） */
  newLineNumber?: number | null;
  /** 原 Unified 行列表中的索引（保底回退映射） */
  unifiedRowIndex: number;
  /** 视口顶部在锚点行内的像素偏移 */
  offsetWithinRow: number;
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

export const SAFE_HEX_COLOR_RE = /^#[0-9a-fA-F]{3,8}$/;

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

export function isReadonlyTokenMap(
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

/** 最小可滚动容器契约（同时兼容浏览器 HTMLDivElement 与测试内存节点） */
export interface ScrollTopHost {
  scrollTop: number;
}

/** Diff 视图程序化滚动回声守卫状态（12A.3 P1-02） */
export interface ProgrammaticScrollGuard {
  /** 待消费的程序化 scroll 回声对应的容器实际接受值（含浏览器夹紧后的值；null 表示无挂起回声） */
  pendingEchoTop: number | null;
  /** 正在执行程序化写入 scrollTop 的重入标记 */
  applying: boolean;
  /** 本次写入期间是否已在同步重入阶段消费掉回声 */
  consumedSyncEcho: boolean;
}

/** 程序化滚动应用结果 */
export interface ApplyProgrammaticScrollResult {
  /** 是否执行了有效写入并实际改变了容器 scrollTop */
  readonly changed: boolean;
  /** 写入后容器实际接受的 scrollTop（可能已被浏览器夹紧） */
  readonly acceptedTop: number;
}

/** 创建新的程序化滚动回声守卫 */
export function createProgrammaticScrollGuard(): ProgrammaticScrollGuard {
  return {
    pendingEchoTop: null,
    applying: false,
    consumedSyncEcho: false,
  };
}

/** 清空守卫中的待消费回声状态（用于切文件/切基准/容器卸载重绑） */
export function resetProgrammaticScrollGuard(guard: ProgrammaticScrollGuard): void {
  guard.pendingEchoTop = null;
  guard.applying = false;
  guard.consumedSyncEcho = false;
}

/**
 * 向滚动容器执行程序化 scrollTop 写入，并读取写入后容器实际接受的值登记回声匹配：
 * - 若容器已被浏览器夹紧，记录实际夹紧后的 `acceptedTop`，确保后续异步 scroll 回声不会覆盖原始逻辑锚点；
 * - 若写入前后容器实际 `scrollTop` 变化不足 0.5px，不挂起冗余回声标记，避免误吞后续真实用户滚动。
 */
export function applyProgrammaticScrollTop(
  guard: ProgrammaticScrollGuard,
  host: ScrollTopHost,
  requestedTop: number,
): ApplyProgrammaticScrollResult {
  const normalizedTarget =
    Number.isFinite(requestedTop) && requestedTop > 0 ? requestedTop : 0;
  const prevTop = Number.isFinite(host.scrollTop) ? host.scrollTop : 0;

  if (Math.abs(prevTop - normalizedTarget) < 0.5) {
    guard.pendingEchoTop = null;
    return { changed: false, acceptedTop: prevTop };
  }

  guard.applying = true;
  guard.consumedSyncEcho = false;
  try {
    host.scrollTop = normalizedTarget;
  } finally {
    guard.applying = false;
  }

  const acceptedTop = Number.isFinite(host.scrollTop) ? host.scrollTop : 0;
  const changed = Math.abs(acceptedTop - prevTop) >= 0.5;
  if (changed && !guard.consumedSyncEcho) {
    guard.pendingEchoTop = acceptedTop;
  } else {
    guard.pendingEchoTop = null;
  }

  return { changed, acceptedTop };
}

/**
 * 判断本次 scroll 事件是否为程序化滚动回声：
 * - 返回 `true` 表示程序化回声，应忽略该事件并保留原始逻辑锚点；
 * - 返回 `false` 表示真实用户滚动，自动清除旧回声标记。
 */
export function consumeProgrammaticScrollEcho(
  guard: ProgrammaticScrollGuard,
  observedScrollTop: number,
): boolean {
  if (guard.applying) {
    guard.consumedSyncEcho = true;
    return true;
  }
  if (
    guard.pendingEchoTop !== null &&
    Math.abs(observedScrollTop - guard.pendingEchoTop) < 1
  ) {
    guard.pendingEchoTop = null;
    return true;
  }
  guard.pendingEchoTop = null;
  return false;
}
