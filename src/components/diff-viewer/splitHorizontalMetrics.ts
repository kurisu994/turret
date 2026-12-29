// Split Diff 长行等宽显示宽度与横向滚动轨道可达性计算模块（12A.3 P1-01）：
// - 按完整 Unicode 码点统计等宽显示列宽（精确区分 CJK/全角双宽、Emoji 双宽、零宽组合字符与 Tab 制表位展开）；
// - 结合行号栏（5ch + 左右内边距 + 边框）、前缀栏（2ch）、代码区左右内边距与垂直滚动条余量计算横向轨道宽度；
// - 保证在 --font-mono 字体体系下，横向滚动到最右端时最长行行尾完整可见，不被代码视口裁切。

/** 代码区默认 Tab 制表位宽度（与 CSS `tab-size: 8` 保持严格一致） */
export const DEFAULT_DIFF_TAB_SIZE = 8;

/** 单侧行号栏（5ch）与前缀栏（2ch）合计的字符列宽 */
export const SPLIT_GUTTER_COLUMNS = 7;

/** 兼顾粗体高亮字形微差与宽字符渲染波动的额外安全列宽余量 */
export const SPLIT_TRACK_SAFETY_COLUMNS = 2;

/** 单侧默认像素级固定间距：行号左右 padding(2*4) + 边框(1) + 代码左右 padding(2*8) + 滚动条安全余量(16) */
export const SPLIT_GUTTER_EXTRA_PX = 9;
export const SPLIT_CODE_PADDING_X_PX = 16;
export const SPLIT_VERTICAL_SCROLLBAR_SAFETY_PX = 16;

/** 判断 Unicode 码点是否为零宽组合/控制/变体选择符（不占等宽显示列） */
export function isZeroWidthCodePoint(codePoint: number): boolean {
  // ASCII 控制字符（Tab 由调用方按制表位单独展开，CR/LF 在单行模型中不占宽度）
  if (codePoint <= 0x1f || (codePoint >= 0x7f && codePoint <= 0x9f)) {
    return true;
  }
  // 零宽空格、零宽连接符、方向控制符与 BOM
  if (
    (codePoint >= 0x200b && codePoint <= 0x200f) ||
    (codePoint >= 0x202a && codePoint <= 0x202e) ||
    (codePoint >= 0x2060 && codePoint <= 0x206f) ||
    codePoint === 0xfeff
  ) {
    return true;
  }
  // 常见 Unicode 组合附加符号区间与变体选择符
  if (
    (codePoint >= 0x0300 && codePoint <= 0x036f) ||
    (codePoint >= 0x1ab0 && codePoint <= 0x1aff) ||
    (codePoint >= 0x1dc0 && codePoint <= 0x1dff) ||
    (codePoint >= 0x20d0 && codePoint <= 0x20ff) ||
    (codePoint >= 0xfe00 && codePoint <= 0xfe0f) ||
    (codePoint >= 0xfe20 && codePoint <= 0xfe2f) ||
    (codePoint >= 0xe0100 && codePoint <= 0xe01ef)
  ) {
    return true;
  }
  return false;
}

/** 判断 Unicode 码点是否属于 East Asian Wide / Fullwidth 或标准双宽 Emoji */
export function isFullWidthCodePoint(codePoint: number): boolean {
  if (codePoint < 0x1100) {
    return false;
  }
  return (
    // Hangul Jamo 声母
    codePoint <= 0x115f ||
    // 尖括号
    codePoint === 0x2329 ||
    codePoint === 0x232a ||
    // CJK 部首、标点、假名、注音、兼容区、扩展 A、基本汉字与彝文（排除 U+303F 半角填充符）
    (codePoint >= 0x2e80 && codePoint <= 0xa4cf && codePoint !== 0x303f) ||
    // Hangul 音节块
    (codePoint >= 0xac00 && codePoint <= 0xd7a3) ||
    // CJK 兼容表意文字
    (codePoint >= 0xf900 && codePoint <= 0xfaff) ||
    // 竖排形式与 CJK 兼容标点/小号变体
    (codePoint >= 0xfe10 && codePoint <= 0xfe19) ||
    (codePoint >= 0xfe30 && codePoint <= 0xfe6f) ||
    // 全角 ASCII 与全角符号
    (codePoint >= 0xff00 && codePoint <= 0xff60) ||
    (codePoint >= 0xffe0 && codePoint <= 0xffe6) ||
    // 常见双宽符号与 Emoji 区块
    (codePoint >= 0x1f300 && codePoint <= 0x1f64f) ||
    (codePoint >= 0x1f680 && codePoint <= 0x1f6ff) ||
    (codePoint >= 0x1f900 && codePoint <= 0x1faff) ||
    // CJK 扩展 B–H 与兼容表意补充
    (codePoint >= 0x20000 && codePoint <= 0x3fffd)
  );
}

/** 计算单个代码行在等宽字体下的实际显示列宽（展开 Tab 并按宽字符双列计数） */
export function measureMonospaceDisplayColumns(
  content: string,
  tabSize: number = DEFAULT_DIFF_TAB_SIZE,
): number {
  if (content.length === 0) {
    return 0;
  }
  const safeTabSize =
    Number.isFinite(tabSize) && tabSize >= 1 ? Math.floor(tabSize) : DEFAULT_DIFF_TAB_SIZE;
  let columns = 0;

  for (const ch of content) {
    if (ch === '\t') {
      columns += safeTabSize - (columns % safeTabSize);
      continue;
    }
    const cp = ch.codePointAt(0);
    if (cp === undefined || isZeroWidthCodePoint(cp)) {
      continue;
    }
    columns += isFullWidthCodePoint(cp) ? 2 : 1;
  }

  return columns;
}

/**
 * 构造单侧横向滚动轨道的精确 CSS width 表达式（依赖所在滚动条容器与代码区共享 `--font-mono` 与 `--font-size-sm`）：
 * - 静态下界 = 最长行显示列宽 + 行号前缀(7ch) + 安全列余量(2ch) + 行号内边距边框 + 代码区左右内边距 + 垂直滚动条安全余量；
 * - 若运行时已实测 DOM 代码内容与视口溢出差值，同步取 `max(..., measuredMinTrackWidthPx)` 兜底。
 */
export function buildSplitTrackWidthCss(
  displayColumns: number,
  measuredMinTrackWidthPx: number = 0,
): string {
  const safeCols = Number.isFinite(displayColumns) && displayColumns > 0
    ? Math.ceil(displayColumns)
    : 0;
  const totalCh = Math.max(
    1,
    safeCols + SPLIT_GUTTER_COLUMNS + SPLIT_TRACK_SAFETY_COLUMNS,
  );
  const calcExpr = `calc(${totalCh}ch + var(--space-1) * 2 + var(--space-2) * 2 + var(--space-hairline) + var(--space-4))`;
  const safeMeasuredPx =
    Number.isFinite(measuredMinTrackWidthPx) && measuredMinTrackWidthPx > 0
      ? Math.ceil(measuredMinTrackWidthPx)
      : 0;
  if (safeMeasuredPx > 0) {
    return `width: max(100%, ${calcExpr}, ${safeMeasuredPx}px);`;
  }
  return `width: max(100%, ${calcExpr});`;
}

/** 根据运行时实测的代码内容宽度、代码可视宽度与横向滚动条容器宽度计算所需最小轨道像素宽度 */
export function computeMeasuredMinTrackWidthPx(params: {
  readonly codeContentWidthPx: number;
  readonly codeViewportWidthPx: number;
  readonly hscrollPaneWidthPx: number;
  readonly extraBufferPx?: number;
}): number {
  const { codeContentWidthPx, codeViewportWidthPx, hscrollPaneWidthPx } = params;
  if (
    !Number.isFinite(codeContentWidthPx) ||
    !Number.isFinite(codeViewportWidthPx) ||
    !Number.isFinite(hscrollPaneWidthPx) ||
    codeViewportWidthPx <= 0 ||
    hscrollPaneWidthPx <= 0
  ) {
    return 0;
  }
  const overflowPx = codeContentWidthPx - codeViewportWidthPx;
  if (overflowPx <= 0) {
    return 0;
  }
  const buffer =
    typeof params.extraBufferPx === 'number' && Number.isFinite(params.extraBufferPx) && params.extraBufferPx > 0
      ? params.extraBufferPx
      : 4;
  return Math.ceil(hscrollPaneWidthPx + overflowPx + buffer);
}

/**
 * 测量当前虚拟窗口内已渲染的某侧代码单元格实际溢出宽度，返回所需的最小横向轨道像素宽：
 * - 使用单属性选择器 `[data-testid="split-cell-code"]` 再按 `data-side` 过滤，同时兼容浏览器 DOM 与测试内存宿主；
 * - 仅在真实内容宽度严格超出代码视口宽度时返回正数，用作字形波动（如宽 CJK 字体/粗体 Token）的运行时像素兜底。
 */
export function measureRenderedSideMinTrackWidthPx(
  viewportRoot: HTMLElement | null,
  side: 'left' | 'right',
  hscrollPane: HTMLElement | null,
): number {
  if (
    viewportRoot === null ||
    hscrollPane === null ||
    typeof viewportRoot.querySelectorAll !== 'function'
  ) {
    return 0;
  }
  const hscrollPaneWidthPx = hscrollPane.clientWidth;
  if (!Number.isFinite(hscrollPaneWidthPx) || hscrollPaneWidthPx <= 0) {
    return 0;
  }

  let maxTrackPx = 0;
  const cells = viewportRoot.querySelectorAll('[data-testid="split-cell-code"]');
  for (const cellNode of cells) {
    if (cellNode.getAttribute('data-side') !== side) {
      continue;
    }
    const codeViewportEl = cellNode.querySelector('.split-code-viewport');
    const codeEl = cellNode.querySelector('.split-line-code');
    if (codeViewportEl === null || codeEl === null) {
      continue;
    }
    const codeViewportWidthPx = codeViewportEl.clientWidth;
    const codeContentWidthPx = codeEl.scrollWidth;
    if (
      Number.isFinite(codeViewportWidthPx) &&
      Number.isFinite(codeContentWidthPx) &&
      codeViewportWidthPx > 0 &&
      codeContentWidthPx > codeViewportWidthPx
    ) {
      const candidate = computeMeasuredMinTrackWidthPx({
        codeContentWidthPx,
        codeViewportWidthPx,
        hscrollPaneWidthPx,
      });
      if (candidate > maxTrackPx) {
        maxTrackPx = candidate;
      }
    }
  }
  return maxTrackPx;
}

/** 横向滚动行尾可达性几何校验入参 */
export interface SplitHorizontalReachabilityInput {
  /** 待校验的代码行文本 */
  readonly content: string;
  /** 单侧列总宽度（即对应 `.split-hscroll-pane` 的可视宽度，像素） */
  readonly paneWidthPx: number;
  /** 等宽字体单个 ASCII 字符宽度 `1ch`（像素） */
  readonly monoChWidthPx: number;
  /** 可选：单个 CJK/全角字符实际像素宽度（缺省为 `2 * monoChWidthPx`） */
  readonly fullWidthCharPx?: number;
  /** 可选：共享垂直滚动条宽度（像素，半侧列实际扣除其一半；缺省 16px 模拟经典滚动条） */
  readonly verticalScrollbarWidthPx?: number;
  /** 可选：Tab 制表位列宽（缺省 8） */
  readonly tabSize?: number;
  /** 可选：行号栏左右 padding + 边框（像素，缺省 9px） */
  readonly gutterExtraPx?: number;
  /** 可选：代码区左右 padding 总和（像素，缺省 16px） */
  readonly codePaddingXPx?: number;
  /** 可选：运行时已实测的最小轨道像素宽（用于验证 DOM 实测兜底路径） */
  readonly measuredMinTrackWidthPx?: number;
}

/** 横向滚动行尾可达性几何校验结果 */
export interface SplitHorizontalReachabilityResult {
  readonly displayColumns: number;
  readonly gutterWidthPx: number;
  readonly codeViewportWidthPx: number;
  readonly actualCodeContentWidthPx: number;
  readonly trackWidthPx: number;
  readonly maxScrollLeftPx: number;
  /** 滚动到最右端（scrollLeft = maxScrollLeftPx）后，行尾右边界相对代码视口左缘的坐标 */
  readonly tailRightEdgeAtMaxScrollPx: number;
  /** 拖到最右端时行尾是否完整落入代码可视区域内 */
  readonly tailVisible: boolean;
}

/** 按与 `buildSplitTrackWidthCss` 完全同源的几何模型计算行尾可达性 */
export function evaluateSplitHorizontalReachability(
  input: SplitHorizontalReachabilityInput,
): SplitHorizontalReachabilityResult {
  const tabSize = input.tabSize ?? DEFAULT_DIFF_TAB_SIZE;
  const chPx = input.monoChWidthPx;
  const widePx = input.fullWidthCharPx ?? chPx * 2;
  const vScrollPx = input.verticalScrollbarWidthPx ?? SPLIT_VERTICAL_SCROLLBAR_SAFETY_PX;
  const gutterExtraPx = input.gutterExtraPx ?? SPLIT_GUTTER_EXTRA_PX;
  const codePadXPx = input.codePaddingXPx ?? SPLIT_CODE_PADDING_X_PX;

  const displayColumns = measureMonospaceDisplayColumns(input.content, tabSize);
  const gutterWidthPx = SPLIT_GUTTER_COLUMNS * chPx + gutterExtraPx;
  const codeViewportWidthPx = Math.max(0, input.paneWidthPx - vScrollPx / 2 - gutterWidthPx);

  // 逐码点精确累加真实文本渲染像素宽度（区分 ASCII、CJK/全角与 Tab 制表位）
  let textAdvancePx = 0;
  let colCursor = 0;
  for (const ch of input.content) {
    if (ch === '\t') {
      const spaces = tabSize - (colCursor % tabSize);
      colCursor += spaces;
      textAdvancePx += spaces * chPx;
      continue;
    }
    const cp = ch.codePointAt(0);
    if (cp === undefined || isZeroWidthCodePoint(cp)) {
      continue;
    }
    if (isFullWidthCodePoint(cp)) {
      colCursor += 2;
      textAdvancePx += widePx;
    } else {
      colCursor += 1;
      textAdvancePx += chPx;
    }
  }
  const actualCodeContentWidthPx = textAdvancePx + codePadXPx;

  // 与 buildSplitTrackWidthCss 同源的轨道像素宽求值
  const estimatedTrackPx =
    (displayColumns + SPLIT_GUTTER_COLUMNS + SPLIT_TRACK_SAFETY_COLUMNS) * chPx +
    gutterExtraPx +
    codePadXPx +
    SPLIT_VERTICAL_SCROLLBAR_SAFETY_PX;
  const measuredPx = input.measuredMinTrackWidthPx ?? 0;
  const trackWidthPx = Math.max(input.paneWidthPx, estimatedTrackPx, measuredPx);
  const maxScrollLeftPx = Math.max(0, trackWidthPx - input.paneWidthPx);
  const tailRightEdgeAtMaxScrollPx = actualCodeContentWidthPx - maxScrollLeftPx;

  return {
    displayColumns,
    gutterWidthPx,
    codeViewportWidthPx,
    actualCodeContentWidthPx,
    trackWidthPx,
    maxScrollLeftPx,
    tailRightEdgeAtMaxScrollPx,
    tailVisible: tailRightEdgeAtMaxScrollPx <= codeViewportWidthPx + 0.001,
  };
}
