// 静态 CSS 选择器解析、层叠、变量继承、真实 SSR DOM 提取与双轴溢出计算引擎统一门面（按职责拆分为同级子模块）

export type {
  ComputedStaticStyle,
  CssEvalContext,
  CssStyleSource,
  Specificity,
  StaticDomNode,
  StaticStyleSheetEngine,
} from './css-static-types';

export {
  extractStyleCss,
  matchesContainerQuery,
  matchesMediaQuery,
} from './css-static-parser';

export {
  createStaticStyleEngine,
  resolveCssVariables,
} from './css-static-matcher';

export {
  buildAncestorChain,
  describeStaticDomNode,
  findHidingAncestor,
  findHidingAncestorForNode,
  findStaticNode,
  findStaticNodeByClass,
  findStaticNodeByTestId,
  hasValidPositiveMaxHeightConstraint,
  isNodeInteractiveForNode,
  isNodeInteractiveInStaticCss,
  isZeroLengthConstraint,
  parseCssPercent,
  parseCssPx,
  parseSsrHtmlToStaticDomTree,
  readComputedFlexGrow,
  readComputedFlexShrink,
  resolveComputedOverflow,
  type StaticDomScopeRule,
} from './css-static-dom';
