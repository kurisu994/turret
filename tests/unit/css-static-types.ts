// 静态 CSS 选择器解析、层叠计算与真实 SSR 节点树共享类型定义

/** 静态 CSS 评估上下文（视口宽度、命名容器宽度与配色方案） */
export interface CssEvalContext {
  viewportWidth: number;
  containerWidths?: Readonly<Record<string, number>>;
  colorScheme?: 'light' | 'dark';
}

/** 参与静态解析的单份样式源码（支持全局 CSS 与带组件作用域的 Svelte <style>） */
export interface CssStyleSource {
  source: string;
  /** 仅匹配带有相同 componentScope 的元素（:global(...) 片段可跨作用域）；省略表示全局样式表 */
  componentScope?: string;
}

/** 静态元素节点描述（用于执行真实的后代/子代/兄弟/属性/伪类选择器匹配与 CSS 继承） */
export interface StaticDomNode {
  tag: string;
  id?: string;
  classes?: readonly string[];
  attributes?: Readonly<Record<string, string>>;
  componentScope?: string;
  parent?: StaticDomNode | null;
  previousSibling?: StaticDomNode | null;
  children?: StaticDomNode[];
}

/** 单条声明的层叠记录 */
export interface ParsedDeclaration {
  prop: string;
  value: string;
  important: boolean;
}

/** CSS 选择器特异性三元组 [ID, Class/Attr/PseudoClass, Type] */
export type Specificity = readonly [number, number, number];

export type Combinator = ' ' | '>' | '+' | '~';

export interface AttrCondition {
  name: string;
  operator: '' | '=' | '~=' | '|=' | '^=' | '$=' | '*=';
  value: string;
  caseInsensitive: boolean;
}

export interface PseudoCondition {
  name: string;
  arg?: string;
}

export interface CompoundSelector {
  tag: string | null;
  universal: boolean;
  id: string | null;
  classes: string[];
  attrs: AttrCondition[];
  pseudos: PseudoCondition[];
  hasPseudoElement: boolean;
  isGlobal: boolean;
}

export interface ComplexSelectorPart {
  compound: CompoundSelector;
  /** 与左侧前驱复合选择器之间的组合器（首段为 null） */
  combinatorFromPrev: Combinator | null;
}

export interface ParsedRule {
  parts: ComplexSelectorPart[];
  specificity: Specificity;
  order: number;
  componentScope?: string;
  declarations: ParsedDeclaration[];
}

/** 元素计算后的静态样式快照（含按祖先链继承展开后的自定义变量与常规属性） */
export interface ComputedStaticStyle {
  variables: ReadonlyMap<string, string>;
  properties: ReadonlyMap<string, string>;
  get(prop: string): string | undefined;
}

/** 编译静态样式表引擎：支持对任意元素树按真实选择器/特异性/!important/变量继承求值 */
export interface StaticStyleSheetEngine {
  computeStyle(node: StaticDomNode): ComputedStaticStyle;
  /** 便捷创建带父子/兄弟链接的静态元素节点 */
  createNode(node: StaticDomNode): StaticDomNode;
}
