// Split Diff 独立单列跨屏文本选区模型（12A.3 P1-04）：
// - 严格按列（left / right）锁定选区，杜绝同列拖选多行时把另一列代码混入选区；
// - 独立保存起止对齐行索引与字符偏移，即使起始行因虚拟滚动被卸载出 DOM，完整选区仍无损保留；
// - 复制时直接基于 AlignedDiffRow[] 行模型生成纯单列文本（跳过空占位与 Hunk/分片头，同逻辑行超长续片无缝拼接）；
// - 仅服务于阅读与复制，不包含任何 M2 行级 Patch 操作。

import type { AlignedCodeCell, AlignedDiffRow } from './alignedRows';
import { DEFAULT_DIFF_TAB_SIZE, isFullWidthCodePoint, isZeroWidthCodePoint } from './splitHorizontalMetrics';
import type { HighlightedToken } from './shiki.worker';

/** Split 视图列方向 */
export type SplitColumnSide = 'left' | 'right';

/** 选区端点：锁定在稳定的逻辑行键 lineKey 与字符偏移上，rowIndex 仅为当前对齐行数组的派生映射 */
export interface SplitSelectionPoint {
  /** 稳定的逻辑行唯一键（来自 AlignedCodeCell.lineKey，不随前置分片展开或对齐行重排错位） */
  readonly lineKey: string;
  /** 当前对齐行模型中的派生下标（对齐行重建时由 lineKey 重新解析） */
  readonly rowIndex: number;
  /** 该行内容中的 UTF-16 字符偏移 */
  readonly charOffset: number;
}

/** 独立选区状态：严格限定单一列，记录拖选起点（anchor）与终点（focus） */
export interface SplitSelectionRange {
  readonly side: SplitColumnSide;
  readonly anchor: SplitSelectionPoint;
  readonly focus: SplitSelectionPoint;
}

/** 按阅读顺序归一化后的选区（满足 start <= end） */
export interface NormalizedSplitSelection {
  readonly side: SplitColumnSide;
  readonly start: SplitSelectionPoint;
  readonly end: SplitSelectionPoint;
}

/** 单行内的选中字符区间（半开区间 [startOffset, endOffset)） */
export interface RowCharSelectionRange {
  readonly startOffset: number;
  readonly endOffset: number;
}

/** 带选区标记的纯文本渲染分段 */
export interface PlainSelectionSegment {
  readonly text: string;
  readonly selected: boolean;
}

/** 带选区标记的高亮 Token 渲染分段 */
export interface HighlightedSelectionSegment {
  readonly token: HighlightedToken;
  readonly text: string;
  readonly selected: boolean;
  readonly keySuffix: string;
}

function clampOffset(offset: number, maxLen: number): number {
  if (!Number.isFinite(offset) || offset <= 0) {
    return 0;
  }
  if (offset >= maxLen) {
    return maxLen;
  }
  return Math.floor(offset);
}

const AMBIGUOUS_LINE_KEY = -1;

interface SideLineKeyIndex {
  readonly left: Map<string, number>;
  readonly right: Map<string, number>;
}

/** 按不可变对齐行数组实例缓存单列 lineKey -> 唯一行下标映射，兼顾 O(1) 查询与重复标识检测 */
const lineKeyIndexCache = new WeakMap<readonly AlignedDiffRow[], SideLineKeyIndex>();

function buildSideLineKeyIndex(rows: readonly AlignedDiffRow[]): SideLineKeyIndex {
  const left = new Map<string, number>();
  const right = new Map<string, number>();
  for (let i = 0; i < rows.length; i += 1) {
    const row = rows[i];
    if (row.kind !== 'pair') {
      continue;
    }
    if (row.left.kind === 'code') {
      const key = row.left.lineKey;
      left.set(key, left.has(key) ? AMBIGUOUS_LINE_KEY : i);
    }
    if (row.right.kind === 'code') {
      const key = row.right.lineKey;
      right.set(key, right.has(key) ? AMBIGUOUS_LINE_KEY : i);
    }
  }
  return { left, right };
}

/** 安全读取对齐行在指定列上的真实代码单元格（非代码行或空占位均返回 null） */
export function getCodeCellAtRow(
  rows: readonly AlignedDiffRow[],
  rowIndex: number,
  side: SplitColumnSide,
): AlignedCodeCell | null {
  if (rowIndex < 0 || rowIndex >= rows.length) {
    return null;
  }
  const row = rows[rowIndex];
  if (row.kind !== 'pair') {
    return null;
  }
  const cell = side === 'left' ? row.left : row.right;
  return cell.kind === 'code' ? cell : null;
}

/** 按稳定 `(side, lineKey)` 在对齐行列表中唯一定位行下标与代码单元格（行被移除或标识不唯一时返回 null） */
export function findUniqueCodeCellByLineKey(
  rows: readonly AlignedDiffRow[],
  side: SplitColumnSide,
  lineKey: string,
): { readonly rowIndex: number; readonly cell: AlignedCodeCell } | null {
  if (rows.length === 0 || lineKey.length === 0) {
    return null;
  }
  let index = lineKeyIndexCache.get(rows);
  if (index === undefined) {
    index = buildSideLineKeyIndex(rows);
    lineKeyIndexCache.set(rows, index);
  }
  const sideMap = side === 'left' ? index.left : index.right;
  let matchedIndex = sideMap.get(lineKey);
  if (matchedIndex === undefined || matchedIndex === AMBIGUOUS_LINE_KEY) {
    return null;
  }
  // 校验缓存位置与当前单元格一致，避免外部意外原地修改数组导致读到过期映射
  let cell = getCodeCellAtRow(rows, matchedIndex, side);
  if (cell === null || cell.lineKey !== lineKey) {
    index = buildSideLineKeyIndex(rows);
    lineKeyIndexCache.set(rows, index);
    matchedIndex = (side === 'left' ? index.left : index.right).get(lineKey);
    if (matchedIndex === undefined || matchedIndex === AMBIGUOUS_LINE_KEY) {
      return null;
    }
    cell = getCodeCellAtRow(rows, matchedIndex, side);
    if (cell === null || cell.lineKey !== lineKey) {
      return null;
    }
  }
  return { rowIndex: matchedIndex, cell };
}

/**
 * 对齐行模型重建（如展开前置分片）后按稳定 `lineKey` 重新定位选区端点：
 * - 两端点在所属列均唯一命中时，同步更新最新 `rowIndex` 并夹紧 `charOffset`；
 * - 任一端点被移除或 `lineKey` 不唯一时返回 `null` 以清空选区，防止静默指向错误代码。
 */
export function reconcileSplitSelection(
  rows: readonly AlignedDiffRow[],
  selection: SplitSelectionRange | null,
): SplitSelectionRange | null {
  if (selection === null || rows.length === 0) {
    return null;
  }
  const anchorMatch = findUniqueCodeCellByLineKey(rows, selection.side, selection.anchor.lineKey);
  const focusMatch = findUniqueCodeCellByLineKey(rows, selection.side, selection.focus.lineKey);
  if (anchorMatch === null || focusMatch === null) {
    return null;
  }
  const nextAnchorOffset = clampOffset(
    selection.anchor.charOffset,
    anchorMatch.cell.line.content.length,
  );
  const nextFocusOffset = clampOffset(
    selection.focus.charOffset,
    focusMatch.cell.line.content.length,
  );
  if (
    anchorMatch.rowIndex === selection.anchor.rowIndex &&
    nextAnchorOffset === selection.anchor.charOffset &&
    focusMatch.rowIndex === selection.focus.rowIndex &&
    nextFocusOffset === selection.focus.charOffset
  ) {
    return selection;
  }
  return {
    side: selection.side,
    anchor: {
      lineKey: anchorMatch.cell.lineKey,
      rowIndex: anchorMatch.rowIndex,
      charOffset: nextAnchorOffset,
    },
    focus: {
      lineKey: focusMatch.cell.lineKey,
      rowIndex: focusMatch.rowIndex,
      charOffset: nextFocusOffset,
    },
  };
}

/** 构造单列初始选区（仅允许从拥有唯一 lineKey 的真实代码单元格起选，空占位行或非代码行返回 null） */
export function createSplitSelection(
  rows: readonly AlignedDiffRow[],
  side: SplitColumnSide,
  rowIndex: number,
  charOffset: number,
): SplitSelectionRange | null {
  const cell = getCodeCellAtRow(rows, rowIndex, side);
  if (cell === null || findUniqueCodeCellByLineKey(rows, side, cell.lineKey) === null) {
    return null;
  }
  const clamped = clampOffset(charOffset, cell.line.content.length);
  const point: SplitSelectionPoint = {
    lineKey: cell.lineKey,
    rowIndex,
    charOffset: clamped,
  };
  return {
    side,
    anchor: point,
    focus: point,
  };
}

/** 在单行真实代码单元格内构造带稳定 lineKey 的范围选区（用于双击选词、三击选行） */
export function createSplitSelectionRange(
  rows: readonly AlignedDiffRow[],
  side: SplitColumnSide,
  rowIndex: number,
  startOffset: number,
  endOffset: number,
): SplitSelectionRange | null {
  const cell = getCodeCellAtRow(rows, rowIndex, side);
  if (cell === null || findUniqueCodeCellByLineKey(rows, side, cell.lineKey) === null) {
    return null;
  }
  const maxLen = cell.line.content.length;
  return {
    side,
    anchor: {
      lineKey: cell.lineKey,
      rowIndex,
      charOffset: clampOffset(startOffset, maxLen),
    },
    focus: {
      lineKey: cell.lineKey,
      rowIndex,
      charOffset: clampOffset(endOffset, maxLen),
    },
  };
}

/**
 * 保持选区所属列与起始锚点不变，将终点延伸到新的对齐行与字符偏移：
 * - 始终先按稳定 `lineKey` 对齐当前选区，再定位目标行；
 * - 若目标行在该列为非代码行或空占位，自动收敛到拖选方向上最近一条同列有效代码行的行尾或行首，
 *   确保终点同样绑定稳定 `lineKey`，复制时只收录该列真实代码；
 * - 确保跨屏拖选离开起始虚拟窗口后，anchor 始终保持原值不被丢失。
 */
export function extendSplitSelection(
  rows: readonly AlignedDiffRow[],
  current: SplitSelectionRange,
  targetRowIndex: number,
  targetCharOffset: number,
): SplitSelectionRange {
  if (rows.length === 0) {
    return current;
  }
  const reconciled = reconcileSplitSelection(rows, current);
  if (reconciled === null) {
    return current;
  }

  const clampedRow = Math.min(rows.length - 1, Math.max(0, Math.floor(targetRowIndex)));
  const directCell = getCodeCellAtRow(rows, clampedRow, reconciled.side);
  let resolvedPoint: SplitSelectionPoint | null = null;

  if (
    directCell !== null &&
    findUniqueCodeCellByLineKey(rows, reconciled.side, directCell.lineKey) !== null
  ) {
    resolvedPoint = {
      lineKey: directCell.lineKey,
      rowIndex: clampedRow,
      charOffset: clampOffset(targetCharOffset, directCell.line.content.length),
    };
  } else if (clampedRow >= reconciled.anchor.rowIndex) {
    // 向下跨过空占位或 Hunk/分片头时，收敛到目标行上方最近的同列真实代码行行尾
    for (let i = clampedRow - 1; i >= reconciled.anchor.rowIndex; i -= 1) {
      const candidate = getCodeCellAtRow(rows, i, reconciled.side);
      if (
        candidate !== null &&
        findUniqueCodeCellByLineKey(rows, reconciled.side, candidate.lineKey) !== null
      ) {
        resolvedPoint = {
          lineKey: candidate.lineKey,
          rowIndex: i,
          charOffset: candidate.line.content.length,
        };
        break;
      }
    }
  } else {
    // 向上跨过空占位或 Hunk/分片头时，收敛到目标行下方最近的同列真实代码行行首
    for (let i = clampedRow + 1; i <= reconciled.anchor.rowIndex; i += 1) {
      const candidate = getCodeCellAtRow(rows, i, reconciled.side);
      if (
        candidate !== null &&
        findUniqueCodeCellByLineKey(rows, reconciled.side, candidate.lineKey) !== null
      ) {
        resolvedPoint = {
          lineKey: candidate.lineKey,
          rowIndex: i,
          charOffset: 0,
        };
        break;
      }
    }
  }

  const nextFocus = resolvedPoint ?? reconciled.anchor;
  if (
    reconciled.focus.lineKey === nextFocus.lineKey &&
    reconciled.focus.rowIndex === nextFocus.rowIndex &&
    reconciled.focus.charOffset === nextFocus.charOffset
  ) {
    return reconciled;
  }

  return {
    side: reconciled.side,
    anchor: reconciled.anchor,
    focus: nextFocus,
  };
}

/** 将正/反向选区归一化为满足 start <= end 的有序选区 */
export function normalizeSplitSelection(
  selection: SplitSelectionRange,
): NormalizedSplitSelection {
  const { anchor, focus } = selection;
  const isForward =
    anchor.rowIndex < focus.rowIndex ||
    (anchor.rowIndex === focus.rowIndex && anchor.charOffset <= focus.charOffset);
  return isForward
    ? { side: selection.side, start: anchor, end: focus }
    : { side: selection.side, start: focus, end: anchor };
}

/** 判断选区是否折叠为空（未选中任何字符） */
export function isSplitSelectionCollapsed(
  selection: SplitSelectionRange | null,
): boolean {
  if (selection === null) {
    return true;
  }
  return (
    selection.anchor.lineKey === selection.focus.lineKey &&
    selection.anchor.rowIndex === selection.focus.rowIndex &&
    selection.anchor.charOffset === selection.focus.charOffset
  );
}

/** 计算指定对齐行在指定列中的选中字符区间（未命中、端点失效或空占位返回 null） */
export function resolveRowSelectionRange(
  rows: readonly AlignedDiffRow[],
  selection: SplitSelectionRange | null,
  rowIndex: number,
  side: SplitColumnSide,
): RowCharSelectionRange | null {
  const reconciled = reconcileSplitSelection(rows, selection);
  if (reconciled === null || reconciled.side !== side || isSplitSelectionCollapsed(reconciled)) {
    return null;
  }
  const cell = getCodeCellAtRow(rows, rowIndex, side);
  if (cell === null) {
    return null;
  }

  const normalized = normalizeSplitSelection(reconciled);
  if (rowIndex < normalized.start.rowIndex || rowIndex > normalized.end.rowIndex) {
    return null;
  }

  const len = cell.line.content.length;
  const startOffset =
    rowIndex === normalized.start.rowIndex
      ? clampOffset(normalized.start.charOffset, len)
      : 0;
  const endOffset =
    rowIndex === normalized.end.rowIndex
      ? clampOffset(normalized.end.charOffset, len)
      : len;

  if (startOffset >= endOffset) {
    // 选区跨过多行且该行为空行时，仍允许返回空区间以标识整行被跨过；单行零长度不返回
    if (len === 0 && normalized.start.rowIndex < normalized.end.rowIndex) {
      return { startOffset: 0, endOffset: 0 };
    }
    return null;
  }

  return { startOffset, endOffset };
}

/** 判断两个已收集代码单元格是否属于同一逻辑行的连续超长行续片 */
function isContinuationOfCollectedCell(
  prev: AlignedCodeCell,
  next: AlignedCodeCell,
): boolean {
  if (!next.isContinuation) {
    return false;
  }
  return (
    prev.hunkId === next.hunkId &&
    prev.line.kind === next.line.kind &&
    prev.line.oldLineNumber === next.line.oldLineNumber &&
    prev.line.newLineNumber === next.line.newLineNumber
  );
}

/**
 * 依据独立选区与完整对齐行模型生成纯单列复制文本：
 * - 严格只读取 `selection.side` 列的真实代码单元格，绝不混入另一列代码、行号或前缀符号；
 * - 即使起始行 DOM 节点已因虚拟滚动卸载，仍直接从全量 `rows` 准确重建完整文本；
 * - 同一超长逻辑行的连续续片之间无缝拼接，不插入虚假换行。
 */
export function extractSelectedSplitText(
  rows: readonly AlignedDiffRow[],
  selection: SplitSelectionRange | null,
): string {
  const reconciled = reconcileSplitSelection(rows, selection);
  if (reconciled === null || isSplitSelectionCollapsed(reconciled) || rows.length === 0) {
    return '';
  }

  const normalized = normalizeSplitSelection(reconciled);
  const startRow = Math.max(0, normalized.start.rowIndex);
  const endRow = Math.min(rows.length - 1, normalized.end.rowIndex);
  if (startRow > endRow) {
    return '';
  }

  const parts: string[] = [];
  let prevCollectedCell: AlignedCodeCell | null = null;

  for (let idx = startRow; idx <= endRow; idx += 1) {
    const cell = getCodeCellAtRow(rows, idx, normalized.side);
    if (cell === null) {
      continue;
    }
    const content = cell.line.content;
    const sliceStart =
      idx === normalized.start.rowIndex
        ? clampOffset(normalized.start.charOffset, content.length)
        : 0;
    const sliceEnd =
      idx === normalized.end.rowIndex
        ? clampOffset(normalized.end.charOffset, content.length)
        : content.length;

    // 同一行且切片为空直接跳过
    if (startRow === endRow && sliceStart >= sliceEnd) {
      continue;
    }

    const fragment = content.slice(sliceStart, sliceEnd);
    if (
      prevCollectedCell !== null &&
      isContinuationOfCollectedCell(prevCollectedCell, cell)
    ) {
      // 超长单行续片无缝拼接回同一逻辑行
      parts[parts.length - 1] += fragment;
    } else {
      parts.push(fragment);
    }
    prevCollectedCell = cell;
  }

  return parts.join('\n');
}

/** 按选区范围切分纯文本行，供选中态高亮渲染 */
export function slicePlainTextWithSelection(
  content: string,
  range: RowCharSelectionRange | null,
): PlainSelectionSegment[] {
  if (range === null || range.startOffset >= range.endOffset) {
    return [{ text: content, selected: false }];
  }
  const segments: PlainSelectionSegment[] = [];
  if (range.startOffset > 0) {
    segments.push({ text: content.slice(0, range.startOffset), selected: false });
  }
  segments.push({ text: content.slice(range.startOffset, range.endOffset), selected: true });
  if (range.endOffset < content.length) {
    segments.push({ text: content.slice(range.endOffset), selected: false });
  }
  return segments;
}

/** 按选区范围切分 Shiki 高亮 Token 序列，保持语法色同时叠加单列选区高亮 */
export function sliceTokensWithSelection(
  tokens: readonly HighlightedToken[],
  range: RowCharSelectionRange | null,
): HighlightedSelectionSegment[] {
  if (range === null || range.startOffset >= range.endOffset) {
    return tokens.map((token, idx) => ({
      token,
      text: token.content,
      selected: false,
      keySuffix: `${idx}:0`,
    }));
  }

  const result: HighlightedSelectionSegment[] = [];
  let cursor = 0;

  for (let idx = 0; idx < tokens.length; idx += 1) {
    const token = tokens[idx];
    const tokenLen = token.content.length;
    const tokenStart = cursor;
    const tokenEnd = cursor + tokenLen;
    cursor = tokenEnd;

    if (tokenEnd <= range.startOffset || tokenStart >= range.endOffset) {
      result.push({
        token,
        text: token.content,
        selected: false,
        keySuffix: `${idx}:u`,
      });
      continue;
    }

    const selStartInToken = Math.max(0, range.startOffset - tokenStart);
    const selEndInToken = Math.min(tokenLen, range.endOffset - tokenStart);

    if (selStartInToken > 0) {
      result.push({
        token,
        text: token.content.slice(0, selStartInToken),
        selected: false,
        keySuffix: `${idx}:pre`,
      });
    }
    if (selEndInToken > selStartInToken) {
      result.push({
        token,
        text: token.content.slice(selStartInToken, selEndInToken),
        selected: true,
        keySuffix: `${idx}:sel`,
      });
    }
    if (selEndInToken < tokenLen) {
      result.push({
        token,
        text: token.content.slice(selEndInToken),
        selected: false,
        keySuffix: `${idx}:post`,
      });
    }
  }

  return result;
}

/**
 * 在不支持原生 caretPositionFromPoint 的宿主环境或指针落在行尾空白区时，
 * 按指针相对代码内容左边界的水平距离与等宽列宽估算 UTF-16 字符偏移。
 */
export function estimateCharOffsetFromHorizontalPx(
  content: string,
  relativeContentPx: number,
  chWidthPx: number,
  tabSize: number = DEFAULT_DIFF_TAB_SIZE,
): number {
  if (!Number.isFinite(relativeContentPx) || relativeContentPx <= 0 || content.length === 0) {
    return 0;
  }
  const safeChPx = Number.isFinite(chWidthPx) && chWidthPx > 0 ? chWidthPx : 7.2;
  const safeTabSize =
    Number.isFinite(tabSize) && tabSize >= 1 ? Math.floor(tabSize) : DEFAULT_DIFF_TAB_SIZE;

  let accPx = 0;
  let col = 0;
  let utf16Index = 0;

  for (const ch of content) {
    let charCols = 0;
    if (ch === '\t') {
      charCols = safeTabSize - (col % safeTabSize);
    } else {
      const cp = ch.codePointAt(0);
      if (cp !== undefined && !isZeroWidthCodePoint(cp)) {
        charCols = isFullWidthCodePoint(cp) ? 2 : 1;
      }
    }
    const charPx = charCols * safeChPx;
    if (relativeContentPx < accPx + charPx / 2) {
      return utf16Index;
    }
    accPx += charPx;
    col += charCols;
    utf16Index += ch.length;
  }

  return content.length;
}

/** 估算双击命中偏移所在的单词边界（用于双击选词交互） */
export function resolveWordBoundsAtOffset(
  content: string,
  offset: number,
): RowCharSelectionRange {
  if (content.length === 0) {
    return { startOffset: 0, endOffset: 0 };
  }
  const idx = Math.min(content.length - 1, Math.max(0, Math.floor(offset)));
  const isWordChar = (ch: string): boolean => /[\w\u4e00-\u9fff]/.test(ch);
  const targetIsWord = isWordChar(content[idx]);
  let start = idx;
  while (start > 0 && isWordChar(content[start - 1]) === targetIsWord) {
    start -= 1;
  }
  let end = idx + 1;
  while (end < content.length && isWordChar(content[end]) === targetIsWord) {
    end += 1;
  }
  return { startOffset: start, endOffset: end };
}

/** 计算某个 DOM 子节点及内部偏移在 codeEl 完整文本中的累计 UTF-16 字符偏移（未命中返回 null） */
function computeOffsetInsideCodeElement(
  codeEl: Node,
  targetNode: Node,
  targetOffset: number,
): number | null {
  let acc = 0;
  let found = false;

  const walk = (node: Node): void => {
    if (found) {
      return;
    }
    if (node === targetNode) {
      if (node.nodeType === 3) {
        const textLen = node.textContent?.length ?? 0;
        acc += Math.min(Math.max(0, targetOffset), textLen);
        found = true;
        return;
      }
      const children = node.childNodes;
      const limit = Math.min(Math.max(0, targetOffset), children.length);
      for (let i = 0; i < limit; i += 1) {
        acc += children[i].textContent?.length ?? 0;
      }
      found = true;
      return;
    }
    if (node.nodeType === 3) {
      acc += node.textContent?.length ?? 0;
      return;
    }
    const children = node.childNodes;
    for (let i = 0; i < children.length; i += 1) {
      walk(children[i]);
      if (found) {
        return;
      }
    }
  };

  walk(codeEl);
  return found ? acc : null;
}

/** 尝试通过浏览器原生 caret API 将视口坐标解析为代码节点内的字符偏移 */
function tryResolveCaretOffsetFromDocument(
  codeEl: Element | null,
  clientX: number,
  clientY: number,
): number | null {
  if (codeEl === null || typeof document === 'undefined') {
    return null;
  }
  const caretPosFn: unknown = Reflect.get(document, 'caretPositionFromPoint');
  if (typeof caretPosFn === 'function') {
    const pos: unknown = caretPosFn.call(document, clientX, clientY);
    if (pos !== null && typeof pos === 'object') {
      const offsetNode: unknown = Reflect.get(pos, 'offsetNode');
      const offsetVal: unknown = Reflect.get(pos, 'offset');
      if (
        offsetNode !== null &&
        typeof offsetNode === 'object' &&
        typeof offsetVal === 'number' &&
        'nodeType' in offsetNode
      ) {
        const resolved = computeOffsetInsideCodeElement(
          codeEl,
          offsetNode as Node,
          offsetVal,
        );
        if (resolved !== null) {
          return resolved;
        }
      }
    }
  }

  const caretRangeFn: unknown = Reflect.get(document, 'caretRangeFromPoint');
  if (typeof caretRangeFn === 'function') {
    const range: unknown = caretRangeFn.call(document, clientX, clientY);
    if (range !== null && typeof range === 'object') {
      const startContainer: unknown = Reflect.get(range, 'startContainer');
      const startOffset: unknown = Reflect.get(range, 'startOffset');
      if (
        startContainer !== null &&
        typeof startContainer === 'object' &&
        typeof startOffset === 'number' &&
        'nodeType' in startContainer
      ) {
        const resolved = computeOffsetInsideCodeElement(
          codeEl,
          startContainer as Node,
          startOffset,
        );
        if (resolved !== null) {
          return resolved;
        }
      }
    }
  }

  return null;
}

/** 单列代码视口的水平几何边界（供目标行尚未挂载时按列对齐估算字符偏移） */
export interface HorizontalViewportRect {
  readonly left: number;
  readonly width: number;
}

/** 测量代码单元格内 `.split-code-viewport` 的有效水平边界 */
export function measureCodeViewportHorizontalRect(
  cellEl: Element | null,
): HorizontalViewportRect | null {
  if (cellEl === null) {
    return null;
  }
  const viewportEl = cellEl.querySelector('.split-code-viewport') ?? cellEl;
  const rect =
    typeof viewportEl.getBoundingClientRect === 'function'
      ? viewportEl.getBoundingClientRect()
      : null;
  if (rect === null || !Number.isFinite(rect.left) || !Number.isFinite(rect.width) || rect.width <= 0) {
    return null;
  }
  return { left: rect.left, width: rect.width };
}

/** 拖选边缘自动滚动步长计算入参 */
export interface DragAutoScrollInput {
  readonly clientY: number;
  readonly viewportTop: number;
  readonly viewportBottom: number;
  readonly rowHeight: number;
  /** 可选自定义内边缘触发带宽度（像素） */
  readonly edgeZonePx?: number;
}

/**
 * 计算拖选期间指针位于视口上/下边缘带或拖出视口外时的单帧垂直滚动增量（像素）：
 * - 位于安全中部区返回 0；
 * - 靠近或越出上边缘返回负值（向上滚动），靠近或越出下边缘返回正值（向下滚动）。
 */
export function computeDragAutoScrollDelta(input: DragAutoScrollInput): number {
  const { clientY, viewportTop, viewportBottom, rowHeight } = input;
  if (
    !Number.isFinite(clientY) ||
    !Number.isFinite(viewportTop) ||
    !Number.isFinite(viewportBottom) ||
    viewportBottom <= viewportTop
  ) {
    return 0;
  }
  const viewportHeight = viewportBottom - viewportTop;
  const safeRowHeight = Number.isFinite(rowHeight) && rowHeight > 0 ? rowHeight : 22;
  const edgeZone =
    typeof input.edgeZonePx === 'number' &&
    Number.isFinite(input.edgeZonePx) &&
    input.edgeZonePx >= 0
      ? Math.min(input.edgeZonePx, viewportHeight / 2)
      : Math.min(Math.max(16, Math.round(safeRowHeight)), Math.floor(viewportHeight / 4));
  const maxStepPx = Math.max(Math.round(safeRowHeight * 3), 66);
  const minStepPx = Math.max(4, Math.round(safeRowHeight * 0.25));

  const topTriggerY = viewportTop + edgeZone;
  if (clientY < topTriggerY) {
    if (clientY < viewportTop) {
      const outsidePx = viewportTop - clientY;
      return -Math.min(
        maxStepPx,
        Math.max(minStepPx, Math.round(safeRowHeight * 0.6 + outsidePx * 0.75)),
      );
    }
    const ratio = edgeZone > 0 ? (topTriggerY - clientY) / edgeZone : 1;
    return -Math.max(minStepPx, Math.round(safeRowHeight * 0.6 * ratio));
  }

  const bottomTriggerY = viewportBottom - edgeZone;
  if (clientY > bottomTriggerY) {
    if (clientY > viewportBottom) {
      const outsidePx = clientY - viewportBottom;
      return Math.min(
        maxStepPx,
        Math.max(minStepPx, Math.round(safeRowHeight * 0.6 + outsidePx * 0.75)),
      );
    }
    const ratio = edgeZone > 0 ? (clientY - bottomTriggerY) / edgeZone : 1;
    return Math.max(minStepPx, Math.round(safeRowHeight * 0.6 * ratio));
  }

  return 0;
}

/**
 * 将指针坐标解析为单元格代码文本中的 UTF-16 字符偏移：
 * - 优先走浏览器原生 caret API 精确命中当前已挂载目标行的任意高亮 Token；
 * - 目标行尚未挂载时，仅借用同列已挂载单元格或已缓存的列代码视口水平边界估算字符偏移，
 *   绝不直接退回行尾，也不对非目标行调用原生 caret API。
 */
export function resolveCellCharOffsetFromPointer(params: {
  readonly content: string;
  readonly clientX: number | undefined;
  readonly clientY: number | undefined;
  readonly cellEl: Element | null;
  readonly columnFallbackCellEl?: Element | null;
  readonly fallbackViewportRect?: HorizontalViewportRect | null;
  readonly sideScrollLeft: number;
  readonly fallbackEdge: 'start' | 'end';
  readonly fallbackChPx?: number;
  readonly codePaddingLeftPx?: number;
}): number {
  const { content, clientX, clientY, cellEl, sideScrollLeft, fallbackEdge } = params;
  if (content.length === 0) {
    return 0;
  }
  if (
    typeof clientX !== 'number' ||
    !Number.isFinite(clientX)
  ) {
    return fallbackEdge === 'start' ? 0 : content.length;
  }

  const codeEl = cellEl?.querySelector('.split-line-code') ?? null;
  if (typeof clientY === 'number' && Number.isFinite(clientY)) {
    const nativeOffset = tryResolveCaretOffsetFromDocument(codeEl, clientX, clientY);
    if (nativeOffset !== null) {
      return clampOffset(nativeOffset, content.length);
    }
  }

  const rect =
    measureCodeViewportHorizontalRect(cellEl) ??
    measureCodeViewportHorizontalRect(params.columnFallbackCellEl ?? null) ??
    (params.fallbackViewportRect !== undefined &&
    params.fallbackViewportRect !== null &&
    Number.isFinite(params.fallbackViewportRect.left) &&
    Number.isFinite(params.fallbackViewportRect.width) &&
    params.fallbackViewportRect.width > 0
      ? params.fallbackViewportRect
      : null);
  if (rect === null) {
    return fallbackEdge === 'start' ? 0 : content.length;
  }

  const paddingLeft = params.codePaddingLeftPx ?? 8;
  const relativePx = clientX - rect.left + Math.max(0, sideScrollLeft) - paddingLeft;
  if (relativePx <= 0) {
    return 0;
  }
  return estimateCharOffsetFromHorizontalPx(
    content,
    relativePx,
    params.fallbackChPx ?? 7.2,
    DEFAULT_DIFF_TAB_SIZE,
  );
}
