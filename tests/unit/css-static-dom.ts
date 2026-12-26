// 真实 Svelte SSR HTML 静态 DOM 树提取、沿 parent 自动祖先链检查、双轴溢出与长度约束解析模块

import type {
  ComputedStaticStyle,
  StaticDomNode,
  StaticStyleSheetEngine,
} from './css-static-types';

/** 识别子组件根节点并为其整棵子树分配对应 Svelte componentScope 的规则 */
export interface StaticDomScopeRule {
  componentScope: string;
  match: (node: {
    tag: string;
    classes: readonly string[];
    attributes: Readonly<Record<string, string>>;
  }) => boolean;
}

const HTML_VOID_TAGS = new Set([
  'area',
  'base',
  'br',
  'col',
  'embed',
  'hr',
  'img',
  'input',
  'link',
  'meta',
  'param',
  'source',
  'track',
  'wbr',
]);

/** 还原 HTML 属性中的常见实体编码 */
function decodeHtmlEntities(raw: string): string {
  return raw
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&amp;/g, '&');
}

/** 解析单个起始标签的属性表（支持双引号、单引号、无引号与布尔属性） */
function parseTagAttributes(rawAttrs: string): Record<string, string> {
  const attrs: Record<string, string> = {};
  let i = 0;
  const len = rawAttrs.length;
  while (i < len) {
    while (i < len && /[\s/]/.test(rawAttrs[i])) {
      i += 1;
    }
    if (i >= len) {
      break;
    }
    const nameStart = i;
    while (i < len && !/[\s=/>]/.test(rawAttrs[i])) {
      i += 1;
    }
    const attrName = rawAttrs.slice(nameStart, i).trim();
    if (attrName.length === 0) {
      i += 1;
      continue;
    }
    while (i < len && /\s/.test(rawAttrs[i])) {
      i += 1;
    }
    if (rawAttrs[i] !== '=') {
      attrs[attrName] = '';
      continue;
    }
    i += 1;
    while (i < len && /\s/.test(rawAttrs[i])) {
      i += 1;
    }
    if (i >= len) {
      attrs[attrName] = '';
      break;
    }
    const quote = rawAttrs[i];
    if (quote === '"' || quote === "'") {
      i += 1;
      const valStart = i;
      while (i < len && rawAttrs[i] !== quote) {
        i += 1;
      }
      attrs[attrName] = decodeHtmlEntities(rawAttrs.slice(valStart, i));
      if (i < len && rawAttrs[i] === quote) {
        i += 1;
      }
    } else {
      const valStart = i;
      while (i < len && !/[\s>]/.test(rawAttrs[i])) {
        i += 1;
      }
      attrs[attrName] = decodeHtmlEntities(rawAttrs.slice(valStart, i));
    }
  }
  return attrs;
}

/**
 * 将真实 Svelte SSR 输出的 HTML 片段解析为完整 StaticDomNode 树：
 * - 自动忽略 HTML 注释（如 Svelte 5 hydration 锚点 <!--[--> / <!--]-->）与纯文本，确保 previousSibling 精确反映真实相邻元素兄弟；
 * - 完整保留全部真实标签、id、class 列表与 data-* / role / aria-* 属性；
 * - 支持通过 scopeRules 为子组件根及其子树自动标注 componentScope，避免手工拼装静态 DOM 与真实模板漂移（P2-05）。
 */
export function parseSsrHtmlToStaticDomTree(
  html: string,
  options: {
    parent?: StaticDomNode | null;
    defaultScope?: string;
    scopeRules?: readonly StaticDomScopeRule[];
  } = {},
): StaticDomNode[] {
  const rootParent = options.parent ?? null;
  const scopeRules = options.scopeRules ?? [];
  const topNodes: StaticDomNode[] = [];

  interface StackFrame {
    node: StaticDomNode;
    scope: string | undefined;
  }
  const stack: StackFrame[] = [];

  const getCurrentParent = (): StaticDomNode | null =>
    stack.length > 0 ? stack[stack.length - 1].node : rootParent;

  const getCurrentScope = (): string | undefined =>
    stack.length > 0 ? stack[stack.length - 1].scope : options.defaultScope;

  const attachChild = (parent: StaticDomNode | null, child: StaticDomNode): void => {
    if (parent !== null) {
      if (!parent.children) {
        parent.children = [];
      }
      const prev = parent.children[parent.children.length - 1] ?? null;
      child.parent = parent;
      child.previousSibling = prev;
      parent.children.push(child);
    } else {
      const prev = topNodes[topNodes.length - 1] ?? null;
      child.parent = null;
      child.previousSibling = prev;
      topNodes.push(child);
    }
  };

  let cursor = 0;
  const len = html.length;

  while (cursor < len) {
    const lt = html.indexOf('<', cursor);
    if (lt === -1) {
      break;
    }
    // 跳过 HTML 注释（含 Svelte 5 SSR 锚点注释）
    if (html.startsWith('<!--', lt)) {
      const commentEnd = html.indexOf('-->', lt + 4);
      if (commentEnd === -1) {
        break;
      }
      cursor = commentEnd + 3;
      continue;
    }
    // 跳过 <!DOCTYPE ...>
    if (html[lt + 1] === '!') {
      const end = html.indexOf('>', lt + 2);
      if (end === -1) {
        break;
      }
      cursor = end + 1;
      continue;
    }
    // 查找标签闭合 >（安全跳过引号内部的 >）
    let gt = -1;
    let quote: string | null = null;
    for (let i = lt + 1; i < len; i += 1) {
      const ch = html[i];
      if (quote !== null) {
        if (ch === quote) {
          quote = null;
        }
        continue;
      }
      if (ch === '"' || ch === "'") {
        quote = ch;
        continue;
      }
      if (ch === '>') {
        gt = i;
        break;
      }
    }
    if (gt === -1) {
      break;
    }

    const rawTagBody = html.slice(lt + 1, gt).trim();
    cursor = gt + 1;

    if (rawTagBody.length === 0) {
      continue;
    }

    // 闭合标签 </tag>
    if (rawTagBody.startsWith('/')) {
      const closingTag = rawTagBody.slice(1).trim().toLowerCase();
      for (let s = stack.length - 1; s >= 0; s -= 1) {
        if (stack[s].node.tag === closingTag) {
          stack.length = s;
          break;
        }
      }
      continue;
    }

    const selfClosing = rawTagBody.endsWith('/');
    const cleanedBody = selfClosing ? rawTagBody.slice(0, -1).trim() : rawTagBody;
    const tagMatch = /^([a-zA-Z][a-zA-Z0-9:-]*)/.exec(cleanedBody);
    if (!tagMatch) {
      continue;
    }
    const tag = tagMatch[1].toLowerCase();
    const rawAttrs = cleanedBody.slice(tagMatch[0].length);

    // 跳过内联 <script> / <style> 块体
    if ((tag === 'script' || tag === 'style') && !selfClosing) {
      const closeRe = new RegExp(`</${tag}\\s*>`, 'i');
      const rest = html.slice(cursor);
      const closeMatch = closeRe.exec(rest);
      if (closeMatch) {
        cursor += closeMatch.index + closeMatch[0].length;
      }
      continue;
    }

    const attrs = parseTagAttributes(rawAttrs);
    const id = attrs.id && attrs.id.length > 0 ? attrs.id : undefined;
    const classes = attrs.class
      ? attrs.class
          .split(/\s+/)
          .map((c) => c.trim())
          .filter(Boolean)
      : [];

    let resolvedScope = getCurrentScope();
    for (const rule of scopeRules) {
      if (rule.match({ tag, classes, attributes: attrs })) {
        resolvedScope = rule.componentScope;
        break;
      }
    }

    const node: StaticDomNode = {
      tag,
      ...(id !== undefined ? { id } : {}),
      classes,
      attributes: attrs,
      componentScope: resolvedScope,
      children: [],
    };
    attachChild(getCurrentParent(), node);

    if (!selfClosing && !HTML_VOID_TAGS.has(tag)) {
      stack.push({ node, scope: resolvedScope });
    }
  }

  return topNodes;
}

/** 深度优先查询满足条件的第一个静态 DOM 节点 */
export function findStaticNode(
  root: StaticDomNode,
  predicate: (node: StaticDomNode) => boolean,
): StaticDomNode | null {
  if (predicate(root)) {
    return root;
  }
  for (const child of root.children ?? []) {
    const found = findStaticNode(child, predicate);
    if (found !== null) {
      return found;
    }
  }
  return null;
}

/** 按 data-testid 查找静态 DOM 节点 */
export function findStaticNodeByTestId(
  root: StaticDomNode,
  testId: string,
): StaticDomNode | null {
  return findStaticNode(root, (node) => node.attributes?.['data-testid'] === testId);
}

/** 按真实类名查找静态 DOM 节点 */
export function findStaticNodeByClass(
  root: StaticDomNode,
  className: string,
): StaticDomNode | null {
  return findStaticNode(root, (node) => (node.classes ?? []).includes(className));
}

/** 生成静态节点的简明可读标识（优先过滤 Svelte 自动哈希类后的真实语义类名） */
export function describeStaticDomNode(node: StaticDomNode): string {
  if (node.classes && node.classes.length > 0) {
    const semantic =
      node.classes.find((c) => !c.startsWith('svelte-')) ?? node.classes[0];
    return `.${semantic}`;
  }
  if (node.id) {
    return `#${node.id}`;
  }
  return node.tag;
}

/** 沿 parent 自动收集从根节点到目标节点的完整祖先链，绝不遗漏外层容器（P2-05） */
export function buildAncestorChain(
  node: StaticDomNode,
): Array<{ label: string; node: StaticDomNode }> {
  const reversed: Array<{ label: string; node: StaticDomNode }> = [];
  let cursor: StaticDomNode | null | undefined = node;
  while (cursor != null) {
    reversed.push({
      label: describeStaticDomNode(cursor),
      node: cursor,
    });
    cursor = cursor.parent;
  }
  return reversed.reverse();
}

/**
 * 按 CSS Overflow Level 3 双轴溢出规范计算最终 (overflowX, overflowY)：
 * 若任一轴非 visible 且非 clip（如 hidden / auto / scroll），另一轴若声明为 visible 则自动计算为 auto，若声明为 clip 则计算为 hidden。
 */
export function resolveComputedOverflow(style: ComputedStaticStyle): {
  rawX: string;
  rawY: string;
  computedX: string;
  computedY: string;
} {
  const rawX = (style.get('overflow-x') ?? 'visible').trim().toLowerCase();
  const rawY = (style.get('overflow-y') ?? 'visible').trim().toLowerCase();

  const xIsScrollableOrHidden = rawX !== 'visible' && rawX !== 'clip';
  const yIsScrollableOrHidden = rawY !== 'visible' && rawY !== 'clip';

  let computedX = rawX;
  let computedY = rawY;

  if (xIsScrollableOrHidden) {
    if (computedY === 'visible') {
      computedY = 'auto';
    } else if (computedY === 'clip') {
      computedY = 'hidden';
    }
  }
  if (yIsScrollableOrHidden) {
    if (computedX === 'visible') {
      computedX = 'auto';
    } else if (computedX === 'clip') {
      computedX = 'hidden';
    }
  }

  return { rawX, rawY, computedX, computedY };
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

/** 判定长度声明是否为明确的零上限（0 / 0px / 0% / 0vh 等） */
export function isZeroLengthConstraint(raw: string | undefined): boolean {
  if (raw === undefined) {
    return false;
  }
  const trimmed = raw.trim().toLowerCase();
  const px = parseCssPx(trimmed);
  if (px !== null) {
    return px <= 0;
  }
  const pct = parseCssPercent(trimmed);
  if (pct !== null) {
    return pct <= 0;
  }
  const unitMatch = /^(-?\d+(?:\.\d+)?)(vh|svh|dvh|lvh|vw|em|rem|ch)$/i.exec(trimmed);
  if (unitMatch) {
    return Number(unitMatch[1]) <= 0;
  }
  return false;
}

/**
 * 判定 max-height 声明是否提供了可识别、有效的正值高度上限（P2-06）：
 * - 缺失声明、none、auto、initial、unset、max-content、fit-content 均返回 false；
 * - 0 / 负值（0 / 0px / 0% / -10px 等）返回 false；
 * - 仅接受可识别的正值长度（如 36%、180px、30vh、12rem 或全为有效正值的 min(...)）。
 */
export function hasValidPositiveMaxHeightConstraint(raw: string | undefined): boolean {
  if (raw === undefined) {
    return false;
  }
  const trimmed = raw.trim().toLowerCase();
  if (
    trimmed.length === 0 ||
    trimmed === 'none' ||
    trimmed === 'auto' ||
    trimmed === 'initial' ||
    trimmed === 'unset' ||
    trimmed === 'max-content' ||
    trimmed === 'min-content' ||
    trimmed === 'fit-content'
  ) {
    return false;
  }
  const px = parseCssPx(trimmed);
  if (px !== null) {
    return px > 0;
  }
  const pct = parseCssPercent(trimmed);
  if (pct !== null) {
    return pct > 0 && pct <= 1;
  }
  const relUnit = /^(-?\d+(?:\.\d+)?)(vh|svh|dvh|lvh|em|rem|ch)$/i.exec(trimmed);
  if (relUnit) {
    return Number(relUnit[1]) > 0;
  }
  const minFn = /^min\(([^()]+)\)$/i.exec(trimmed);
  if (minFn) {
    const args = minFn[1].split(',').map((part) => part.trim());
    return args.length > 0 && args.every((arg) => hasValidPositiveMaxHeightConstraint(arg));
  }
  return false;
}

/** 读取计算后的 flex-grow 数值（缺省按 CSS 初始值 0） */
export function readComputedFlexGrow(style: ComputedStaticStyle): number {
  const raw = style.get('flex-grow');
  if (raw !== undefined) {
    const n = Number(raw);
    if (Number.isFinite(n)) {
      return n;
    }
  }
  return 0;
}

/** 读取计算后的 flex-shrink 数值（缺省按 CSS 初始值 1） */
export function readComputedFlexShrink(style: ComputedStaticStyle): number {
  const raw = style.get('flex-shrink');
  if (raw !== undefined) {
    const n = Number(raw);
    if (Number.isFinite(n)) {
      return n;
    }
  }
  return 1;
}

/** 校验节点及其整个祖先链在静态 CSS 下是否均未被隐藏（display:none / visibility:hidden|collapse / opacity:0） */
export function findHidingAncestor(
  engine: StaticStyleSheetEngine,
  chain: ReadonlyArray<{ label: string; node: StaticDomNode }>,
): string | null {
  for (const item of chain) {
    const style = engine.computeStyle(item.node);
    const display = (style.get('display') ?? '').trim().toLowerCase();
    if (display === 'none') {
      return item.label;
    }
    const visibility = (style.get('visibility') ?? '').trim().toLowerCase();
    if (visibility === 'hidden' || visibility === 'collapse') {
      return item.label;
    }
    const opacityRaw = style.get('opacity');
    if (opacityRaw !== undefined) {
      const opacity = Number(opacityRaw.trim());
      if (Number.isFinite(opacity) && opacity <= 0) {
        return item.label;
      }
    }
  }
  return null;
}

/** 沿 parent 自动校验目标节点及其全部祖先的静态可见性（P2-05） */
export function findHidingAncestorForNode(
  engine: StaticStyleSheetEngine,
  node: StaticDomNode,
): string | null {
  return findHidingAncestor(engine, buildAncestorChain(node));
}

/** 检查节点在静态 CSS 继承体系下是否可交互（pointer-events 不为 none 且自身及祖先均可见） */
export function isNodeInteractiveInStaticCss(
  engine: StaticStyleSheetEngine,
  chain: ReadonlyArray<{ label: string; node: StaticDomNode }>,
): boolean {
  if (findHidingAncestor(engine, chain) !== null) {
    return false;
  }
  const leaf = chain[chain.length - 1];
  if (!leaf) {
    return false;
  }
  const style = engine.computeStyle(leaf.node);
  const pointerEvents = (style.get('pointer-events') ?? 'auto').trim().toLowerCase();
  return pointerEvents !== 'none';
}

/** 沿 parent 自动校验目标节点及其全部祖先在静态 CSS 下是否可见且可交互（P2-05） */
export function isNodeInteractiveForNode(
  engine: StaticStyleSheetEngine,
  node: StaticDomNode,
): boolean {
  return isNodeInteractiveInStaticCss(engine, buildAncestorChain(node));
}
