// 纯内存 CSS 层叠解析与桌面布局几何校验辅助（不引入外部依赖，用于 P1-01 / P2-03 / P2-04 / P2-07 / P2-11 布局回归与内存故障注入反向校验）

/** 布局评估视口与容器尺寸上下文 */
export interface CssCascadeContext {
  /** 当前窗口视口宽度（像素，如 1280 或 900） */
  viewportWidth: number;
  /** 可选容器查询宽度映射（键为 container-name，值为容器可用宽） */
  containerWidths?: Readonly<Record<string, number>>;
}

/** 层叠解析结果：生效后的自定义变量表与各选择器计算属性表 */
export interface ResolvedCssCascade {
  variables: ReadonlyMap<string, string>;
  rules: ReadonlyMap<string, ReadonlyMap<string, string>>;
  /** 读取并展开 var(...) 后的某选择器某属性值 */
  getProperty(selector: string, prop: string): string | undefined;
  /** 读取并展开 var(...) 后的某选择器全部属性映射 */
  getStyleMap(selector: string): ReadonlyMap<string, string>;
}

/** 提交区（Composer）垂直几何布局与重叠评估结果 */
export interface ComposerVerticalLayoutEvaluation {
  viewportWidth: number;
  composerSlotHeight: number;
  rootAvailableHeight: number;
  rootOverflowY: string;
  formMinHeightPx: number;
  formLayoutHeight: number;
  formContentHeight: number;
  formOverflowY: string;
  formCreatesScrollBoundary: boolean;
  /** 表单内容是否越界覆盖兄弟 .composer-aux-panels（P1-01 核心红线） */
  overlapsAuxPanel: boolean;
  /** 草稿区、选项、Commit 按钮与状态提示是否全部可通过滚动到达 */
  actionDockReachable: boolean;
  /** 提交按钮中心点滚动到位后是否命中自身且位于表单裁剪框内、与辅助区零相交 */
  commitButtonHitsSelf: boolean;
  auxMinHeightPx: number | null;
  auxMaxHeightRaw: string | undefined;
  auxMaxHeightPx: number | null;
  auxEffectiveHeight: number;
  auxOverflowY: string;
  auxHasValidHeight: boolean;
}

/** 工具栏 1280px 单行排版与横向溢出评估结果 */
export interface ToolbarRowLayoutEvaluation {
  viewportWidth: number;
  availableWidth: number;
  summaryWidth: number;
  viewSlotWidth: number;
  actionGroupWidth: number;
  activityWidth: number;
  pullBtnWidth: number;
  pushBtnWidth: number;
  totalRowWidth: number;
  scrollWidth: number;
  clientWidth: number;
  fitsSingleRow: boolean;
}

/** 侧栏分离头 7 位短哈希可见性与宽度评估结果 */
export interface DetachedHeadLayoutEvaluation {
  viewportWidth: number;
  sidebarWidth: number;
  cardInnerWidth: number;
  firstRowWidth: number;
  shortHashWidthPx: number;
  hashVisible: boolean;
  hiddenBySelector: string | null;
  labelFlexShrink: number;
  labelNoWrap: boolean;
  iconHidden: boolean;
  createBtnWraps: boolean;
  shortHashFitsWithoutTruncation: boolean;
}

/** 900px 窄窗 AI 控制区取消失败「重试取消」行高度与滚动可达性评估结果 */
export interface AiControlsVerticalLayoutEvaluation {
  viewportWidth: number;
  slotMaxHeightPx: number;
  appSlotMaxHeightPx: number;
  outerScrollable: boolean;
  retryRowFlexShrink: number;
  errorBannerFlexShrink: number;
  retryRowFinalHeightPx: number;
  errorBannerFinalHeightPx: number;
  retryButtonReachableViaScroll: boolean;
  preservesManualComposerQuota: boolean;
}

/** 从 Svelte 源码提取所有 <style> 块文本，若本身为纯 CSS 则原样返回，并剥离注释 */
export function extractStyleCss(source: string): string {
  const styleBlocks: string[] = [];
  const stylePattern = /<style\b[^>]*>([\s\S]*?)<\/style>/gi;
  let match: RegExpExecArray | null = stylePattern.exec(source);
  while (match !== null) {
    styleBlocks.push(match[1]);
    match = stylePattern.exec(source);
  }
  const rawCss = styleBlocks.length > 0 ? styleBlocks.join('\n') : source;
  return rawCss.replace(/\/\*[\s\S]*?\*\//g, '');
}

/** 规范化选择器空白（保留语义空格，去除首尾与多余换行） */
function normalizeSelector(selector: string): string {
  return selector.replace(/\s+/g, ' ').trim();
}

/** 拆解一段 CSS 声明体为 [prop, value] 列表 */
function parseDeclarations(body: string): Array<[string, string]> {
  const result: Array<[string, string]> = [];
  const parts = body.split(';');
  for (const part of parts) {
    const trimmed = part.trim();
    if (trimmed.length === 0) {
      continue;
    }
    const colonIdx = trimmed.indexOf(':');
    if (colonIdx <= 0) {
      continue;
    }
    const prop = trimmed.slice(0, colonIdx).trim();
    const val = trimmed.slice(colonIdx + 1).trim();
    if (prop.length > 0 && val.length > 0) {
      result.push([prop, val]);
    }
  }
  return result;
}

/** 判断 @media 条件在指定视口宽度下是否命中（忽略暗色主题媒体查询，避免覆盖亮色基础布局） */
function matchesMediaCondition(condition: string, viewportWidth: number): boolean {
  const normalized = condition.replace(/\s+/g, ' ').trim();
  if (normalized.includes('prefers-color-scheme')) {
    return false;
  }
  const maxWidthMatch = /\(\s*max-width\s*:\s*(\d+(?:\.\d+)?)px\s*\)/i.exec(normalized);
  if (maxWidthMatch) {
    return viewportWidth <= Number(maxWidthMatch[1]);
  }
  const minWidthMatch = /\(\s*min-width\s*:\s*(\d+(?:\.\d+)?)px\s*\)/i.exec(normalized);
  if (minWidthMatch) {
    return viewportWidth >= Number(minWidthMatch[1]);
  }
  return false;
}

/** 判断 @container 条件在指定容器宽度映射下是否命中 */
function matchesContainerCondition(
  condition: string,
  containerWidths: Readonly<Record<string, number>> | undefined,
): boolean {
  if (!containerWidths) {
    return false;
  }
  const normalized = condition.replace(/\s+/g, ' ').trim();
  const maxWidthMatch =
    /^(?:([a-zA-Z0-9_-]+)\s+)?\(\s*max-width\s*:\s*(\d+(?:\.\d+)?)px\s*\)$/i.exec(
      normalized,
    );
  if (maxWidthMatch) {
    const name = maxWidthMatch[1];
    const limit = Number(maxWidthMatch[2]);
    const actualWidth = name ? containerWidths[name] : Object.values(containerWidths)[0];
    return typeof actualWidth === 'number' && actualWidth <= limit;
  }
  return false;
}

/** 递归解析 CSS 块结构并按源码先后顺序层叠变量与选择器属性 */
function walkCssText(
  css: string,
  ctx: CssCascadeContext,
  variables: Map<string, string>,
  rules: Map<string, Map<string, string>>,
): void {
  let cursor = 0;
  const len = css.length;

  while (cursor < len) {
    while (cursor < len && /\s/.test(css[cursor])) {
      cursor += 1;
    }
    if (cursor >= len) {
      break;
    }

    // 跳过顶层无块语句（如 @import "tailwindcss";）
    const nextSemi = css.indexOf(';', cursor);
    const nextBrace = css.indexOf('{', cursor);
    if (nextBrace === -1) {
      break;
    }
    if (nextSemi !== -1 && nextSemi < nextBrace) {
      cursor = nextSemi + 1;
      continue;
    }

    const prelude = css.slice(cursor, nextBrace).trim();
    // 匹配成对的大括号体
    let depth = 0;
    let closeBrace = -1;
    for (let i = nextBrace; i < len; i += 1) {
      const ch = css[i];
      if (ch === '{') {
        depth += 1;
      } else if (ch === '}') {
        depth -= 1;
        if (depth === 0) {
          closeBrace = i;
          break;
        }
      }
    }
    if (closeBrace === -1) {
      break;
    }

    const innerBody = css.slice(nextBrace + 1, closeBrace);
    cursor = closeBrace + 1;

    if (prelude.startsWith('@media')) {
      const cond = prelude.slice('@media'.length).trim();
      if (matchesMediaCondition(cond, ctx.viewportWidth)) {
        walkCssText(innerBody, ctx, variables, rules);
      }
      continue;
    }

    if (prelude.startsWith('@container')) {
      const cond = prelude.slice('@container'.length).trim();
      if (matchesContainerCondition(cond, ctx.containerWidths)) {
        walkCssText(innerBody, ctx, variables, rules);
      }
      continue;
    }

    if (prelude.startsWith('@')) {
      continue;
    }

    const declarations = parseDeclarations(innerBody);
    const selectors = prelude.split(',').map(normalizeSelector).filter((s) => s.length > 0);
    for (const selector of selectors) {
      // 跳过仅作用于显式暗色主题的变量块，避免覆盖亮色基线
      if (selector.includes('[data-theme="dark"]')) {
        continue;
      }
      let styleMap = rules.get(selector);
      if (!styleMap) {
        styleMap = new Map<string, string>();
        rules.set(selector, styleMap);
      }
      for (const [prop, val] of declarations) {
        styleMap.set(prop, val);
        if (prop.startsWith('--')) {
          variables.set(prop, val);
        }
      }
    }
  }
}

/** 递归展开 CSS 值中的 var(--token, fallback) 引用 */
export function resolveCssVariables(
  rawValue: string,
  variables: ReadonlyMap<string, string>,
  maxDepth = 8,
): string {
  let current = rawValue.trim();
  for (let depth = 0; depth < maxDepth; depth += 1) {
    if (!current.includes('var(')) {
      break;
    }
    const next = current.replace(
      /var\(\s*(--[a-zA-Z0-9_-]+)\s*(?:,\s*([^)]+))?\)/g,
      (_full, tokenName: string, fallback?: string) => {
        const resolved = variables.get(tokenName);
        if (resolved !== undefined) {
          return resolved.trim();
        }
        return fallback !== undefined ? fallback.trim() : '';
      },
    );
    if (next === current) {
      break;
    }
    current = next;
  }
  return current.trim();
}

/** 层叠解析多个 CSS / Svelte 源码文本，生成指定视口与容器宽度下的计算样式表 */
export function resolveCssCascade(
  sources: readonly string[],
  ctx: CssCascadeContext,
): ResolvedCssCascade {
  const variables = new Map<string, string>();
  const rules = new Map<string, Map<string, string>>();
  for (const src of sources) {
    walkCssText(extractStyleCss(src), ctx, variables, rules);
  }

  const getStyleMap = (selector: string): ReadonlyMap<string, string> => {
    const normalized = normalizeSelector(selector);
    const rawMap = rules.get(normalized);
    const resolved = new Map<string, string>();
    if (!rawMap) {
      return resolved;
    }
    for (const [prop, val] of rawMap.entries()) {
      resolved.set(prop, resolveCssVariables(val, variables));
    }
    return resolved;
  };

  const getProperty = (selector: string, prop: string): string | undefined => {
    const map = getStyleMap(selector);
    return map.get(prop);
  };

  return {
    variables,
    rules,
    getProperty,
    getStyleMap,
  };
}

/** 将纯像素值（含 0 / 0px / 12.5px）解析为数值，非像素返回 null */
export function parseCssPx(value: string | undefined): number | null {
  if (value === undefined) {
    return null;
  }
  const trimmed = value.trim();
  if (trimmed === '0') {
    return 0;
  }
  const match = /^(-?\d+(?:\.\d+)?)px$/i.exec(trimmed);
  return match ? Number(match[1]) : null;
}

/** 将百分比值（如 36% / 0%）解析为 0..1 比例，非百分比返回 null */
export function parseCssPercent(value: string | undefined): number | null {
  if (value === undefined) {
    return null;
  }
  const trimmed = value.trim();
  const match = /^(-?\d+(?:\.\d+)?)%$/.exec(trimmed);
  return match ? Number(match[1]) / 100 : null;
}

/** 从计算样式映射中提取最终生效的 flex-shrink 数值（兼容简写 flex 与独立 flex-shrink） */
export function parseEffectiveFlexShrink(
  styleMap: ReadonlyMap<string, string>,
): number {
  const explicitShrink = styleMap.get('flex-shrink');
  if (explicitShrink !== undefined) {
    const num = Number(explicitShrink);
    if (Number.isFinite(num)) {
      return num;
    }
  }
  const flexShorthand = styleMap.get('flex');
  if (flexShorthand !== undefined) {
    const parts = flexShorthand.trim().split(/\s+/);
    if (parts[0] === 'none') {
      return 0;
    }
    if (parts.length >= 2) {
      const shrinkNum = Number(parts[1]);
      if (Number.isFinite(shrinkNum)) {
        return shrinkNum;
      }
    }
  }
  return 1;
}

/** 从计算样式提取单轴 overflow 值（按 overflow-y / overflow 优先级） */
function readOverflowAxis(
  styleMap: ReadonlyMap<string, string>,
  axis: 'x' | 'y',
): string {
  const axisProp = styleMap.get(axis === 'y' ? 'overflow-y' : 'overflow-x');
  if (axisProp !== undefined) {
    return axisProp.trim();
  }
  const shorthand = styleMap.get('overflow');
  if (shorthand !== undefined) {
    const tokens = shorthand.trim().split(/\s+/);
    if (axis === 'y') {
      return tokens[1] ?? tokens[0] ?? 'visible';
    }
    return tokens[0] ?? 'visible';
  }
  return 'visible';
}

/** 按规则检查元素是否被 CSS 隐藏（display: none / visibility: hidden / opacity: 0 / 零尺寸裁剪） */
function isHiddenByStyleMap(styleMap: ReadonlyMap<string, string>): boolean {
  const display = styleMap.get('display');
  if (display === 'none') {
    return true;
  }
  const visibility = styleMap.get('visibility');
  if (visibility === 'hidden' || visibility === 'collapse') {
    return true;
  }
  const opacity = styleMap.get('opacity');
  if (opacity !== undefined && Number(opacity) === 0) {
    return true;
  }
  const maxWidthPx = parseCssPx(styleMap.get('max-width'));
  if (maxWidthPx !== null && maxWidthPx <= 0) {
    return true;
  }
  const widthPx = parseCssPx(styleMap.get('width'));
  if (widthPx !== null && widthPx <= 0) {
    return true;
  }
  return false;
}

/**
 * 评估 Working Copy 提交区在最小提交区高度（216px）、中栏 280px、AI 预览 + Hook 提示 + --no-verify 共存时的垂直几何布局与重叠情况（P1-01 / P2-07）
 */
export function evaluateComposerVerticalLayout(params: {
  appCss: string;
  composerSrc: string;
  formFieldsSrc: string;
  viewportWidth: number;
  composerSlotHeight?: number;
  aiBarHeight?: number;
  hasAiPreview?: boolean;
  hasHookPanel?: boolean;
  hasNoVerifyNote?: boolean;
  hasStatusNote?: boolean;
}): ComposerVerticalLayoutEvaluation {
  const composerSlotHeight = params.composerSlotHeight ?? 216;
  const aiBarHeight = params.aiBarHeight ?? 36;
  const hasAuxPanels = (params.hasAiPreview ?? true) || (params.hasHookPanel ?? true);
  const hasNoVerifyNote = params.hasNoVerifyNote ?? true;
  const hasStatusNote = params.hasStatusNote ?? true;

  const cascade = resolveCssCascade(
    [params.appCss, params.composerSrc, params.formFieldsSrc],
    { viewportWidth: params.viewportWidth },
  );

  const rootStyle = cascade.getStyleMap('.composer-root');
  const formStyle = cascade.getStyleMap('.composer-form');
  const scrollBodyStyle = cascade.getStyleMap('.composer-scroll-body');
  const auxStyle = cascade.getStyleMap('.composer-aux-panels');

  const padY = parseCssPx(cascade.variables.get('--wc-composer-pad-y')) ?? 6;
  const gap = parseCssPx(cascade.variables.get('--wc-composer-gap')) ?? 6;
  const rootAvailableHeight = Math.max(0, composerSlotHeight - aiBarHeight - padY * 2);
  const rootOverflowY = readOverflowAxis(rootStyle, 'y');

  const auxMinHeightPx = parseCssPx(auxStyle.get('min-height'));
  const auxMaxHeightRaw = auxStyle.get('max-height');
  const auxMaxPct = parseCssPercent(auxMaxHeightRaw);
  const auxMaxPxDirect = parseCssPx(auxMaxHeightRaw);
  const auxMaxHeightPx =
    auxMaxPxDirect !== null
      ? auxMaxPxDirect
      : auxMaxPct !== null
        ? Math.round(rootAvailableHeight * auxMaxPct)
        : null;
  const auxOverflowY = readOverflowAxis(auxStyle, 'y');
  const auxDisplay = auxStyle.get('display');

  // 计算辅助面板实际分配高度：min-height 优先于 max-height；若两者均被破坏为 0 则实际高度塌陷为 0
  let auxEffectiveHeight = 0;
  if (hasAuxPanels && auxDisplay !== 'none') {
    const naturalAuxContentHeight = 168;
    let capped = naturalAuxContentHeight;
    if (auxMaxHeightPx !== null) {
      capped = Math.min(capped, Math.max(0, auxMaxHeightPx));
    }
    if (auxMinHeightPx !== null) {
      capped = Math.max(capped, Math.max(0, auxMinHeightPx));
    }
    auxEffectiveHeight = capped;
  }

  const auxHasValidHeight =
    !hasAuxPanels ||
    (auxDisplay !== 'none' &&
      auxMinHeightPx !== null &&
      auxMinHeightPx >= 72 &&
      (auxMaxHeightPx === null || auxMaxHeightPx > 0) &&
      auxEffectiveHeight >= 72 &&
      (auxOverflowY === 'auto' || auxOverflowY === 'scroll'));

  const scrollBodyMinHeightPx =
    parseCssPx(scrollBodyStyle.get('min-height')) ?? 48;
  // 280px 中栏下操作栏真实内容高度：顶部分隔与留白(11) + 两行提交选项(33) + 提交按钮行与间距(31) + 状态提示(25) + --no-verify 多行说明(42)
  const actionDockHeight =
    11 + 33 + 31 + (hasStatusNote ? 25 : 0) + (hasNoVerifyNote ? 42 : 0);
  const formContentHeight = scrollBodyMinHeightPx + gap + actionDockHeight;
  const formMinHeightPx = parseCssPx(formStyle.get('min-height')) ?? 0;
  const remainingForForm = Math.max(
    0,
    rootAvailableHeight - (hasAuxPanels ? auxEffectiveHeight + gap : 0),
  );
  const formLayoutHeight = Math.max(formMinHeightPx, remainingForForm);

  const formOverflowY = readOverflowAxis(formStyle, 'y');
  const formCreatesScrollBoundary =
    formOverflowY === 'auto' || formOverflowY === 'scroll';
  const formClipsHidden =
    formOverflowY === 'hidden' || formOverflowY === 'clip';

  const formTop = padY;
  const formBottom = formTop + formLayoutHeight;
  const auxTop = formBottom + gap;

  // 若表单内容高于其布局盒且未建立溢出裁剪/滚动边界，则向下溢出绘制到兄弟 .composer-aux-panels 上造成重叠
  const formPaintBottom =
    formCreatesScrollBoundary || formClipsHidden
      ? formBottom
      : formTop + Math.max(formLayoutHeight, formContentHeight);
  const overlapsAuxPanel = hasAuxPanels && formPaintBottom > auxTop;

  // 若内容超出表单布局高度，只有具备 overflow-y: auto|scroll 才保证操作栏按钮与状态提示可滚动到达
  const needsFormScroll = formContentHeight > formLayoutHeight;
  const actionDockReachable = !needsFormScroll || formCreatesScrollBoundary;

  // 校验滚动到位后提交按钮中心点是否落在表单裁剪区域内且不与辅助区重叠
  const commitButtonHitsSelf =
    !overlapsAuxPanel &&
    actionDockReachable &&
    formLayoutHeight >= 116 &&
    (rootOverflowY === 'auto' || rootOverflowY === 'scroll');

  return {
    viewportWidth: params.viewportWidth,
    composerSlotHeight,
    rootAvailableHeight,
    rootOverflowY,
    formMinHeightPx,
    formLayoutHeight,
    formContentHeight,
    formOverflowY,
    formCreatesScrollBoundary,
    overlapsAuxPanel,
    actionDockReachable,
    commitButtonHitsSelf,
    auxMinHeightPx,
    auxMaxHeightRaw,
    auxMaxHeightPx,
    auxEffectiveHeight,
    auxOverflowY,
    auxHasValidHeight,
  };
}

/** 估算等宽徽标文本在 11px 字体下的显示宽度 */
function estimateMonoBadgeWidth(text: string): number {
  let width = 0;
  for (const ch of text) {
    width += ch.charCodeAt(0) > 127 ? 11 : 6.8;
  }
  return Math.ceil(width);
}

/**
 * 评估完整主工具栏在 1280px 常规宽窗（含 History 长引用 + 双向多位同步差值）下的单行宽度与溢出情况（P2-03 / P2-07）
 */
export function evaluateToolbarRowLayout(params: {
  appCss: string;
  toolbarSrc: string;
  actionGroupSrc: string;
  pullSplitSrc: string;
  pushSrc: string;
  activityToggleSrc: string;
  viewportWidth?: number;
  pullBadgeText: string;
  pushBadgeText: string;
  hasHistoryRefPill?: boolean;
}): ToolbarRowLayoutEvaluation {
  const viewportWidth = params.viewportWidth ?? 1280;
  const cascade = resolveCssCascade(
    [
      params.appCss,
      params.toolbarSrc,
      params.actionGroupSrc,
      params.pullSplitSrc,
      params.pushSrc,
      params.activityToggleSrc,
    ],
    { viewportWidth },
  );

  const padX = parseCssPx(cascade.variables.get('--toolbar-pad-x')) ?? 8;
  const gap = parseCssPx(cascade.variables.get('--toolbar-gap')) ?? 4;
  const groupGap = parseCssPx(cascade.variables.get('--toolbar-group-gap')) ?? 4;
  const btnPadX = parseCssPx(cascade.variables.get('--toolbar-btn-pad-x')) ?? 6;
  const iconSize = parseCssPx(cascade.variables.get('--toolbar-icon-size')) ?? 13;
  const repoMax = parseCssPx(cascade.variables.get('--toolbar-repo-max-width')) ?? 108;
  const headMax = parseCssPx(cascade.variables.get('--toolbar-head-max-width')) ?? 116;
  const branchMax = parseCssPx(cascade.variables.get('--toolbar-branch-max-width')) ?? 100;
  const trackingCompactMax =
    parseCssPx(cascade.variables.get('--toolbar-tracking-compact-max-width')) ?? 124;
  const pillMax = parseCssPx(cascade.variables.get('--toolbar-pill-max-width')) ?? 88;
  const availableWidth = viewportWidth - padX * 2;

  const collapsibleLabelHidden =
    cascade.getProperty('.toolbar-btn-label-collapsible', 'display') === 'none';
  const strategyChipHidden =
    cascade.getProperty('.sync-strategy-chip', 'display') === 'none';
  const idleLabelHidden =
    cascade.getProperty('.activity-idle-label', 'display') === 'none';

  const summaryWidth = repoMax + groupGap + headMax;
  const viewTabsWidth = 208;
  const viewSlotWidth =
    viewTabsWidth + ((params.hasHistoryRefPill ?? true) ? groupGap + pillMax : 0);

  const openRepoBtnWidth = collapsibleLabelHidden
    ? iconSize + btnPadX * 2 + 2
    : iconSize + 4 + 58 + btnPadX * 2 + 2;
  const refreshBtnWidth = collapsibleLabelHidden
    ? iconSize + btnPadX * 2 + 2
    : iconSize + 4 + 44 + btnPadX * 2 + 2;
  const fetchBtnWidth = iconSize + 4 + 30 + btnPadX * 2 + 2;
  const pullBadgeExtra =
    params.pullBadgeText.trim().length > 0
      ? 4 + estimateMonoBadgeWidth(params.pullBadgeText.trim())
      : 0;
  const pullChipExtra = strategyChipHidden ? 0 : 4 + 38;
  const pullBtnWidth =
    iconSize + 4 + 22 + pullChipExtra + pullBadgeExtra + btnPadX * 2 + 2 + 20;

  const pushBadgeStyle = cascade.getStyleMap('.push-ahead-badge');
  const pushBadgePadRaw = pushBadgeStyle.get('padding') ?? '0 2px';
  const pushBadgePadParts = pushBadgePadRaw.split(/\s+/);
  const pushBadgePadX = parseCssPx(pushBadgePadParts[1] ?? pushBadgePadParts[0]) ?? 2;
  const pushBadgeExtra =
    params.pushBadgeText.trim().length > 0
      ? 4 + estimateMonoBadgeWidth(params.pushBadgeText.trim()) + pushBadgePadX * 2
      : 0;
  const pushBtnWidth = iconSize + 4 + 26 + pushBadgeExtra + btnPadX * 2 + 2;
  const stashBtnWidth = 32 + btnPadX * 2 + 2;

  const intrinsicActionGroupWidth =
    openRepoBtnWidth +
    refreshBtnWidth +
    branchMax +
    1 +
    trackingCompactMax +
    fetchBtnWidth +
    pullBtnWidth +
    pushBtnWidth +
    stashBtnWidth +
    groupGap * 8;

  // 若 .toolbar-action-group 或 .toolbar-m11c-controls 声明了显式 width / min-width（例如故障注入 width: 1400px），必须计入实际布局宽
  const actionGroupStyle = cascade.getStyleMap('.toolbar-action-group');
  const m11cControlsStyle = cascade.getStyleMap('.toolbar-m11c-controls');
  const explicitGroupWidth = Math.max(
    parseCssPx(actionGroupStyle.get('width')) ?? 0,
    parseCssPx(actionGroupStyle.get('min-width')) ?? 0,
    parseCssPx(m11cControlsStyle.get('width')) ?? 0,
    parseCssPx(m11cControlsStyle.get('min-width')) ?? 0,
  );
  const actionGroupWidth = Math.max(intrinsicActionGroupWidth, explicitGroupWidth);

  const activityWidth =
    iconSize + 4 + 42 + (idleLabelHidden ? 0 : 4 + 22) + btnPadX * 2 + 2;

  const totalRowWidth =
    summaryWidth + 1 + viewSlotWidth + 1 + actionGroupWidth + activityWidth + gap * 5;
  const scrollWidth = Math.max(availableWidth, totalRowWidth, actionGroupWidth);

  return {
    viewportWidth,
    availableWidth,
    summaryWidth,
    viewSlotWidth,
    actionGroupWidth,
    activityWidth,
    pullBtnWidth,
    pushBtnWidth,
    totalRowWidth,
    scrollWidth,
    clientWidth: availableWidth,
    fitsSingleRow: totalRowWidth <= availableWidth && scrollWidth <= availableWidth,
  };
}

/**
 * 评估侧栏 160px 窄栏下分离头 7 位短哈希的真实可见性与不截断宽度（P2-04 / P2-07）
 */
export function evaluateDetachedHeadLayout(params: {
  appCss: string;
  detachedHeadSrc: string;
  viewportWidth: number;
  sidebarWidth?: number;
  shortHash?: string;
  isDirty?: boolean;
}): DetachedHeadLayoutEvaluation {
  const sidebarWidth = params.sidebarWidth ?? 160;
  const shortHash = params.shortHash ?? '37f69d5';
  const isDirty = params.isDirty ?? true;

  // 先在当前视口下读取侧栏树水平 padding，从而得出准确的 @container 宽度
  const preCascade = resolveCssCascade([params.appCss], {
    viewportWidth: params.viewportWidth,
  });
  const treePadX = parseCssPx(preCascade.variables.get('--sidebar-tree-pad-x')) ?? 8;
  const containerWidth = Math.max(0, sidebarWidth - treePadX * 2);

  const cascade = resolveCssCascade([params.appCss, params.detachedHeadSrc], {
    viewportWidth: params.viewportWidth,
    containerWidths: { 'sidebar-detached-head': containerWidth },
  });

  // 逐级检查分离头卡片到短哈希文本节点的全部祖先，任意一级隐藏即检出不可见
  const ancestorChain = [
    '.detached-head-host',
    '.detached-head-card',
    '.detached-head-trigger',
    '.detached-head-label',
  ] as const;

  let hiddenBySelector: string | null = null;
  for (const selector of ancestorChain) {
    const map = cascade.getStyleMap(selector);
    if (isHiddenByStyleMap(map)) {
      hiddenBySelector = selector;
      break;
    }
  }

  const cardStyle = cascade.getStyleMap('.detached-head-card');
  const iconStyle = cascade.getStyleMap('.detached-head-icon');
  const labelStyle = cascade.getStyleMap('.detached-head-label');

  const iconHidden = iconStyle.get('display') === 'none';
  const createBtnWraps = cardStyle.get('flex-wrap') === 'wrap';
  const labelFlexShrink = parseEffectiveFlexShrink(labelStyle);
  const labelNoWrap = labelStyle.get('white-space') === 'nowrap';
  const shortHashWidthPx = estimateMonoBadgeWidth(shortHash);

  const cardPadEnd =
    parseCssPx(cascade.variables.get('--sidebar-detached-card-pad-end')) ?? 4;
  const cardInnerWidth = Math.max(0, containerWidth - 2 - 4 - cardPadEnd);
  const innerGap =
    parseCssPx(cascade.variables.get('--sidebar-row-inner-gap')) ?? 4;

  // 计算第一行实际需求宽度：图标(若可见) + 「分离头」徽标 + 7 位短哈希 + 脏标记(若存在) + 触发器留白 + 建分支按钮(若未换行)
  const iconWidth = iconHidden ? 0 : 13 + innerGap;
  const pillWidth = 39;
  const dirtyWidth = isDirty ? innerGap + 12 : 0;
  const createBtnWidth = createBtnWraps ? 0 : innerGap + 44;
  const firstRowWidth =
    iconWidth + pillWidth + innerGap + shortHashWidthPx + dirtyWidth + 4 + createBtnWidth;

  const hashVisible = hiddenBySelector === null;
  const shortHashFitsWithoutTruncation =
    hashVisible &&
    labelFlexShrink === 0 &&
    labelNoWrap &&
    firstRowWidth <= cardInnerWidth;

  return {
    viewportWidth: params.viewportWidth,
    sidebarWidth,
    cardInnerWidth,
    firstRowWidth,
    shortHashWidthPx,
    hashVisible,
    hiddenBySelector,
    labelFlexShrink,
    labelNoWrap,
    iconHidden,
    createBtnWraps,
    shortHashFitsWithoutTruncation,
  };
}

/**
 * 评估 900px 窄窗下 AI 控制区在 cancel_failed（按钮栏 + 独立状态行 + 取消说明 + 含「重试取消」错误行共存）时的 Flex 高度分配与可达性（P2-11 / P1-03）
 */
export function evaluateAiControlsVerticalLayout(params: {
  appCss: string;
  aiControlsSrc: string;
  appSvelteSrc: string;
  viewportWidth?: number;
}): AiControlsVerticalLayoutEvaluation {
  const viewportWidth = params.viewportWidth ?? 900;
  const cascade = resolveCssCascade(
    [params.appCss, params.appSvelteSrc, params.aiControlsSrc],
    { viewportWidth },
  );

  const appSlotStyle = cascade.getStyleMap('.composer-ai-slot');
  const rootStyle = cascade.getStyleMap('.ai-controls');
  const barStyle = cascade.getStyleMap('.ai-controls-bar');
  const statusStyle = cascade.getStyleMap('.ai-controls-status');
  const hintStyle = cascade.getStyleMap('.ai-hint');
  const hintRowStyle = cascade.getStyleMap('.ai-hint-row');
  const errorBannerStyle = cascade.getStyleMap('.ai-error-banner');

  const appSlotMaxHeightPx = parseCssPx(appSlotStyle.get('max-height')) ?? 0;
  const slotMaxHeightPx = parseCssPx(rootStyle.get('max-height')) ?? 0;
  const outerOverflowY = readOverflowAxis(rootStyle, 'y');
  const outerScrollable = outerOverflowY === 'auto' || outerOverflowY === 'scroll';

  const padY = parseCssPx(cascade.variables.get('--wc-ai-bar-pad-y')) ?? 3;
  const gap = parseCssPx(cascade.variables.get('--space-1')) ?? 4;
  const innerAvailable = Math.max(0, slotMaxHeightPx - padY * 2 - 2);

  // 按真实 CSS Flexbox 规范：若子项设置非 visible 的 overflow，则 min-height: auto 退化为 0，Flex 收缩时会压扁至仅剩内边距
  const simulateFlexColumn = (
    items: Array<{
      naturalHeight: number;
      styleMap: ReadonlyMap<string, string>;
    }>,
  ): number[] => {
    const totalNatural =
      items.reduce((sum, item) => sum + item.naturalHeight, 0) +
      gap * Math.max(0, items.length - 1);
    const overflow = Math.max(0, totalNatural - innerAvailable);
    if (overflow <= 0) {
      return items.map((item) => item.naturalHeight);
    }
    const shrinkWeights = items.map((item) => {
      const shrink = parseEffectiveFlexShrink(item.styleMap);
      const itemOverflowY = readOverflowAxis(item.styleMap, 'y');
      const explicitMinHeight = parseCssPx(item.styleMap.get('min-height'));
      // 非 visible overflow 且无非零 min-height 时，CSS Flexbox 允许收缩到仅剩 padding（约 8px）
      const canCollapse =
        shrink > 0 &&
        (itemOverflowY !== 'visible' || (explicitMinHeight !== null && explicitMinHeight === 0));
      return {
        shrink,
        canCollapse,
        minFloor:
          explicitMinHeight !== null
            ? explicitMinHeight
            : canCollapse
              ? 8
              : item.naturalHeight,
      };
    });

    const totalWeighted = shrinkWeights.reduce(
      (sum, entry, idx) =>
        sum + (entry.shrink > 0 && entry.minFloor < items[idx].naturalHeight ? entry.shrink * items[idx].naturalHeight : 0),
      0,
    );

    return items.map((item, idx) => {
      const entry = shrinkWeights[idx];
      if (entry.shrink <= 0 || totalWeighted <= 0 || entry.minFloor >= item.naturalHeight) {
        return item.naturalHeight;
      }
      const share = (overflow * (entry.shrink * item.naturalHeight)) / totalWeighted;
      return Math.max(entry.minFloor, Math.round(item.naturalHeight - share));
    });
  };

  // cancel_failed 共存场景：按钮栏(30) + 独立状态行(22) + 取消说明(36) + 含「重试取消」错误行(36)
  const cancelFailedHeights = simulateFlexColumn([
    { naturalHeight: 30, styleMap: barStyle },
    { naturalHeight: 22, styleMap: statusStyle },
    { naturalHeight: 36, styleMap: hintStyle },
    { naturalHeight: 36, styleMap: hintRowStyle },
  ]);
  const retryRowFinalHeightPx = cancelFailedHeights[3];

  // 长错误横幅场景：按钮栏(30) + 独立状态行(22) + 错误横幅(60)
  const errorHeights = simulateFlexColumn([
    { naturalHeight: 30, styleMap: barStyle },
    { naturalHeight: 22, styleMap: statusStyle },
    { naturalHeight: 60, styleMap: errorBannerStyle },
  ]);
  const errorBannerFinalHeightPx = errorHeights[2];

  const retryRowFlexShrink = parseEffectiveFlexShrink(hintRowStyle);
  const errorBannerFlexShrink = parseEffectiveFlexShrink(errorBannerStyle);
  const expectedCap = viewportWidth <= 960 ? 84 : 96;
  const preservesManualComposerQuota =
    appSlotMaxHeightPx > 0 &&
    appSlotMaxHeightPx <= expectedCap &&
    slotMaxHeightPx > 0 &&
    slotMaxHeightPx <= expectedCap &&
    outerScrollable;

  return {
    viewportWidth,
    slotMaxHeightPx,
    appSlotMaxHeightPx,
    outerScrollable,
    retryRowFlexShrink,
    errorBannerFlexShrink,
    retryRowFinalHeightPx,
    errorBannerFinalHeightPx,
    retryButtonReachableViaScroll:
      outerScrollable && retryRowFlexShrink === 0 && retryRowFinalHeightPx >= 22,
    preservesManualComposerQuota,
  };
}
