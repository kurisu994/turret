// 桌面关键区域静态 CSS 约束校验器（基于真实生产组件 SSR 节点树、完整选择器层叠、变量继承与双轴溢出规范）：
// 重要定位说明（P2-R4-04 / P2-05）：
// 本模块仅对 src/app.css 与各 Svelte 组件 <style> 的真实计算声明执行静态 CSS 约束检查，
// 所有待检节点属性、父子关系与相邻兄弟关系均直接提取自生产组件真实 SSR 渲染结果并沿 parent 自动核验整条祖先链；
// 绝不以硬编码像素模型伪造「真实像素排版」或「真实指针点击命中」结论；实际 WebView 排版与命中需在真实桌面环境中独立验收。

import {
  createStaticStyleEngine,
  findHidingAncestorForNode,
  hasValidPositiveMaxHeightConstraint,
  isNodeInteractiveForNode,
  isZeroLengthConstraint,
  parseCssPercent,
  parseCssPx,
  readComputedFlexGrow,
  readComputedFlexShrink,
  resolveComputedOverflow,
} from './css-static-cascade';
import {
  getAiControlsSsrDomTree,
  getComposerSsrDomTree,
  getDetachedHeadSsrDomTree,
  getToolbarSsrDomTree,
} from './layout-ssr-dom';

export {
  createStaticStyleEngine,
  extractStyleCss,
  hasValidPositiveMaxHeightConstraint,
  matchesContainerQuery,
  matchesMediaQuery,
  parseCssPercent,
  parseCssPx,
  resolveComputedOverflow,
  resolveCssVariables,
  type ComputedStaticStyle,
  type CssEvalContext,
  type CssStyleSource,
  type StaticDomNode,
  type StaticStyleSheetEngine,
} from './css-static-cascade';

/** 提交区（Composer）静态 CSS 约束检查结果（P1-01 / P1-02 / P2-R4-04 / P2-05 / P2-06） */
export interface ComposerStaticCssCheckResult {
  viewportWidth: number;
  rootComputedOverflowY: string;
  rootHasVerticalScrollBoundary: boolean;
  formRawOverflowX: string;
  formRawOverflowY: string;
  formComputedOverflowX: string;
  formComputedOverflowY: string;
  formHasVerticalScrollBoundary: boolean;
  formMinHeightPx: number | null;
  scrollBodyHasVerticalScrollBoundary: boolean;
  scrollBodyMinHeightPx: number | null;
  scrollBodyMaxHeightZero: boolean;
  draftSectionFlexShrink: number;
  bodyExpandedFlexShrink: number;
  actionDockVisible: boolean;
  actionDockInteractive: boolean;
  actionDockFlexShrink: number;
  commitButtonVisible: boolean;
  commitButtonInteractive: boolean;
  auxPanelVisible: boolean;
  auxFlexShrink: number;
  auxMinHeightPx: number | null;
  auxMaxHeightRaw: string | undefined;
  auxMaxHeightZero: boolean;
  auxMaxHeightValid: boolean;
  auxComputedOverflowY: string;
  auxHasValidHeightConstraint: boolean;
  passed: boolean;
  violations: string[];
}

/** 工具栏 1280px / 900px 静态 CSS 约束检查结果（P2-03 / P2-R4-04 / P2-05） */
export interface ToolbarStaticCssCheckResult {
  viewportWidth: number;
  availableViewportWidth: number;
  repoSummaryFlexGrow: number;
  actionGroupMarginLeft: string | undefined;
  actionGroupDeclaredMaxWidthPx: number;
  m11cControlsDeclaredMaxWidthPx: number;
  activityToggleDeclaredMaxWidthPx: number;
  actionGroupVisible: boolean;
  actionGroupInteractive: boolean;
  collapsibleBtnLabelHidden: boolean;
  syncStrategyChipHidden: boolean;
  activityIdleLabelHidden: boolean;
  trackingCompactMaxWidthPx: number | null;
  passed: boolean;
  violations: string[];
}

/** 侧栏分离头 7 位短哈希静态 CSS 约束检查结果（P2-04 / P2-R4-04 / P2-05） */
export interface DetachedHeadStaticCssCheckResult {
  viewportWidth: number;
  sidebarWidth: number;
  containerWidth: number;
  hashVisible: boolean;
  hiddenBySelector: string | null;
  triggerInteractive: boolean;
  labelFlexShrink: number;
  labelNoWrap: boolean;
  labelDeclaredWidthPx: number | null;
  labelDeclaredMaxWidthPx: number | null;
  labelComputedOverflowX: string;
  labelHasDestructiveWidthClip: boolean;
  iconHidden: boolean;
  createBtnWraps: boolean;
  triggerFlexBasis: string | undefined;
  passed: boolean;
  violations: string[];
}

/** AI 控制区（含 900px 窄窗取消失败「重试取消」行）静态 CSS 约束检查结果（P1-03 / P2-11 / P2-R4-04 / P2-05） */
export interface AiControlsStaticCssCheckResult {
  viewportWidth: number;
  aiContainerWidth: number;
  expectedMaxHeightCapPx: number;
  appSlotMaxHeightPx: number | null;
  aiControlsMaxHeightPx: number | null;
  appSlotHasVerticalScroll: boolean;
  aiControlsHasVerticalScroll: boolean;
  retryRowVisible: boolean;
  retryRowInteractive: boolean;
  retryRowFlexShrink: number;
  retryRowMinHeightPx: number | null;
  retryButtonVisible: boolean;
  retryButtonInteractive: boolean;
  errorBannerVisible: boolean;
  errorBannerFlexShrink: number;
  errorBannerMinHeightPx: number | null;
  passed: boolean;
  violations: string[];
}

/**
 * 静态 CSS 约束检查：Working Copy 提交区（Composer + ComposerFormFields + WorkingCopySplit + App.svelte）
 * 直接消费真实 SSR DOM 树并沿 parent 自动核验包含 .composer-slot / .working-copy-composer-slot 在内的整条祖先链：
 * - .composer-root / .composer-form / .composer-scroll-body 均具备纵轴滚动保护（按 CSS Overflow Level 3 双轴规则求值）；
 * - .composer-scroll-body 保留有效最小高度保护且不得被 max-height 压缩至零或过窄（P2-06）；
 * - .composer-action-dock 与提交按钮沿完整祖先链（含 .composer-slot）始终可见、可交互且禁止收缩（P2-05）；
 * - .composer-aux-panels 始终可见、禁止收缩、保留 >= 72px 最小高度、可识别的有效正值 max-height 且独立滚动（P2-06）。
 */
export function checkComposerStaticCssConstraints(params: {
  appCss: string;
  composerSrc: string;
  formFieldsSrc: string;
  viewportWidth: number;
  splitSrc?: string;
  appSvelteSrc?: string;
}): ComposerStaticCssCheckResult {
  const sources = [
    { source: params.appCss },
    ...(params.splitSrc
      ? [{ source: params.splitSrc, componentScope: 'WorkingCopySplit' }]
      : []),
    ...(params.appSvelteSrc
      ? [{ source: params.appSvelteSrc, componentScope: 'App' }]
      : []),
    { source: params.composerSrc, componentScope: 'Composer' },
    { source: params.formFieldsSrc, componentScope: 'ComposerFormFields' },
  ];
  const engine = createStaticStyleEngine(sources, {
    viewportWidth: params.viewportWidth,
    colorScheme: 'light',
  });

  const dom = getComposerSsrDomTree();
  const rootStyle = engine.computeStyle(dom.rootNode);
  const formStyle = engine.computeStyle(dom.formNode);
  const scrollBodyStyle = engine.computeStyle(dom.scrollBodyNode);
  const draftSectionStyle = engine.computeStyle(dom.draftSectionNode);
  const bodyExpandedStyle = engine.computeStyle(dom.bodyExpandedNode);
  const actionDockStyle = engine.computeStyle(dom.actionDockNode);
  const auxStyle = engine.computeStyle(dom.auxPanelsNode);

  const rootOverflow = resolveComputedOverflow(rootStyle);
  const rootHasVerticalScrollBoundary =
    rootOverflow.computedY === 'auto' || rootOverflow.computedY === 'scroll';

  const formOverflow = resolveComputedOverflow(formStyle);
  const formHasVerticalScrollBoundary =
    formOverflow.computedY === 'auto' || formOverflow.computedY === 'scroll';
  const formMinHeightPx = parseCssPx(formStyle.get('min-height'));

  const scrollBodyOverflow = resolveComputedOverflow(scrollBodyStyle);
  const scrollBodyHasVerticalScrollBoundary =
    scrollBodyOverflow.computedY === 'auto' ||
    scrollBodyOverflow.computedY === 'scroll';
  const scrollBodyMinHeightPx = parseCssPx(scrollBodyStyle.get('min-height'));
  const scrollBodyMaxHeightRaw = scrollBodyStyle.get('max-height');
  const scrollBodyMaxHeightZero = isZeroLengthConstraint(scrollBodyMaxHeightRaw);
  const scrollBodyMaxHeightPx = parseCssPx(scrollBodyMaxHeightRaw);

  const draftSectionFlexShrink = readComputedFlexShrink(draftSectionStyle);
  const bodyExpandedFlexShrink = readComputedFlexShrink(bodyExpandedStyle);

  // 沿 parent 自动向上校验整条真实祖先链（含 .working-copy-composer-slot 与 App.svelte 的 .composer-slot，P2-05）
  const actionDockHider = findHidingAncestorForNode(engine, dom.actionDockNode);
  const actionDockVisible = actionDockHider === null;
  const actionDockInteractive = isNodeInteractiveForNode(engine, dom.actionDockNode);
  const actionDockFlexShrink = readComputedFlexShrink(actionDockStyle);

  const commitButtonHider = findHidingAncestorForNode(engine, dom.commitBtnNode);
  const commitButtonVisible = commitButtonHider === null;
  const commitButtonInteractive = isNodeInteractiveForNode(engine, dom.commitBtnNode);

  const auxPanelHider = findHidingAncestorForNode(engine, dom.auxPanelsNode);
  const auxPanelVisible = auxPanelHider === null;
  const auxFlexShrink = readComputedFlexShrink(auxStyle);
  const auxMinHeightPx = parseCssPx(auxStyle.get('min-height'));
  const auxMaxHeightRaw = auxStyle.get('max-height');
  const auxMaxHeightZero = isZeroLengthConstraint(auxMaxHeightRaw);
  const auxMaxHeightValid = hasValidPositiveMaxHeightConstraint(auxMaxHeightRaw);
  const auxOverflow = resolveComputedOverflow(auxStyle);
  const auxHasValidHeightConstraint =
    auxPanelVisible &&
    auxFlexShrink === 0 &&
    auxMinHeightPx !== null &&
    auxMinHeightPx >= 72 &&
    auxMaxHeightValid &&
    !auxMaxHeightZero &&
    (auxOverflow.computedY === 'auto' || auxOverflow.computedY === 'scroll');

  const violations: string[] = [];
  if (!rootHasVerticalScrollBoundary) {
    violations.push(
      `.composer-root 缺少纵轴滚动保护（computed overflow-y=${rootOverflow.computedY}）`,
    );
  }
  if (!formHasVerticalScrollBoundary) {
    violations.push(
      `.composer-form 缺少纵轴滚动保护（computed overflow-y=${formOverflow.computedY}）`,
    );
  }
  const minExpectedFormHeight = params.viewportWidth <= 960 ? 144 : 148;
  if (formMinHeightPx === null || formMinHeightPx < minExpectedFormHeight) {
    violations.push(
      `.composer-form 最小高度不足（实际=${formMinHeightPx ?? '未声明'}px，要求>=${minExpectedFormHeight}px）`,
    );
  }
  if (!scrollBodyHasVerticalScrollBoundary) {
    violations.push(
      `.composer-scroll-body 缺少纵轴滚动保护（computed overflow-y=${scrollBodyOverflow.computedY}）`,
    );
  }
  const minExpectedScrollBodyHeight = params.viewportWidth <= 960 ? 44 : 48;
  if (
    scrollBodyMinHeightPx === null ||
    scrollBodyMinHeightPx < minExpectedScrollBodyHeight
  ) {
    violations.push(
      `.composer-scroll-body 缺少有效最小高度保护（实际=${scrollBodyMinHeightPx ?? '未声明'}px，要求>=${minExpectedScrollBodyHeight}px）`,
    );
  }
  if (
    scrollBodyMaxHeightZero ||
    (scrollBodyMaxHeightPx !== null &&
      scrollBodyMaxHeightPx < minExpectedScrollBodyHeight)
  ) {
    violations.push(
      `.composer-scroll-body 存在破坏性最大高度压缩（max-height=${scrollBodyMaxHeightRaw ?? 'undefined'}）`,
    );
  }
  if (draftSectionFlexShrink !== 0) {
    violations.push(
      `.draft-section 允许收缩（flex-shrink=${draftSectionFlexShrink}）`,
    );
  }
  if (bodyExpandedFlexShrink !== 0) {
    violations.push(
      `.field-group-body-expanded 允许收缩（flex-shrink=${bodyExpandedFlexShrink}）`,
    );
  }
  if (!actionDockVisible) {
    violations.push(
      `.composer-action-dock 被隐藏（隐藏节点：${actionDockHider}），提交操作栏不可见`,
    );
  }
  if (!actionDockInteractive) {
    violations.push(
      '.composer-action-dock 禁用了指针交互（pointer-events: none 或祖先不可见）',
    );
  }
  if (actionDockFlexShrink !== 0) {
    violations.push(
      `.composer-action-dock 允许收缩（flex-shrink=${actionDockFlexShrink}）`,
    );
  }
  if (!commitButtonVisible) {
    violations.push(
      `提交按钮 .composer-btn-primary 不可见（隐藏节点：${commitButtonHider}）`,
    );
  }
  if (!commitButtonInteractive) {
    violations.push(
      '提交按钮 .composer-btn-primary 不可交互（受自身或祖先 pointer-events/隐藏影响）',
    );
  }
  if (!auxHasValidHeightConstraint) {
    violations.push(
      `.composer-aux-panels 静态高度或滚动约束破坏（visible=${auxPanelVisible}, hiddenBy=${auxPanelHider ?? 'none'}, flex-shrink=${auxFlexShrink}, min-height=${auxMinHeightPx ?? 'null'}px, max-height=${auxMaxHeightRaw ?? 'undefined'}, maxHeightValid=${auxMaxHeightValid}, overflow-y=${auxOverflow.computedY}）`,
    );
  }

  return {
    viewportWidth: params.viewportWidth,
    rootComputedOverflowY: rootOverflow.computedY,
    rootHasVerticalScrollBoundary,
    formRawOverflowX: formOverflow.rawX,
    formRawOverflowY: formOverflow.rawY,
    formComputedOverflowX: formOverflow.computedX,
    formComputedOverflowY: formOverflow.computedY,
    formHasVerticalScrollBoundary,
    formMinHeightPx,
    scrollBodyHasVerticalScrollBoundary,
    scrollBodyMinHeightPx,
    scrollBodyMaxHeightZero,
    draftSectionFlexShrink,
    bodyExpandedFlexShrink,
    actionDockVisible,
    actionDockInteractive,
    actionDockFlexShrink,
    commitButtonVisible,
    commitButtonInteractive,
    auxPanelVisible,
    auxFlexShrink,
    auxMinHeightPx,
    auxMaxHeightRaw,
    auxMaxHeightZero,
    auxMaxHeightValid,
    auxComputedOverflowY: auxOverflow.computedY,
    auxHasValidHeightConstraint,
    passed: violations.length === 0,
    violations,
  };
}

/**
 * 静态 CSS 约束检查：主工具栏（Toolbar + ToolbarRepoSummary + ToolbarActionGroup + SyncPullSplitButton + Push + ToolbarActivityToggle）
 * 直接消费真实 Toolbar SSR DOM 树（如真实按钮类 .activity-toggle-btn，绝不把 data-testid 当作类名，P2-05），
 * 仅校验真实样式表中的弹性收缩策略、媒体查询紧凑化规则与显式声明宽度上限（不伪造像素总宽估算）。
 */
export function checkToolbarStaticCssConstraints(params: {
  appCss: string;
  toolbarSrc: string;
  repoSummarySrc: string;
  actionGroupSrc: string;
  pullSplitSrc: string;
  pushSrc: string;
  activityToggleSrc: string;
  viewportWidth?: number;
}): ToolbarStaticCssCheckResult {
  const viewportWidth = params.viewportWidth ?? 1280;
  const engine = createStaticStyleEngine(
    [
      { source: params.appCss },
      { source: params.toolbarSrc, componentScope: 'Toolbar' },
      { source: params.repoSummarySrc, componentScope: 'ToolbarRepoSummary' },
      { source: params.actionGroupSrc, componentScope: 'ToolbarActionGroup' },
      { source: params.pullSplitSrc, componentScope: 'SyncPullSplitButton' },
      { source: params.pushSrc, componentScope: 'Push' },
      {
        source: params.activityToggleSrc,
        componentScope: 'ToolbarActivityToggle',
      },
    ],
    { viewportWidth, colorScheme: 'light' },
  );

  const dom = getToolbarSsrDomTree();
  const rootStyle = engine.computeStyle(dom.toolbarRootNode);
  const padX = parseCssPx(rootStyle.variables.get('--toolbar-pad-x')) ?? 8;
  const availableViewportWidth = Math.max(0, viewportWidth - padX * 2);

  const repoSummaryStyle = engine.computeStyle(dom.repoSummaryNode);
  const actionGroupStyle = engine.computeStyle(dom.actionGroupNode);
  const m11cControlsStyle = engine.computeStyle(dom.m11cControlsNode);
  const collapsibleLabelStyle = engine.computeStyle(dom.collapsibleLabelNode);
  const pullChipStyle = engine.computeStyle(dom.pullStrategyChipNode);
  const activityAreaStyle = engine.computeStyle(dom.activityAreaNode);
  const activityToggleStyle = engine.computeStyle(dom.activityToggleBtnNode);
  const activityIdleStyle = engine.computeStyle(dom.activityIdleLabelNode);

  const repoSummaryFlexGrow = readComputedFlexGrow(repoSummaryStyle);
  const actionGroupMarginLeft = actionGroupStyle.get('margin-left');
  const rootDeclaredMaxWidthPx = Math.max(
    parseCssPx(rootStyle.get('width')) ?? 0,
    parseCssPx(rootStyle.get('min-width')) ?? 0,
  );
  const repoSummaryDeclaredMaxWidthPx = Math.max(
    parseCssPx(repoSummaryStyle.get('width')) ?? 0,
    parseCssPx(repoSummaryStyle.get('min-width')) ?? 0,
  );
  const actionGroupDeclaredMaxWidthPx = Math.max(
    parseCssPx(actionGroupStyle.get('width')) ?? 0,
    parseCssPx(actionGroupStyle.get('min-width')) ?? 0,
  );
  const m11cControlsDeclaredMaxWidthPx = Math.max(
    parseCssPx(m11cControlsStyle.get('width')) ?? 0,
    parseCssPx(m11cControlsStyle.get('min-width')) ?? 0,
  );
  const activityToggleDeclaredMaxWidthPx = Math.max(
    parseCssPx(activityAreaStyle.get('width')) ?? 0,
    parseCssPx(activityAreaStyle.get('min-width')) ?? 0,
    parseCssPx(activityToggleStyle.get('width')) ?? 0,
    parseCssPx(activityToggleStyle.get('min-width')) ?? 0,
  );

  const actionGroupVisible =
    findHidingAncestorForNode(engine, dom.actionGroupNode) === null;
  const actionGroupInteractive = isNodeInteractiveForNode(
    engine,
    dom.actionGroupNode,
  );
  const activityToggleVisible =
    findHidingAncestorForNode(engine, dom.activityToggleBtnNode) === null;
  const activityToggleInteractive = isNodeInteractiveForNode(
    engine,
    dom.activityToggleBtnNode,
  );

  const collapsibleBtnLabelHidden =
    (collapsibleLabelStyle.get('display') ?? '').trim().toLowerCase() === 'none';
  const syncStrategyChipHidden =
    (pullChipStyle.get('display') ?? '').trim().toLowerCase() === 'none';
  const activityIdleLabelHidden =
    (activityIdleStyle.get('display') ?? '').trim().toLowerCase() === 'none';
  const trackingCompactMaxWidthPx = parseCssPx(
    rootStyle.variables.get('--toolbar-tracking-compact-max-width'),
  );

  const violations: string[] = [];
  if (repoSummaryFlexGrow !== 0) {
    violations.push(
      `.toolbar-repo-summary 不应贪婪扩张占用剩余宽（flex-grow=${repoSummaryFlexGrow}）`,
    );
  }
  if (viewportWidth > 960 && actionGroupMarginLeft !== 'auto') {
    violations.push(
      `宽窗下 .toolbar-action-group 应靠右对齐（margin-left=${actionGroupMarginLeft ?? '未声明'}）`,
    );
  }
  if (viewportWidth <= 960 && parseCssPx(actionGroupMarginLeft) !== 0) {
    violations.push(
      `窄窗下 .toolbar-action-group 应恢复左侧对齐（margin-left=${actionGroupMarginLeft ?? '未声明'}）`,
    );
  }
  if (!actionGroupVisible) {
    violations.push('.toolbar-action-group 不可见');
  }
  if (!actionGroupInteractive) {
    violations.push('.toolbar-action-group 不可交互');
  }
  if (!activityToggleVisible || !activityToggleInteractive) {
    violations.push('.activity-toggle-btn 不可见或不可交互');
  }
  if (rootDeclaredMaxWidthPx > viewportWidth) {
    violations.push(
      `.turret-toolbar-root 显式声明宽/最小宽（${rootDeclaredMaxWidthPx}px）超出视口宽（${viewportWidth}px）`,
    );
  }
  if (repoSummaryDeclaredMaxWidthPx > availableViewportWidth) {
    violations.push(
      `.toolbar-repo-summary 显式声明宽/最小宽（${repoSummaryDeclaredMaxWidthPx}px）超出视口可用宽（${availableViewportWidth}px）`,
    );
  }
  if (actionGroupDeclaredMaxWidthPx > availableViewportWidth) {
    violations.push(
      `.toolbar-action-group 显式声明宽/最小宽（${actionGroupDeclaredMaxWidthPx}px）超出视口可用宽（${availableViewportWidth}px）`,
    );
  }
  if (m11cControlsDeclaredMaxWidthPx > availableViewportWidth) {
    violations.push(
      `.toolbar-m11c-controls 显式声明宽/最小宽（${m11cControlsDeclaredMaxWidthPx}px）超出视口可用宽（${availableViewportWidth}px）`,
    );
  }
  if (activityToggleDeclaredMaxWidthPx > availableViewportWidth) {
    violations.push(
      `.activity-toggle-btn 显式声明宽/最小宽（${activityToggleDeclaredMaxWidthPx}px）超出视口可用宽（${availableViewportWidth}px）`,
    );
  }
  if (viewportWidth <= 1320) {
    if (!collapsibleBtnLabelHidden) {
      violations.push('<=1320px 下 .toolbar-btn-label-collapsible 应收敛隐藏');
    }
    if (!syncStrategyChipHidden) {
      violations.push('<=1320px 下 .sync-strategy-chip 应收敛隐藏');
    }
    if (!activityIdleLabelHidden) {
      violations.push('<=1320px 下 .activity-idle-label 应收敛隐藏');
    }
  }
  if (trackingCompactMaxWidthPx === null || trackingCompactMaxWidthPx < 116) {
    violations.push(
      `--toolbar-tracking-compact-max-width 不足以容纳紧凑同步差值（实际=${trackingCompactMaxWidthPx ?? 'null'}px）`,
    );
  }

  return {
    viewportWidth,
    availableViewportWidth,
    repoSummaryFlexGrow,
    actionGroupMarginLeft,
    actionGroupDeclaredMaxWidthPx,
    m11cControlsDeclaredMaxWidthPx,
    activityToggleDeclaredMaxWidthPx,
    actionGroupVisible,
    actionGroupInteractive,
    collapsibleBtnLabelHidden,
    syncStrategyChipHidden,
    activityIdleLabelHidden,
    trackingCompactMaxWidthPx,
    passed: violations.length === 0,
    violations,
  };
}

/** 7 位短哈希（如 37f69d5）在等宽字体下的显式像素裁切保护下限（仅用于拦截 max-width: 1px 等破坏性截断规则） */
const DETACHED_HASH_MIN_UNCLIPPED_PX = 40;

/** 判断显式宽度/最大宽度声明是否会破坏性截断 7 位短哈希（如 max-width: 1px / 0 / 2ch / 1em） */
function isDestructiveHashWidthLimit(raw: string | undefined): boolean {
  if (raw === undefined) {
    return false;
  }
  const trimmed = raw.trim().toLowerCase();
  if (
    trimmed === 'none' ||
    trimmed === 'auto' ||
    trimmed === 'max-content' ||
    trimmed === 'fit-content'
  ) {
    return false;
  }
  const px = parseCssPx(trimmed);
  if (px !== null) {
    return px < DETACHED_HASH_MIN_UNCLIPPED_PX;
  }
  const chMatch = /^(-?\d+(?:\.\d+)?)ch$/.exec(trimmed);
  if (chMatch) {
    return Number(chMatch[1]) < 7;
  }
  const emMatch = /^(-?\d+(?:\.\d+)?)(?:em|rem)$/.exec(trimmed);
  if (emMatch) {
    return Number(emMatch[1]) < 3;
  }
  const pct = parseCssPercent(trimmed);
  if (pct !== null) {
    return pct <= 0;
  }
  return false;
}

/**
 * 静态 CSS 约束检查：侧栏分离头卡片（SidebarDetachedHead.svelte + app.css @container）
 * 直接消费真实 SidebarDetachedHead SSR DOM 树（.detached-head-label 的真实相邻前兄是 .detached-head-badges，P2-05），
 * 沿 parent 自动检查整条祖先链与容器查询变量继承，检测隐藏规则及破坏性宽度裁切。
 */
export function checkDetachedHeadStaticCssConstraints(params: {
  appCss: string;
  detachedHeadSrc: string;
  viewportWidth: number;
  sidebarWidth?: number;
}): DetachedHeadStaticCssCheckResult {
  const sidebarWidth = params.sidebarWidth ?? 160;
  const preEngine = createStaticStyleEngine([{ source: params.appCss }], {
    viewportWidth: params.viewportWidth,
    colorScheme: 'light',
  });
  const preRootStyle = preEngine.computeStyle({ tag: 'html' });
  const treePadX =
    parseCssPx(preRootStyle.variables.get('--sidebar-tree-pad-x')) ?? 8;
  const containerWidth = Math.max(0, sidebarWidth - treePadX * 2);

  const engine = createStaticStyleEngine(
    [
      { source: params.appCss },
      {
        source: params.detachedHeadSrc,
        componentScope: 'SidebarDetachedHead',
      },
    ],
    {
      viewportWidth: params.viewportWidth,
      containerWidths: { 'sidebar-detached-head': containerWidth },
      colorScheme: 'light',
    },
  );

  const dom = getDetachedHeadSsrDomTree();
  const hiddenBySelector = findHidingAncestorForNode(engine, dom.labelNode);
  const hashVisible = hiddenBySelector === null;
  const triggerInteractive = isNodeInteractiveForNode(engine, dom.triggerNode);

  const cardStyle = engine.computeStyle(dom.cardNode);
  const triggerStyle = engine.computeStyle(dom.triggerNode);
  const iconStyle = engine.computeStyle(dom.iconNode);
  const labelStyle = engine.computeStyle(dom.labelNode);

  const labelFlexShrink = readComputedFlexShrink(labelStyle);
  const labelNoWrap =
    (labelStyle.get('white-space') ?? '').trim().toLowerCase() === 'nowrap';
  const labelDeclaredWidthPx = parseCssPx(labelStyle.get('width'));
  const labelDeclaredMaxWidthPx = parseCssPx(labelStyle.get('max-width'));
  const labelOverflow = resolveComputedOverflow(labelStyle);

  const labelHasDestructiveWidthClip =
    isDestructiveHashWidthLimit(labelStyle.get('width')) ||
    isDestructiveHashWidthLimit(labelStyle.get('max-width'));

  const iconHidden =
    (iconStyle.get('display') ?? '').trim().toLowerCase() === 'none';
  const createBtnWraps =
    (cardStyle.get('flex-wrap') ?? '').trim().toLowerCase() === 'wrap';
  const triggerFlexBasis = triggerStyle.get('flex-basis');

  const violations: string[] = [];
  if (!hashVisible) {
    violations.push(`侧栏分离头短哈希被隐藏（隐藏节点：${hiddenBySelector}）`);
  }
  if (!triggerInteractive) {
    violations.push('.detached-head-trigger 不可交互');
  }
  if (labelFlexShrink !== 0) {
    violations.push(
      `.detached-head-label 允许收缩（flex-shrink=${labelFlexShrink}）`,
    );
  }
  if (!labelNoWrap) {
    violations.push('.detached-head-label 缺少 white-space: nowrap 保护');
  }
  if (labelHasDestructiveWidthClip) {
    violations.push(
      `.detached-head-label 存在破坏性窄宽裁切（width=${labelDeclaredWidthPx ?? 'auto'}, max-width=${labelDeclaredMaxWidthPx ?? 'none'}, overflow-x=${labelOverflow.computedX}）`,
    );
  }
  if (containerWidth <= 188) {
    if (!iconHidden) {
      violations.push('160px 窄侧栏容器查询未隐藏 .detached-head-icon');
    }
    if (!createBtnWraps) {
      violations.push(
        '160px 窄侧栏容器查询未将 .detached-head-card 设为 flex-wrap: wrap',
      );
    }
    if (triggerFlexBasis !== '100%') {
      violations.push(
        `160px 窄侧栏容器查询未将 .detached-head-trigger 的 flex-basis 设为 100%（实际=${triggerFlexBasis ?? '未声明'}）`,
      );
    }
  }

  return {
    viewportWidth: params.viewportWidth,
    sidebarWidth,
    containerWidth,
    hashVisible,
    hiddenBySelector,
    triggerInteractive,
    labelFlexShrink,
    labelNoWrap,
    labelDeclaredWidthPx,
    labelDeclaredMaxWidthPx,
    labelComputedOverflowX: labelOverflow.computedX,
    labelHasDestructiveWidthClip,
    iconHidden,
    createBtnWraps,
    triggerFlexBasis,
    passed: violations.length === 0,
    violations,
  };
}

/**
 * 静态 CSS 约束检查：AI 控制区（AiControls.svelte + App.svelte + WorkingCopySplit.svelte + app.css）
 * 直接消费真实 AiControls（含 data-cancel-phase="cancel_failed" 与 error 态）SSR DOM 树，
 * 显式提供命名容器 wc-ai-controls 真实宽度，并沿 parent 自动核验含 .composer-slot 在内的整条祖先链（P1-03 / P2-11 / P2-05）。
 */
export function checkAiControlsStaticCssConstraints(params: {
  appCss: string;
  aiControlsSrc: string;
  appSvelteSrc: string;
  splitSrc?: string;
  viewportWidth?: number;
  aiContainerWidth?: number;
}): AiControlsStaticCssCheckResult {
  const viewportWidth = params.viewportWidth ?? 900;
  const expectedMaxHeightCapPx = viewportWidth <= 960 ? 84 : 96;

  // 先按当前视口真实 CSS Token 推算 wc-ai-controls 容器可用宽度（900px 下约 377px <= 380px）
  const preEngine = createStaticStyleEngine([{ source: params.appCss }], {
    viewportWidth,
    colorScheme: 'light',
  });
  const preRootStyle = preEngine.computeStyle({ tag: 'html' });
  const middleRatio = Number(
    preRootStyle.variables.get('--middle-ratio') ?? '0.4375',
  );
  const splitterSize =
    parseCssPx(preRootStyle.variables.get('--splitter-size')) ?? 1;
  const centerMinWidth =
    parseCssPx(preRootStyle.variables.get('--center-min-width')) ?? 280;
  const composerPadX =
    parseCssPx(preRootStyle.variables.get('--wc-composer-pad-x')) ?? 8;
  const derivedCenterWidth = Math.max(
    centerMinWidth,
    Math.round(
      Math.max(0, viewportWidth - splitterSize * 2) *
        (Number.isFinite(middleRatio) ? middleRatio : 0.4375),
    ),
  );
  const aiContainerWidth =
    params.aiContainerWidth ?? Math.max(0, derivedCenterWidth - composerPadX * 2);

  const engine = createStaticStyleEngine(
    [
      { source: params.appCss },
      ...(params.splitSrc
        ? [{ source: params.splitSrc, componentScope: 'WorkingCopySplit' }]
        : []),
      { source: params.appSvelteSrc, componentScope: 'App' },
      { source: params.aiControlsSrc, componentScope: 'AiControls' },
    ],
    {
      viewportWidth,
      containerWidths: { 'wc-ai-controls': aiContainerWidth },
      colorScheme: 'light',
    },
  );

  const dom = getAiControlsSsrDomTree();
  const appSlotStyle = engine.computeStyle(dom.appSlotNode);
  const aiRootStyle = engine.computeStyle(dom.aiRootNode);
  const retryRowStyle = engine.computeStyle(dom.retryRowNode);
  const errorBannerStyle = engine.computeStyle(dom.errorBannerNode);

  const appSlotMaxHeightPx = parseCssPx(appSlotStyle.get('max-height'));
  const aiControlsMaxHeightPx = parseCssPx(aiRootStyle.get('max-height'));
  const appSlotOverflow = resolveComputedOverflow(appSlotStyle);
  const aiRootOverflow = resolveComputedOverflow(aiRootStyle);
  const appSlotHasVerticalScroll =
    appSlotOverflow.computedY === 'auto' ||
    appSlotOverflow.computedY === 'scroll';
  const aiControlsHasVerticalScroll =
    aiRootOverflow.computedY === 'auto' || aiRootOverflow.computedY === 'scroll';

  // 沿 parent 自动向上校验整条祖先链（含 .composer-slot / .composer-ai-slot / .ai-controls）
  const retryRowHider = findHidingAncestorForNode(engine, dom.retryRowNode);
  const retryRowVisible = retryRowHider === null;
  const retryRowInteractive = isNodeInteractiveForNode(engine, dom.retryRowNode);
  const retryRowFlexShrink = readComputedFlexShrink(retryRowStyle);
  const retryRowMinHeightPx = parseCssPx(retryRowStyle.get('min-height'));

  const retryButtonVisible =
    findHidingAncestorForNode(engine, dom.retryBtnNode) === null;
  const retryButtonInteractive = isNodeInteractiveForNode(
    engine,
    dom.retryBtnNode,
  );

  const errorBannerVisible =
    findHidingAncestorForNode(engine, dom.errorBannerNode) === null;
  const errorBannerFlexShrink = readComputedFlexShrink(errorBannerStyle);
  const errorBannerMinHeightPx = parseCssPx(errorBannerStyle.get('min-height'));

  const violations: string[] = [];
  if (
    appSlotMaxHeightPx === null ||
    appSlotMaxHeightPx <= 0 ||
    appSlotMaxHeightPx > expectedMaxHeightCapPx
  ) {
    violations.push(
      `.composer-ai-slot 限高未满足约束（实际=${appSlotMaxHeightPx ?? '未声明'}px，要求 1..${expectedMaxHeightCapPx}px）`,
    );
  }
  if (
    aiControlsMaxHeightPx === null ||
    aiControlsMaxHeightPx <= 0 ||
    aiControlsMaxHeightPx > expectedMaxHeightCapPx
  ) {
    violations.push(
      `.ai-controls 限高未满足约束（实际=${aiControlsMaxHeightPx ?? '未声明'}px，要求 1..${expectedMaxHeightCapPx}px）`,
    );
  }
  if (!appSlotHasVerticalScroll) {
    violations.push(
      `.composer-ai-slot 缺少纵轴滚动保护（computed overflow-y=${appSlotOverflow.computedY}）`,
    );
  }
  if (!aiControlsHasVerticalScroll) {
    violations.push(
      `.ai-controls 缺少纵轴滚动保护（computed overflow-y=${aiRootOverflow.computedY}）`,
    );
  }
  if (!retryRowVisible) {
    violations.push(
      `.ai-hint-row 被隐藏（隐藏节点：${retryRowHider}），取消失败重试提示不可见`,
    );
  }
  if (!retryRowInteractive) {
    violations.push('.ai-hint-row 不可交互');
  }
  if (retryRowFlexShrink !== 0) {
    violations.push(
      `.ai-hint-row 允许 Flex 收缩（flex-shrink=${retryRowFlexShrink}），窄窗下会被压扁`,
    );
  }
  if (retryRowMinHeightPx === null || retryRowMinHeightPx < 22) {
    violations.push(
      `.ai-hint-row 缺少最小高度保护（实际=${retryRowMinHeightPx ?? '未声明'}px，要求>=22px）`,
    );
  }
  if (!retryButtonVisible || !retryButtonInteractive) {
    violations.push('「重试取消」按钮不可见或不可交互');
  }
  if (!errorBannerVisible) {
    violations.push('.ai-error-banner 不可见');
  }
  if (errorBannerFlexShrink !== 0) {
    violations.push(
      `.ai-error-banner 允许 Flex 收缩（flex-shrink=${errorBannerFlexShrink}）`,
    );
  }
  if (errorBannerMinHeightPx === null || errorBannerMinHeightPx < 22) {
    violations.push(
      `.ai-error-banner 缺少最小高度保护（实际=${errorBannerMinHeightPx ?? '未声明'}px，要求>=22px）`,
    );
  }

  return {
    viewportWidth,
    aiContainerWidth,
    expectedMaxHeightCapPx,
    appSlotMaxHeightPx,
    aiControlsMaxHeightPx,
    appSlotHasVerticalScroll,
    aiControlsHasVerticalScroll,
    retryRowVisible,
    retryRowInteractive,
    retryRowFlexShrink,
    retryRowMinHeightPx,
    retryButtonVisible,
    retryButtonInteractive,
    errorBannerVisible,
    errorBannerFlexShrink,
    errorBannerMinHeightPx,
    passed: violations.length === 0,
    violations,
  };
}
