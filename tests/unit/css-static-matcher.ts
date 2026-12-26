// 静态 CSS 选择器匹配、CSS 变量递归展开与沿祖先链层叠求值引擎

import {
  collectActiveRules,
  compareSpecificity,
  extractStyleCss,
  parseComplexSelector,
  splitTopLevel,
  stripCssComments,
} from './css-static-parser';
import type {
  AttrCondition,
  ComplexSelectorPart,
  CompoundSelector,
  ComputedStaticStyle,
  CssEvalContext,
  CssStyleSource,
  ParsedRule,
  Specificity,
  StaticDomNode,
  StaticStyleSheetEngine,
} from './css-static-types';

/** 读取节点上的指定属性值（兼容 id / class 映射到常见属性名） */
function readNodeAttribute(node: StaticDomNode, attrName: string): string | null {
  const lower = attrName.toLowerCase();
  if (lower === 'id') {
    return node.id ?? null;
  }
  if (lower === 'class') {
    return node.classes && node.classes.length > 0 ? node.classes.join(' ') : null;
  }
  if (!node.attributes) {
    return null;
  }
  for (const [k, v] of Object.entries(node.attributes)) {
    if (k.toLowerCase() === lower) {
      return v;
    }
  }
  return null;
}

/** 判断属性条件是否命中目标静态元素 */
function matchesAttrCondition(node: StaticDomNode, cond: AttrCondition): boolean {
  const actual = readNodeAttribute(node, cond.name);
  if (actual === null) {
    return false;
  }
  if (cond.operator === '') {
    return true;
  }
  const a = cond.caseInsensitive ? actual.toLowerCase() : actual;
  const expected = cond.caseInsensitive ? cond.value.toLowerCase() : cond.value;
  switch (cond.operator) {
    case '=':
      return a === expected;
    case '~=':
      return expected.length > 0 && a.split(/\s+/).includes(expected);
    case '|=':
      return a === expected || a.startsWith(`${expected}-`);
    case '^=':
      return expected.length > 0 && a.startsWith(expected);
    case '$=':
      return expected.length > 0 && a.endsWith(expected);
    case '*=':
      return expected.length > 0 && a.includes(expected);
    default:
      return false;
  }
}

/** 静态状态下交互伪类不命中，避免把 :hover / :disabled 等非常态规则混入基线静态检查 */
const INACTIVE_STATIC_PSEUDOS = new Set([
  'hover',
  'active',
  'focus',
  'focus-visible',
  'focus-within',
  'visited',
  'target',
]);

/** 判断单个复合选择器是否命中目标元素 */
function matchesCompound(
  node: StaticDomNode,
  compound: CompoundSelector,
  ruleScope?: string,
): boolean {
  if (compound.hasPseudoElement) {
    return false;
  }
  // Svelte 组件私有 <style> 仅作用于同组件节点（:global(...) 除外）；全局样式表对所有节点生效
  if (
    ruleScope !== undefined &&
    !compound.isGlobal &&
    node.componentScope !== ruleScope
  ) {
    return false;
  }
  if (compound.tag !== null && node.tag.toLowerCase() !== compound.tag) {
    return false;
  }
  if (compound.id !== null && node.id !== compound.id) {
    return false;
  }
  if (compound.classes.length > 0) {
    const classSet = new Set(node.classes ?? []);
    for (const cls of compound.classes) {
      if (!classSet.has(cls)) {
        return false;
      }
    }
  }
  for (const attr of compound.attrs) {
    if (!matchesAttrCondition(node, attr)) {
      return false;
    }
  }
  for (const pseudo of compound.pseudos) {
    if (pseudo.name === 'root') {
      if (node.parent != null || node.tag.toLowerCase() !== 'html') {
        return false;
      }
      continue;
    }
    if (pseudo.name === 'disabled') {
      if (readNodeAttribute(node, 'disabled') === null) {
        return false;
      }
      continue;
    }
    if (pseudo.name === 'checked') {
      if (readNodeAttribute(node, 'checked') === null) {
        return false;
      }
      continue;
    }
    if (pseudo.name === 'not' && pseudo.arg !== undefined) {
      const subList = splitTopLevel(pseudo.arg, ',');
      const anyMatched = subList.some((sub) => {
        const parsed = parseComplexSelector(sub);
        return (
          parsed !== null &&
          matchesComplexAt(node, parsed.parts, parsed.parts.length - 1, ruleScope)
        );
      });
      if (anyMatched) {
        return false;
      }
      continue;
    }
    if ((pseudo.name === 'is' || pseudo.name === 'where') && pseudo.arg !== undefined) {
      const subList = splitTopLevel(pseudo.arg, ',');
      const anyMatched = subList.some((sub) => {
        const parsed = parseComplexSelector(sub);
        return (
          parsed !== null &&
          matchesComplexAt(node, parsed.parts, parsed.parts.length - 1, ruleScope)
        );
      });
      if (!anyMatched) {
        return false;
      }
      continue;
    }
    if (INACTIVE_STATIC_PSEUDOS.has(pseudo.name)) {
      return false;
    }
    return false;
  }
  return true;
}

/** 从右向左递归匹配复杂选择器链（支持后代、子代、相邻兄弟与通用兄弟组合器） */
function matchesComplexAt(
  node: StaticDomNode,
  parts: readonly ComplexSelectorPart[],
  index: number,
  ruleScope?: string,
): boolean {
  const part = parts[index];
  if (!matchesCompound(node, part.compound, ruleScope)) {
    return false;
  }
  if (index === 0) {
    return true;
  }
  const comb = part.combinatorFromPrev;
  if (comb === '>') {
    return (
      node.parent != null &&
      matchesComplexAt(node.parent, parts, index - 1, ruleScope)
    );
  }
  if (comb === ' ') {
    let anc = node.parent ?? null;
    while (anc !== null) {
      if (matchesComplexAt(anc, parts, index - 1, ruleScope)) {
        return true;
      }
      anc = anc.parent ?? null;
    }
    return false;
  }
  if (comb === '+') {
    return (
      node.previousSibling != null &&
      matchesComplexAt(node.previousSibling, parts, index - 1, ruleScope)
    );
  }
  if (comb === '~') {
    let sib = node.previousSibling ?? null;
    while (sib !== null) {
      if (matchesComplexAt(sib, parts, index - 1, ruleScope)) {
        return true;
      }
      sib = sib.previousSibling ?? null;
    }
    return false;
  }
  return false;
}

/** 在给定变量作用域内递归展开 var(--token, fallback)（支持嵌套 fallback 括号） */
export function resolveCssVariables(
  rawValue: string,
  variables: ReadonlyMap<string, string>,
  maxDepth = 10,
): string {
  let current = rawValue.trim();
  for (let depth = 0; depth < maxDepth; depth += 1) {
    const varIdx = current.indexOf('var(');
    if (varIdx === -1) {
      break;
    }
    let out = '';
    let i = 0;
    let changed = false;
    while (i < current.length) {
      if (current.startsWith('var(', i)) {
        let pDepth = 0;
        let closeIdx = -1;
        for (let j = i + 3; j < current.length; j += 1) {
          if (current[j] === '(') pDepth += 1;
          else if (current[j] === ')') {
            pDepth -= 1;
            if (pDepth === 0) {
              closeIdx = j;
              break;
            }
          }
        }
        if (closeIdx === -1) {
          out += current.slice(i);
          break;
        }
        const inside = current.slice(i + 4, closeIdx);
        const args = splitTopLevel(inside, ',');
        const tokenName = args[0]?.trim() ?? '';
        const fallback = args.length > 1 ? args.slice(1).join(',').trim() : '';
        const resolved = variables.get(tokenName);
        out += resolved !== undefined ? resolved.trim() : fallback;
        i = closeIdx + 1;
        changed = true;
      } else {
        out += current[i];
        i += 1;
      }
    }
    if (!changed || out.trim() === current) {
      break;
    }
    current = out.trim();
  }
  return current;
}

/** 参与沿祖先链向下继承的核心静态属性集合 */
const INHERITED_PROPERTIES = new Set([
  'visibility',
  'pointer-events',
  'white-space',
  'color',
  'font-family',
  'font-size',
  'line-height',
]);

/** 基于多份 CSS/Svelte 源码构建指定视口与容器上下文的静态样式层叠引擎 */
export function createStaticStyleEngine(
  sources: readonly CssStyleSource[],
  ctx: CssEvalContext,
): StaticStyleSheetEngine {
  const rules: ParsedRule[] = [];
  const orderRef = { value: 0 };

  for (const item of sources) {
    const css = stripCssComments(extractStyleCss(item.source));
    collectActiveRules(css, ctx, item.componentScope, rules, orderRef);
  }

  const cache = new WeakMap<StaticDomNode, ComputedStaticStyle>();

  const computeStyle = (node: StaticDomNode): ComputedStaticStyle => {
    const cached = cache.get(node);
    if (cached) {
      return cached;
    }

    const parentStyle = node.parent ? computeStyle(node.parent) : null;
    const inheritedVars = new Map<string, string>(
      parentStyle ? parentStyle.variables.entries() : [],
    );

    interface CandidateDecl {
      prop: string;
      value: string;
      important: boolean;
      specificity: Specificity;
      order: number;
      declIndex: number;
    }
    const matchedDecls: CandidateDecl[] = [];
    for (const rule of rules) {
      if (matchesComplexAt(node, rule.parts, rule.parts.length - 1, rule.componentScope)) {
        for (let idx = 0; idx < rule.declarations.length; idx += 1) {
          const decl = rule.declarations[idx];
          matchedDecls.push({
            prop: decl.prop,
            value: decl.value,
            important: decl.important,
            specificity: rule.specificity,
            order: rule.order,
            declIndex: idx,
          });
        }
      }
    }

    matchedDecls.sort((a, b) => {
      if (a.important !== b.important) {
        return a.important ? 1 : -1;
      }
      const specDiff = compareSpecificity(a.specificity, b.specificity);
      if (specDiff !== 0) {
        return specDiff;
      }
      if (a.order !== b.order) {
        return a.order - b.order;
      }
      return a.declIndex - b.declIndex;
    });

    const rawOwnProps = new Map<string, string>();
    for (const decl of matchedDecls) {
      if (decl.prop.startsWith('--')) {
        inheritedVars.set(decl.prop, decl.value);
      } else {
        rawOwnProps.set(decl.prop, decl.value);
      }
    }

    const resolvedVars = new Map<string, string>();
    for (const [k, v] of inheritedVars.entries()) {
      resolvedVars.set(k, resolveCssVariables(v, inheritedVars));
    }

    const computedProps = new Map<string, string>();
    if (parentStyle) {
      for (const prop of INHERITED_PROPERTIES) {
        const parentVal = parentStyle.properties.get(prop);
        if (parentVal !== undefined) {
          computedProps.set(prop, parentVal);
        }
      }
    }

    for (const [prop, rawVal] of rawOwnProps.entries()) {
      const expanded = resolveCssVariables(rawVal, resolvedVars);
      const lower = expanded.toLowerCase();
      if (lower === 'inherit') {
        const parentVal = parentStyle?.properties.get(prop);
        if (parentVal !== undefined) {
          computedProps.set(prop, parentVal);
        } else {
          computedProps.delete(prop);
        }
      } else if (lower === 'initial') {
        computedProps.delete(prop);
      } else if (lower === 'unset') {
        if (INHERITED_PROPERTIES.has(prop)) {
          const parentVal = parentStyle?.properties.get(prop);
          if (parentVal !== undefined) {
            computedProps.set(prop, parentVal);
          } else {
            computedProps.delete(prop);
          }
        } else {
          computedProps.delete(prop);
        }
      } else {
        computedProps.set(prop, expanded);
      }
    }

    const result: ComputedStaticStyle = {
      variables: resolvedVars,
      properties: computedProps,
      get(prop: string) {
        return computedProps.get(prop.startsWith('--') ? prop : prop.toLowerCase());
      },
    };
    cache.set(node, result);
    return result;
  };

  return {
    computeStyle,
    createNode: (node) => node,
  };
}
