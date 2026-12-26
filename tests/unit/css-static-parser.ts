// 静态 CSS 词法剥离、媒体/容器查询求值、声明简写展开与选择器/特异性解析模块

import type {
  AttrCondition,
  Combinator,
  ComplexSelectorPart,
  CompoundSelector,
  CssEvalContext,
  ParsedDeclaration,
  ParsedRule,
  Specificity,
} from './css-static-types';

/** 从 Svelte 源码提取所有 <style> 块，纯 CSS 则原样返回 */
export function extractStyleCss(source: string): string {
  const blocks: string[] = [];
  const pattern = /<style\b[^>]*>([\s\S]*?)<\/style>/gi;
  let match: RegExpExecArray | null = pattern.exec(source);
  while (match !== null) {
    blocks.push(match[1]);
    match = pattern.exec(source);
  }
  return blocks.length > 0 ? blocks.join('\n') : source;
}

/** 剥离 CSS 注释（安全跳过单/双引号字符串内部的注释样式字符） */
export function stripCssComments(css: string): string {
  let out = '';
  let i = 0;
  const len = css.length;
  while (i < len) {
    const ch = css[i];
    if (ch === '"' || ch === "'") {
      const quote = ch;
      out += ch;
      i += 1;
      while (i < len) {
        const cur = css[i];
        out += cur;
        if (cur === '\\' && i + 1 < len) {
          out += css[i + 1];
          i += 2;
          continue;
        }
        i += 1;
        if (cur === quote) {
          break;
        }
      }
      continue;
    }
    if (ch === '/' && css[i + 1] === '*') {
      const end = css.indexOf('*/', i + 2);
      if (end === -1) {
        break;
      }
      out += ' ';
      i = end + 2;
      continue;
    }
    out += ch;
    i += 1;
  }
  return out;
}

/** 按顶层分隔符切分字符串（忽略引号、圆括号与方括号内部的分隔符） */
export function splitTopLevel(input: string, delimiter: string): string[] {
  const parts: string[] = [];
  let current = '';
  let parenDepth = 0;
  let bracketDepth = 0;
  let quote: string | null = null;

  for (let i = 0; i < input.length; i += 1) {
    const ch = input[i];
    if (quote !== null) {
      current += ch;
      if (ch === '\\' && i + 1 < input.length) {
        current += input[i + 1];
        i += 1;
        continue;
      }
      if (ch === quote) {
        quote = null;
      }
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      current += ch;
      continue;
    }
    if (ch === '(') {
      parenDepth += 1;
      current += ch;
      continue;
    }
    if (ch === ')') {
      parenDepth = Math.max(0, parenDepth - 1);
      current += ch;
      continue;
    }
    if (ch === '[') {
      bracketDepth += 1;
      current += ch;
      continue;
    }
    if (ch === ']') {
      bracketDepth = Math.max(0, bracketDepth - 1);
      current += ch;
      continue;
    }
    if (ch === delimiter && parenDepth === 0 && bracketDepth === 0) {
      parts.push(current.trim());
      current = '';
      continue;
    }
    current += ch;
  }
  if (current.trim().length > 0) {
    parts.push(current.trim());
  }
  return parts;
}

/** 求值单条宽度/配色媒体特征（兼容 max-width / min-width / 范围语法与 prefers-color-scheme） */
function evalMediaFeature(
  feature: string,
  widthValue: number,
  colorScheme: 'light' | 'dark',
): boolean {
  const inner = feature.trim().replace(/^\(/, '').replace(/\)$/, '').trim();
  if (inner.length === 0) {
    return true;
  }
  const colorMatch = /^prefers-color-scheme\s*:\s*(light|dark)$/i.exec(inner);
  if (colorMatch) {
    return colorMatch[1].toLowerCase() === colorScheme;
  }
  const maxW = /^max-width\s*:\s*(\d+(?:\.\d+)?)px$/i.exec(inner);
  if (maxW) {
    return widthValue <= Number(maxW[1]);
  }
  const minW = /^min-width\s*:\s*(\d+(?:\.\d+)?)px$/i.exec(inner);
  if (minW) {
    return widthValue >= Number(minW[1]);
  }
  const rangeRight = /^width\s*(<=|>=|<|>)\s*(\d+(?:\.\d+)?)px$/i.exec(inner);
  if (rangeRight) {
    const op = rangeRight[1];
    const limit = Number(rangeRight[2]);
    if (op === '<=') return widthValue <= limit;
    if (op === '>=') return widthValue >= limit;
    if (op === '<') return widthValue < limit;
    return widthValue > limit;
  }
  const rangeLeft = /^(\d+(?:\.\d+)?)px\s*(<=|>=|<|>)\s*width$/i.exec(inner);
  if (rangeLeft) {
    const limit = Number(rangeLeft[1]);
    const op = rangeLeft[2];
    if (op === '<=') return limit <= widthValue;
    if (op === '>=') return limit >= widthValue;
    if (op === '<') return limit < widthValue;
    return limit > widthValue;
  }
  return false;
}

/** 判断 @media 查询列表在指定上下文下是否命中（支持逗号列表、and 与 not） */
export function matchesMediaQuery(
  queryList: string,
  ctx: CssEvalContext,
): boolean {
  const colorScheme = ctx.colorScheme ?? 'light';
  const queries = splitTopLevel(queryList, ',');
  for (const rawQuery of queries) {
    let query = rawQuery.replace(/\s+/g, ' ').trim();
    if (query.length === 0) {
      continue;
    }
    let negated = false;
    if (/^not\s+/i.test(query)) {
      negated = true;
      query = query.replace(/^not\s+/i, '').trim();
    } else if (/^only\s+/i.test(query)) {
      query = query.replace(/^only\s+/i, '').trim();
    }

    const clauses = query.split(/\s+and\s+/i).map((c) => c.trim()).filter(Boolean);
    let matched = clauses.length > 0;
    for (const clause of clauses) {
      if (/^(all|screen)$/i.test(clause)) {
        continue;
      }
      if (/^print$/i.test(clause)) {
        matched = false;
        break;
      }
      if (!evalMediaFeature(clause, ctx.viewportWidth, colorScheme)) {
        matched = false;
        break;
      }
    }
    if (negated ? !matched : matched) {
      return true;
    }
  }
  return false;
}

/** 判断 @container 条件在当前容器宽度映射下是否命中（支持命名与匿名容器、and 与 not） */
export function matchesContainerQuery(
  condition: string,
  ctx: CssEvalContext,
): boolean {
  const containerWidths = ctx.containerWidths;
  if (!containerWidths) {
    return false;
  }
  const trimmed = condition.replace(/\s+/g, ' ').trim();
  const namedMatch = /^([a-zA-Z0-9_-]+)\s+((?:not\s+)?\([\s\S]+)$/.exec(trimmed);
  const containerName = namedMatch ? namedMatch[1] : null;
  let featureExpr = namedMatch ? namedMatch[2].trim() : trimmed;
  const actualWidth =
    containerName !== null
      ? containerWidths[containerName]
      : Object.values(containerWidths)[0];
  if (typeof actualWidth !== 'number' || !Number.isFinite(actualWidth)) {
    return false;
  }
  let negated = false;
  if (/^not\s+/i.test(featureExpr)) {
    negated = true;
    featureExpr = featureExpr.replace(/^not\s+/i, '').trim();
  }
  const colorScheme = ctx.colorScheme ?? 'light';
  const clauses = featureExpr.split(/\s+and\s+/i).map((c) => c.trim()).filter(Boolean);
  if (clauses.length === 0) {
    return false;
  }
  const matched = clauses.every((clause) =>
    evalMediaFeature(clause, actualWidth, colorScheme),
  );
  return negated ? !matched : matched;
}

/** 按顶层空白字符切分值 token（忽略引号、圆括号与方括号内部空白） */
function splitTopLevelWhitespace(input: string): string[] {
  const parts: string[] = [];
  let current = '';
  let parenDepth = 0;
  let bracketDepth = 0;
  let quote: string | null = null;

  for (let i = 0; i < input.length; i += 1) {
    const ch = input[i];
    if (quote !== null) {
      current += ch;
      if (ch === '\\' && i + 1 < input.length) {
        current += input[i + 1];
        i += 1;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      current += ch;
      continue;
    }
    if (ch === '(') {
      parenDepth += 1;
      current += ch;
      continue;
    }
    if (ch === ')') {
      parenDepth = Math.max(0, parenDepth - 1);
      current += ch;
      continue;
    }
    if (ch === '[') {
      bracketDepth += 1;
      current += ch;
      continue;
    }
    if (ch === ']') {
      bracketDepth = Math.max(0, bracketDepth - 1);
      current += ch;
      continue;
    }
    if (/\s/.test(ch) && parenDepth === 0 && bracketDepth === 0) {
      if (current.length > 0) {
        parts.push(current);
        current = '';
      }
      continue;
    }
    current += ch;
  }
  if (current.length > 0) {
    parts.push(current);
  }
  return parts;
}

/** 拆解 CSS 声明块，识别 !important 并展开 overflow / flex 等关键简写长手以参与标准层叠 */
function parseDeclarations(body: string): ParsedDeclaration[] {
  const result: ParsedDeclaration[] = [];
  const rawItems = splitTopLevel(body, ';');

  for (const item of rawItems) {
    const colonIdx = item.indexOf(':');
    if (colonIdx <= 0) {
      continue;
    }
    const rawProp = item.slice(0, colonIdx).trim();
    const prop = rawProp.startsWith('--') ? rawProp : rawProp.toLowerCase();
    let val = item.slice(colonIdx + 1).trim();
    if (prop.length === 0 || val.length === 0) {
      continue;
    }
    let important = false;
    const impMatch = /\s*!important\s*$/i.exec(val);
    if (impMatch) {
      important = true;
      val = val.slice(0, impMatch.index).trim();
    }
    if (val.length === 0) {
      continue;
    }

    if (prop === 'overflow') {
      const tokens = val.split(/\s+/).filter(Boolean);
      const xVal = tokens[0] ?? val;
      const yVal = tokens[1] ?? xVal;
      result.push({ prop: 'overflow-x', value: xVal, important });
      result.push({ prop: 'overflow-y', value: yVal, important });
      result.push({ prop: 'overflow', value: val, important });
      continue;
    }

    if (prop === 'flex') {
      result.push({ prop: 'flex', value: val, important });
      const lower = val.toLowerCase();
      if (lower === 'none') {
        result.push({ prop: 'flex-grow', value: '0', important });
        result.push({ prop: 'flex-shrink', value: '0', important });
        result.push({ prop: 'flex-basis', value: 'auto', important });
      } else if (lower === 'auto') {
        result.push({ prop: 'flex-grow', value: '1', important });
        result.push({ prop: 'flex-shrink', value: '1', important });
        result.push({ prop: 'flex-basis', value: 'auto', important });
      } else if (lower === 'initial') {
        result.push({ prop: 'flex-grow', value: '0', important });
        result.push({ prop: 'flex-shrink', value: '1', important });
        result.push({ prop: 'flex-basis', value: 'auto', important });
      } else {
        const tokens = splitTopLevelWhitespace(val);
        if (tokens.length === 1) {
          if (/^\d+(?:\.\d+)?$/.test(tokens[0])) {
            result.push({ prop: 'flex-grow', value: tokens[0], important });
            result.push({ prop: 'flex-shrink', value: '1', important });
            result.push({ prop: 'flex-basis', value: '0%', important });
          } else {
            result.push({ prop: 'flex-grow', value: '1', important });
            result.push({ prop: 'flex-shrink', value: '1', important });
            result.push({ prop: 'flex-basis', value: tokens[0], important });
          }
        } else if (tokens.length === 2) {
          result.push({ prop: 'flex-grow', value: tokens[0], important });
          if (/^\d+(?:\.\d+)?$/.test(tokens[1])) {
            result.push({ prop: 'flex-shrink', value: tokens[1], important });
            result.push({ prop: 'flex-basis', value: '0%', important });
          } else {
            result.push({ prop: 'flex-shrink', value: '1', important });
            result.push({ prop: 'flex-basis', value: tokens[1], important });
          }
        } else if (tokens.length >= 3) {
          result.push({ prop: 'flex-grow', value: tokens[0], important });
          result.push({ prop: 'flex-shrink', value: tokens[1], important });
          result.push({ prop: 'flex-basis', value: tokens.slice(2).join(' '), important });
        }
      }
      continue;
    }

    result.push({ prop, value: val, important });
  }
  return result;
}

/** 比较两个特异性的先后（>0 表示 a 优先级高于 b） */
export function compareSpecificity(a: Specificity, b: Specificity): number {
  if (a[0] !== b[0]) return a[0] - b[0];
  if (a[1] !== b[1]) return a[1] - b[1];
  return a[2] - b[2];
}

/** 解析单个属性选择器内部（不含外层 [ ]） */
function parseAttrCondition(content: string): AttrCondition | null {
  const m =
    /^\s*([a-zA-Z0-9_:-]+)\s*(?:(=|~=|\|=|\^=|\$=|\*=)\s*(?:"([^"]*)"|'([^']*)'|([^\s\]"']+))(?:\s+([iIsS]))?)?\s*$/.exec(
      content,
    );
  if (!m) {
    return null;
  }
  const name = m[1].toLowerCase();
  const operator = (m[2] ?? '') as AttrCondition['operator'];
  const value = m[3] ?? m[4] ?? m[5] ?? '';
  const caseInsensitive = (m[6] ?? '').toLowerCase() === 'i';
  return { name, operator, value, caseInsensitive };
}

/** 解析单个复合选择器并同时返回其特异性 */
function parseCompoundSelector(raw: string): {
  compound: CompoundSelector;
  specificity: Specificity;
} | null {
  let s = raw.trim();
  if (s.length === 0) {
    return null;
  }

  let isGlobal = false;
  if (s.startsWith(':global(') && s.endsWith(')')) {
    isGlobal = true;
    s = s.slice(':global('.length, -1).trim();
  }

  const compound: CompoundSelector = {
    tag: null,
    universal: false,
    id: null,
    classes: [],
    attrs: [],
    pseudos: [],
    hasPseudoElement: false,
    isGlobal,
  };
  let specA = 0;
  let specB = 0;
  let specC = 0;

  let i = 0;
  const len = s.length;
  const identRe = /[a-zA-Z0-9_-]/;

  const readIdent = (): string => {
    const start = i;
    while (i < len && identRe.test(s[i])) {
      i += 1;
    }
    return s.slice(start, i);
  };

  if (s[i] === '*') {
    compound.universal = true;
    i += 1;
  } else if (i < len && /[a-zA-Z]/.test(s[i])) {
    compound.tag = readIdent().toLowerCase();
    specC += 1;
  }

  while (i < len) {
    const ch = s[i];
    if (ch === '#') {
      i += 1;
      const idVal = readIdent();
      if (idVal.length === 0) return null;
      compound.id = idVal;
      specA += 1;
      continue;
    }
    if (ch === '.') {
      i += 1;
      const cls = readIdent();
      if (cls.length === 0) return null;
      compound.classes.push(cls);
      specB += 1;
      continue;
    }
    if (ch === '[') {
      let depth = 0;
      let quote: string | null = null;
      const start = i + 1;
      let end = -1;
      for (let j = i; j < len; j += 1) {
        const c = s[j];
        if (quote !== null) {
          if (c === '\\') {
            j += 1;
            continue;
          }
          if (c === quote) quote = null;
          continue;
        }
        if (c === '"' || c === "'") {
          quote = c;
        } else if (c === '[') {
          depth += 1;
        } else if (c === ']') {
          depth -= 1;
          if (depth === 0) {
            end = j;
            break;
          }
        }
      }
      if (end === -1) return null;
      const parsedAttr = parseAttrCondition(s.slice(start, end));
      if (!parsedAttr) return null;
      compound.attrs.push(parsedAttr);
      specB += 1;
      i = end + 1;
      continue;
    }
    if (ch === ':') {
      const isDoubleColon = s[i + 1] === ':';
      i += isDoubleColon ? 2 : 1;
      const name = readIdent().toLowerCase();
      if (name.length === 0) return null;
      let arg: string | undefined;
      if (s[i] === '(') {
        let depth = 0;
        let quote: string | null = null;
        const start = i + 1;
        let end = -1;
        for (let j = i; j < len; j += 1) {
          const c = s[j];
          if (quote !== null) {
            if (c === '\\') {
              j += 1;
              continue;
            }
            if (c === quote) quote = null;
            continue;
          }
          if (c === '"' || c === "'") {
            quote = c;
          } else if (c === '(') {
            depth += 1;
          } else if (c === ')') {
            depth -= 1;
            if (depth === 0) {
              end = j;
              break;
            }
          }
        }
        if (end === -1) return null;
        arg = s.slice(start, end).trim();
        i = end + 1;
      }

      if (
        isDoubleColon ||
        name === 'before' ||
        name === 'after' ||
        name === 'first-line' ||
        name === 'first-letter' ||
        name === 'placeholder'
      ) {
        compound.hasPseudoElement = true;
        specC += 1;
        continue;
      }

      if (name === 'global' && arg !== undefined) {
        const inner = parseCompoundSelector(arg);
        if (!inner) return null;
        compound.isGlobal = true;
        if (inner.compound.tag) compound.tag = inner.compound.tag;
        if (inner.compound.id) compound.id = inner.compound.id;
        compound.classes.push(...inner.compound.classes);
        compound.attrs.push(...inner.compound.attrs);
        compound.pseudos.push(...inner.compound.pseudos);
        specA += inner.specificity[0];
        specB += inner.specificity[1];
        specC += inner.specificity[2];
        continue;
      }

      compound.pseudos.push({ name, arg });
      if (name === 'where') {
        // :where(...) 特异性恒为 0
      } else if ((name === 'not' || name === 'is') && arg !== undefined) {
        let maxArgSpec: Specificity = [0, 0, 0];
        for (const subSel of splitTopLevel(arg, ',')) {
          const parsedSub = parseComplexSelector(subSel);
          if (parsedSub && compareSpecificity(parsedSub.specificity, maxArgSpec) > 0) {
            maxArgSpec = parsedSub.specificity;
          }
        }
        specA += maxArgSpec[0];
        specB += maxArgSpec[1];
        specC += maxArgSpec[2];
      } else {
        specB += 1;
      }
      continue;
    }
    return null;
  }

  return {
    compound,
    specificity: [specA, specB, specC],
  };
}

/** 解析单个复杂选择器（处理空格/子代/兄弟组合器） */
export function parseComplexSelector(raw: string): {
  parts: ComplexSelectorPart[];
  specificity: Specificity;
} | null {
  const input = raw.trim();
  if (input.length === 0) {
    return null;
  }

  const tokens: Array<{ type: 'compound'; text: string } | { type: 'comb'; comb: Combinator }> = [];
  let buf = '';
  let parenDepth = 0;
  let bracketDepth = 0;
  let quote: string | null = null;

  const flushCompound = () => {
    const t = buf.trim();
    if (t.length > 0) {
      tokens.push({ type: 'compound', text: t });
    }
    buf = '';
  };

  for (let i = 0; i < input.length; i += 1) {
    const ch = input[i];
    if (quote !== null) {
      buf += ch;
      if (ch === '\\' && i + 1 < input.length) {
        buf += input[i + 1];
        i += 1;
        continue;
      }
      if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      buf += ch;
      continue;
    }
    if (ch === '(') {
      parenDepth += 1;
      buf += ch;
      continue;
    }
    if (ch === ')') {
      parenDepth = Math.max(0, parenDepth - 1);
      buf += ch;
      continue;
    }
    if (ch === '[') {
      bracketDepth += 1;
      buf += ch;
      continue;
    }
    if (ch === ']') {
      bracketDepth = Math.max(0, bracketDepth - 1);
      buf += ch;
      continue;
    }
    if (parenDepth === 0 && bracketDepth === 0) {
      if (ch === '>' || ch === '+' || ch === '~') {
        flushCompound();
        const prev = tokens[tokens.length - 1];
        if (prev && prev.type === 'comb' && prev.comb === ' ') {
          tokens[tokens.length - 1] = { type: 'comb', comb: ch };
        } else {
          tokens.push({ type: 'comb', comb: ch });
        }
        continue;
      }
      if (/\s/.test(ch)) {
        flushCompound();
        const prev = tokens[tokens.length - 1];
        if (prev && prev.type === 'compound') {
          tokens.push({ type: 'comb', comb: ' ' });
        }
        continue;
      }
    }
    buf += ch;
  }
  flushCompound();

  while (tokens.length > 0 && tokens[tokens.length - 1].type === 'comb') {
    tokens.pop();
  }
  if (tokens.length === 0 || tokens[0].type !== 'compound') {
    return null;
  }

  const parts: ComplexSelectorPart[] = [];
  let specA = 0;
  let specB = 0;
  let specC = 0;
  let pendingComb: Combinator | null = null;

  for (const token of tokens) {
    if (token.type === 'comb') {
      pendingComb = token.comb;
      continue;
    }
    const parsed = parseCompoundSelector(token.text);
    if (!parsed) {
      return null;
    }
    parts.push({
      compound: parsed.compound,
      combinatorFromPrev: pendingComb,
    });
    specA += parsed.specificity[0];
    specB += parsed.specificity[1];
    specC += parsed.specificity[2];
    pendingComb = null;
  }

  return {
    parts,
    specificity: [specA, specB, specC],
  };
}

/** 解析一段 CSS 块（递归处理命中条件的 @media 与 @container），向规则表追加生效规则 */
export function collectActiveRules(
  css: string,
  ctx: CssEvalContext,
  componentScope: string | undefined,
  rules: ParsedRule[],
  orderRef: { value: number },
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

    let nextSemi = -1;
    let nextBrace = -1;
    let quote: string | null = null;
    for (let i = cursor; i < len; i += 1) {
      const ch = css[i];
      if (quote !== null) {
        if (ch === '\\') {
          i += 1;
          continue;
        }
        if (ch === quote) quote = null;
        continue;
      }
      if (ch === '"' || ch === "'") {
        quote = ch;
        continue;
      }
      if (ch === ';' && nextSemi === -1) {
        nextSemi = i;
      }
      if (ch === '{') {
        nextBrace = i;
        break;
      }
    }

    if (nextBrace === -1) {
      break;
    }
    if (nextSemi !== -1 && nextSemi < nextBrace) {
      cursor = nextSemi + 1;
      continue;
    }

    const prelude = css.slice(cursor, nextBrace).trim();
    let depth = 0;
    let closeBrace = -1;
    quote = null;
    for (let i = nextBrace; i < len; i += 1) {
      const ch = css[i];
      if (quote !== null) {
        if (ch === '\\') {
          i += 1;
          continue;
        }
        if (ch === quote) quote = null;
        continue;
      }
      if (ch === '"' || ch === "'") {
        quote = ch;
        continue;
      }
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

    if (/^@media\b/i.test(prelude)) {
      const cond = prelude.slice('@media'.length).trim();
      if (matchesMediaQuery(cond, ctx)) {
        collectActiveRules(innerBody, ctx, componentScope, rules, orderRef);
      }
      continue;
    }
    if (/^@container\b/i.test(prelude)) {
      const cond = prelude.slice('@container'.length).trim();
      if (matchesContainerQuery(cond, ctx)) {
        collectActiveRules(innerBody, ctx, componentScope, rules, orderRef);
      }
      continue;
    }
    if (prelude.startsWith('@')) {
      continue;
    }

    const declarations = parseDeclarations(innerBody);
    if (declarations.length === 0) {
      continue;
    }
    const selectorStrings = splitTopLevel(prelude, ',');
    for (const selStr of selectorStrings) {
      const parsed = parseComplexSelector(selStr);
      if (!parsed) {
        continue;
      }
      orderRef.value += 1;
      rules.push({
        parts: parsed.parts,
        specificity: parsed.specificity,
        order: orderRef.value,
        componentScope,
        declarations,
      });
    }
  }
}
