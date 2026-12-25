// Shiki v3 按需语法高亮适配器
import {
  createHighlighter,
  createJavaScriptRegexEngine,
  type BundledLanguage,
  type BundledTheme,
  type GrammarState,
  type Highlighter,
  type ThemedToken,
} from 'shiki';
import {
  createPlainTextTokens,
  isSupportedBundledLanguage,
  type HighlightedToken,
  type ShikiHighlighterAdapter,
} from './shiki-protocol';

function toSerializableTokens(rawTokens: readonly ThemedToken[] | undefined, fallbackText: string): HighlightedToken[] {
  if (!rawTokens || rawTokens.length === 0) {
    return createPlainTextTokens(fallbackText);
  }
  return rawTokens.map((token) => {
    const item: HighlightedToken = {
      content: token.content,
      offset: token.offset,
    };
    if (typeof token.color === 'string' && token.color.length > 0) {
      item.color = token.color;
    }
    if (typeof token.fontStyle === 'number' && token.fontStyle !== 0) {
      item.fontStyle = token.fontStyle;
    }
    return item;
  });
}

/** 创建基于 Shiki v3 + 纯 JS 正则引擎的按需高亮适配器（零 WASM 依赖，兼容 Web Worker 与 Vitest Node） */
export function createShikiHighlighterAdapter(): ShikiHighlighterAdapter {
  let highlighterPromise: Promise<Highlighter> | null = null;
  let highlighterInstance: Highlighter | null = null;
  let disposed = false;

  const loadedLanguages = new Set<string>();
  const loadingLanguages = new Map<string, Promise<boolean>>();
  const loadedThemes = new Set<string>();
  const loadingThemes = new Map<string, Promise<boolean>>();

  async function getHighlighter(): Promise<Highlighter> {
    if (disposed) {
      throw new Error('Shiki highlighter adapter has been disposed');
    }
    if (highlighterInstance !== null) {
      return highlighterInstance;
    }
    if (highlighterPromise === null) {
      highlighterPromise = createHighlighter({
        themes: [],
        langs: [],
        engine: createJavaScriptRegexEngine({ forgiving: true }),
      }).then((instance) => {
        if (disposed) {
          instance.dispose();
          throw new Error('Shiki highlighter adapter was disposed during initialization');
        }
        highlighterInstance = instance;
        return instance;
      });
    }
    return await highlighterPromise;
  }

  async function ensureTheme(theme: BundledTheme): Promise<boolean> {
    if (disposed) {
      return false;
    }
    if (loadedThemes.has(theme)) {
      return true;
    }
    const existing = loadingThemes.get(theme);
    if (existing !== undefined) {
      return await existing;
    }

    const task = (async () => {
      try {
        const instance = await getHighlighter();
        await instance.loadTheme(theme);
        loadedThemes.add(theme);
        return true;
      } catch {
        return false;
      } finally {
        loadingThemes.delete(theme);
      }
    })();

    loadingThemes.set(theme, task);
    return await task;
  }

  async function ensureLanguage(lang: BundledLanguage): Promise<boolean> {
    if (disposed || !isSupportedBundledLanguage(lang)) {
      return false;
    }
    if (loadedLanguages.has(lang)) {
      return true;
    }
    const existing = loadingLanguages.get(lang);
    if (existing !== undefined) {
      return await existing;
    }

    const task = (async () => {
      try {
        const instance = await getHighlighter();
        await instance.loadLanguage(lang);
        loadedLanguages.add(lang);
        return true;
      } catch {
        return false;
      } finally {
        loadingLanguages.delete(lang);
      }
    })();

    loadingLanguages.set(lang, task);
    return await task;
  }

  function tokenizeLine(params: {
    code: string;
    lang: BundledLanguage;
    theme: BundledTheme;
    grammarState?: GrammarState;
  }): {
    tokens: HighlightedToken[];
    grammarState?: GrammarState;
    scopes: string[];
  } {
    if (disposed || highlighterInstance === null) {
      return {
        tokens: createPlainTextTokens(params.code),
        grammarState: params.grammarState,
        scopes: [],
      };
    }

    const result = highlighterInstance.codeToTokens(params.code, {
      lang: params.lang,
      theme: params.theme,
      grammarState: params.grammarState,
    });
    const nextState = result.grammarState;
    const scopes = nextState?.getScopes(params.theme) ?? nextState?.getScopes() ?? [];
    return {
      tokens: toSerializableTokens(result.tokens[0], params.code),
      grammarState: nextState,
      scopes: [...scopes],
    };
  }

  function dispose(): void {
    if (disposed) {
      return;
    }
    disposed = true;
    loadedLanguages.clear();
    loadingLanguages.clear();
    loadedThemes.clear();
    loadingThemes.clear();
    if (highlighterInstance !== null) {
      highlighterInstance.dispose();
      highlighterInstance = null;
    }
    highlighterPromise = null;
  }

  return {
    ensureLanguage,
    ensureTheme,
    tokenizeLine,
    getLoadedLanguages: () => [...loadedLanguages],
    dispose,
  };
}
