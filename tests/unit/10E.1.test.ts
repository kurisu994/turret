import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type * as SvelteRuntimeNamespace from 'svelte';
import type { Component, Snippet } from 'svelte';

const svelteClientUrl = pathToFileURL(
  path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../node_modules/svelte/src/index-client.js'),
).href;
const svelteRuntime: typeof SvelteRuntimeNamespace = await import(svelteClientUrl);
const { flushSync, mount, unmount } = svelteRuntime;
import { compile } from 'svelte/compiler';
import { createRenderer, type NodeType } from 'svelte/renderer';
import { render } from 'svelte/server';
import type * as SvelteStoreNamespace from 'svelte/store';

const svelteStoreClientUrl = pathToFileURL(
  path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../node_modules/svelte/src/store/index-client.js'),
).href;
const { fromStore, writable }: typeof SvelteStoreNamespace = await import(svelteStoreClientUrl);
import * as tanstackVirtualModule from '@tanstack/svelte-virtual';
import { describe, expect, it, vi } from 'vitest';
import * as ipcModule from '$lib/ipc';
import type {
  CommandError,
  DiffBasis,
  DiffChunkSlice,
  DiffLine,
  DiffRequest,
  DiffResponse,
} from '$lib/ipc';
import * as shikiWorkerModule from '../../src/components/diff-viewer/shiki.worker';
import {
  PLAIN_TEXT_LANGUAGE,
  createShikiHighlightClient,
  createShikiHighlightEngine,
  createShikiHighlighterAdapter,
  resolveLanguageFromPath,
  type HighlightedToken,
  type ShikiHighlighterAdapter,
  type ShikiWorkerInboundMessage,
  type ShikiWorkerOutboundMessage,
  type WorkerLike,
} from '../../src/components/diff-viewer/shiki.worker';
import UnifiedDiff from '../../src/components/diff-viewer/UnifiedDiff.svelte';
import * as UnifiedDiffModule from '../../src/components/diff-viewer/UnifiedDiff.svelte';
import DiffViewer from '../../src/components/diff-viewer/DiffViewer.svelte';
import * as DiffViewerModule from '../../src/components/diff-viewer/DiffViewer.svelte';
import * as UnifiedDiffFormatModule from '../../src/components/diff-viewer/unifiedDiffFormat';
import * as UnifiedDiffRowsModule from '../../src/components/diff-viewer/unifiedDiffRows';
import * as DiffViewerModelModule from '../../src/components/diff-viewer/diffViewerModel';
import * as DiffBasisModelModule from '../../src/components/diff-viewer/diffBasisModel';
import * as DiffViewerControllerModule from '../../src/components/diff-viewer/diffViewerController';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

/**
 * 兼容 tsc --noEmit（declare module '*.svelte' 仅声明 default）与 svelte-check 的模块导出读取器。
 */
function readModuleFunction<T>(mod: object, exportName: string): T {
  if (!(exportName in mod)) {
    throw new Error(`Expected module export "${exportName}" to exist`);
  }
  const candidate: unknown = Reflect.get(mod, exportName);
  if (typeof candidate !== 'function') {
    throw new Error(`Expected module export "${exportName}" to be a function`);
  }
  const widened: unknown = candidate;
  return widened as T;
}

interface SsrRendererLike {
  push: (chunk: string) => void;
}

/** 构造与 Svelte 5 svelte/server RenderTag 协议兼容的测试 Snippet */
function createSsrTestSnippet<T>(renderHtml: (value: T) => string): Snippet<[T]> {
  const fn: unknown = (renderer: SsrRendererLike, value: T) => {
    renderer.push(renderHtml(value));
  };
  return fn as Snippet<[T]>;
}

/** 按 data-testid 提取单个 HTML 起始标签 */
function extractTagByTestId(html: string, testId: string): string {
  const escaped = testId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = new RegExp(`<[^>]*data-testid="${escaped}"[^>]*>`).exec(html);
  expect(match, `Expected element with data-testid="${testId}" to be rendered`).not.toBeNull();
  return match?.[0] ?? '';
}

// 与 DiffViewer.svelte / UnifiedDiff.svelte <script module> 保持 1:1 契约对齐的局部类型声明
type DiffViewMode = 'unified' | 'split';

interface DiffSelectionTarget {
  repoId: string;
  repoPath: string;
  displayPath?: string;
  stateVersion: number;
  indexVersion: number;
}

type DiffResponseValidationFailureReason =
  | 'missing_target'
  | 'repo_mismatch'
  | 'path_mismatch'
  | 'basis_mismatch'
  | 'ignore_whitespace_mismatch'
  | 'stale_state_version'
  | 'stale_index_version'
  | 'request_id_mismatch'
  | 'chunk_index_mismatch'
  | 'hunk_index_mismatch'
  | 'source_fingerprint_mismatch';

type DiffResponseValidationResult =
  | { valid: true; reason: null }
  | { valid: false; reason: DiffResponseValidationFailureReason };

interface ExpectedDiffResponseContext {
  repoId: string;
  repoPath: string;
  basis: DiffBasis;
  ignoreWhitespace: boolean;
  stateVersion: number;
  indexVersion: number;
  requestId: string;
  hunkIndex?: number | null;
  chunkIndex?: number | null;
  expectedSourceFingerprint?: string | null;
}

interface DiffViewerState {
  target: DiffSelectionTarget | null;
  basis: DiffBasis;
  ignoreWhitespace: boolean;
  viewMode: DiffViewMode;
  theme: 'light' | 'dark';
  activeDiff: DiffResponse | null;
  loading: boolean;
  error: CommandError | null;
  activeRequestId: string | null;
  selectionGeneration: number;
  droppedStaleCount: number;
  lastDroppedReason: DiffResponseValidationFailureReason | null;
  expandedChunks: ReadonlyMap<string, readonly DiffLine[]>;
  expandingChunkKeys: ReadonlySet<string>;
  chunkErrors: ReadonlyMap<string, CommandError>;
  highlightedLines: ReadonlyMap<string, readonly HighlightedToken[]>;
  highlightLanguage: string;
  highlightPending: boolean;
  releasedPreviewHandles: string[];
}

interface DiffViewerSplitSlotContext {
  diff: DiffResponse;
  highlightedLines: ReadonlyMap<string, readonly HighlightedToken[]>;
  expandedChunks: ReadonlyMap<string, readonly DiffLine[]>;
  expandingChunkKeys: ReadonlySet<string>;
  chunkErrors: ReadonlyMap<string, CommandError>;
  onExpandChunk: (slice: DiffChunkSlice) => Promise<void>;
  ignoreWhitespace: boolean;
  highlightLanguage: string;
  highlightPending: boolean;
}

interface DiffViewerController {
  getState(): DiffViewerState;
  subscribe(listener: (state: DiffViewerState) => void): () => void;
  setTarget(
    target: DiffSelectionTarget | null,
    options?: { basis?: DiffBasis; ignoreWhitespace?: boolean; autoFetch?: boolean },
  ): Promise<DiffResponse | null>;
  setBasis(basis: DiffBasis): Promise<DiffResponse | null>;
  setIgnoreWhitespace(ignoreWhitespace: boolean): Promise<DiffResponse | null>;
  setViewMode(viewMode: DiffViewMode): void;
  setTheme(theme: 'light' | 'dark'): Promise<void>;
  loadDiff(): Promise<DiffResponse | null>;
  expandChunk(slice: DiffChunkSlice): Promise<DiffResponse | null>;
  applyExternalResponse(
    response: DiffResponse,
    expectedOverride?: Partial<ExpectedDiffResponseContext>,
  ): DiffResponseValidationResult;
  waitForHighlight(): Promise<void>;
  markPreviewHandlesHandedOff(diff: DiffResponse): void;
  releasePreviewHandle(previewHandle: string, ctx?: { repoId?: string }): Promise<void>;
  dispose(): void;
}

interface VirtualWindowItem<T> {
  index: number;
  top: number;
  size: number;
  row: T;
}

interface VirtualWindowSlice<T> {
  startIndex: number;
  endIndex: number;
  totalCount: number;
  totalHeight: number;
  offsetTop: number;
  items: VirtualWindowItem<T>[];
}

interface UnifiedDiffRowLike {
  key: string;
  kind: 'hunk_header' | 'code_line' | 'chunk_expand';
  hunkId: string;
  hunkIndex: number;
  title?: string;
  lineCount?: number;
  loadedChunks?: number;
  totalChunks?: number;
  lineKey?: string;
  line?: DiffLine;
}

const validateDiffResponse = readModuleFunction<
  (
    response: DiffResponse,
    expected: ExpectedDiffResponseContext | null,
  ) => DiffResponseValidationResult
>(DiffViewerModule, 'validateDiffResponse');

const createDiffViewerController = readModuleFunction<
  (options?: {
    fetcher?: (request: DiffRequest) => Promise<DiffResponse>;
    shikiClient?: ReturnType<typeof createShikiHighlightClient>;
    initialBasis?: DiffBasis;
    initialIgnoreWhitespace?: boolean;
    initialViewMode?: DiffViewMode;
    initialTheme?: 'light' | 'dark';
  }) => DiffViewerController
>(DiffViewerModule, 'createDiffViewerController');

const buildUnifiedDiffRows = readModuleFunction<
  (
    diff: DiffResponse,
    options?: {
      expandedChunks?: ReadonlyMap<string, readonly DiffLine[]>;
      expandingChunkKeys?: ReadonlySet<string>;
      chunkErrors?: ReadonlyMap<string, CommandError>;
    },
  ) => UnifiedDiffRowLike[]
>(UnifiedDiffModule, 'buildUnifiedDiffRows');

const computeVirtualWindow = readModuleFunction<
  <T>(
    rows: readonly T[],
    options?: {
      scrollTop?: number;
      viewportHeight?: number;
      rowHeight?: number;
      overscan?: number;
    },
  ) => VirtualWindowSlice<T>
>(UnifiedDiffModule, 'computeVirtualWindow');

const makeChunkKey = readModuleFunction<
  (hunkIndex: number, chunkIndex: number) => string
>(UnifiedDiffModule, 'makeChunkKey');

const makeDiffLineKey = readModuleFunction<
  (hunkId: string, chunkIndex: number, lineIndexInChunk: number, line: DiffLine) => string
>(UnifiedDiffModule, 'makeDiffLineKey');

function makeTextDiffResponse(overrides: Partial<DiffResponse> = {}): DiffResponse {
  const defaultLines: DiffLine[] = [
    {
      kind: 'Context',
      hunkId: 'hunk-0',
      oldLineNumber: 1,
      newLineNumber: 1,
      content: 'export function greet(name: string): string {',
    },
    {
      kind: 'Deletion',
      hunkId: 'hunk-0',
      oldLineNumber: 2,
      newLineNumber: null,
      content: '  return `Hello ${name}`;',
    },
    {
      kind: 'Addition',
      hunkId: 'hunk-0',
      oldLineNumber: null,
      newLineNumber: 2,
      content: '  return `Hi ${name}!`;',
    },
    {
      kind: 'Context',
      hunkId: 'hunk-0',
      oldLineNumber: 3,
      newLineNumber: 3,
      content: '}',
    },
  ];

  const lines = overrides.lines ?? defaultLines;
  const chunks: DiffChunkSlice[] = overrides.chunks ?? [
    {
      hunkId: 'hunk-0',
      hunkIndex: 0,
      chunkIndex: 0,
      totalChunks: 1,
      offsetLines: 0,
      offsetBytes: 0,
      lineCount: lines.length,
      byteSize: lines.reduce((sum, l) => sum + l.content.length, 0),
    },
  ];

  return {
    repoId: 'repo-10e1',
    repoPath: 'src/greet.ts',
    displayPath: 'src/greet.ts',
    basis: 'Unstaged',
    kind: 'Text',
    stateVersion: 10,
    indexVersion: 4,
    requestId: 'req-default',
    ignoreWhitespace: false,
    sourceFingerprint: 'sha256:fp-default',
    totalLines: lines.length,
    totalBytes: lines.reduce((sum, l) => sum + l.content.length, 0),
    maxLineChars: 48,
    summaryOnly: false,
    truncatedReasons: [],
    oldMode: '100644',
    newMode: '100644',
    oldPath: 'src/greet.ts',
    newPath: 'src/greet.ts',
    hunkCount: 1,
    chunkIndex: 0,
    totalChunks: chunks.length,
    offsetLines: 0,
    offsetBytes: 0,
    lines,
    chunks,
    contentText: null,
    imageDiff: null,
    ...overrides,
  };
}

/** 创建可手动控制异步派发顺序的内存 Worker 桩，用于精确测试取消与串色防护 */
function createManualWorkerHarness() {
  const sentMessages: ShikiWorkerInboundMessage[] = [];
  let terminated = false;
  let onMessageHandler: ((event: { data: ShikiWorkerOutboundMessage }) => void) | null = null;
  let onErrorHandler: ((event: { message?: string }) => void) | null = null;

  const worker: WorkerLike = {
    get onmessage() {
      return onMessageHandler;
    },
    set onmessage(handler) {
      onMessageHandler = handler;
    },
    get onerror() {
      return onErrorHandler;
    },
    set onerror(handler) {
      onErrorHandler = handler;
    },
    postMessage(message: ShikiWorkerInboundMessage) {
      sentMessages.push(message);
    },
    terminate() {
      terminated = true;
    },
  };

  return {
    worker,
    sentMessages,
    isTerminated: () => terminated,
    emitOutbound(message: ShikiWorkerOutboundMessage) {
      onMessageHandler?.({ data: message });
    },
    emitError(message = 'Simulated worker runtime error') {
      onErrorHandler?.({ message });
    },
    hasHandlers: () => onMessageHandler !== null || onErrorHandler !== null,
  };
}

// ── 客户端真实挂载（Svelte 5 mount + Custom Renderer）无 DOM 内存测试宿主 ──
interface TestFragmentNode {
  kind: 'fragment';
  parent: TestParentNode | null;
  children: TestChildNode[];
}

interface TestElementNode {
  kind: 'element';
  tag: string;
  parent: TestParentNode | null;
  children: TestChildNode[];
  attributes: Map<string, string>;
  listeners: Map<string, Set<(...args: unknown[]) => unknown>>;
  scrollTop: number;
}

interface TestTextNode {
  kind: 'text';
  parent: TestParentNode | null;
  text: string;
}

interface TestCommentNode {
  kind: 'comment';
  parent: TestParentNode | null;
  text: string;
}

type TestParentNode = TestFragmentNode | TestElementNode;
type TestChildNode = TestElementNode | TestTextNode | TestCommentNode;
type TestNode = TestFragmentNode | TestChildNode;

interface ClientDiffViewerProps {
  controller?: DiffViewerController;
  target?: DiffSelectionTarget | null;
  diff?: DiffResponse | null;
  initialBasis?: DiffBasis;
  initialIgnoreWhitespace?: boolean;
  initialViewMode?: DiffViewMode;
  basis?: DiffBasis;
  ignoreWhitespace?: boolean;
  viewMode?: DiffViewMode;
  theme?: 'light' | 'dark';
  fetcher?: (request: DiffRequest) => Promise<DiffResponse>;
  shikiClient?: ReturnType<typeof createShikiHighlightClient>;
  onBasisChange?: (basis: DiffBasis) => void;
  onIgnoreWhitespaceChange?: (ignoreWhitespace: boolean) => void;
  onViewModeChange?: (viewMode: DiffViewMode) => void;
}

const CUSTOM_RENDERER_SPEC = '__test_diff_viewer_custom_renderer__';

/** 创建内存节点树 Svelte 5 Custom Renderer，可在 Vitest Node 环境下真实运行 mount() / $effect / onclick */
function createInMemorySvelteRenderer() {
  const renderer = createRenderer<{
    fragment: TestFragmentNode;
    element: TestElementNode;
    text: TestTextNode;
    comment: TestCommentNode;
  }>({
    createFragment(): TestFragmentNode {
      return { kind: 'fragment', parent: null, children: [] };
    },
    createElement(name: string): TestElementNode {
      return {
        kind: 'element',
        tag: name,
        parent: null,
        children: [],
        attributes: new Map(),
        listeners: new Map(),
        scrollTop: 0,
      };
    },
    createText(data: string): TestTextNode {
      return { kind: 'text', parent: null, text: data };
    },
    createComment(data: string): TestCommentNode {
      return { kind: 'comment', parent: null, text: data };
    },
    getNodeType(node: TestNode): NodeType {
      return node.kind;
    },
    getText(node: TestTextNode | TestCommentNode): string | null {
      return node.text;
    },
    getAttribute(element: TestElementNode, name: string): string | null {
      return element.attributes.get(name) ?? null;
    },
    setAttribute(element: TestElementNode, key: string, value: unknown): void {
      if (value === null || value === undefined || (key === 'disabled' && value === false)) {
        element.attributes.delete(key);
        return;
      }
      element.attributes.set(key, String(value));
    },
    removeAttribute(element: TestElementNode, name: string): void {
      element.attributes.delete(name);
    },
    hasAttribute(element: TestElementNode, name: string): boolean {
      return element.attributes.has(name);
    },
    setText(node: TestTextNode, text: string): void {
      node.text = text;
    },
    getFirstChild(parent: TestParentNode): TestNode | null {
      return parent.children[0] ?? null;
    },
    getLastChild(parent: TestParentNode): TestNode | null {
      return parent.children[parent.children.length - 1] ?? null;
    },
    getNextSibling(node: TestChildNode): TestNode | null {
      const parent = node.parent;
      if (parent === null) {
        return null;
      }
      const idx = parent.children.indexOf(node);
      return idx >= 0 && idx + 1 < parent.children.length ? parent.children[idx + 1] : null;
    },
    insert(parent: TestParentNode, node: TestNode, anchor: TestChildNode | null): void {
      const items: TestChildNode[] =
        node.kind === 'fragment' ? node.children.splice(0, node.children.length) : [node];
      for (const item of items) {
        if (item.parent !== null) {
          const oldIdx = item.parent.children.indexOf(item);
          if (oldIdx >= 0) {
            item.parent.children.splice(oldIdx, 1);
          }
        }
        item.parent = parent;
      }
      if (anchor === null) {
        parent.children.push(...items);
        return;
      }
      const anchorIdx = parent.children.indexOf(anchor);
      if (anchorIdx >= 0) {
        parent.children.splice(anchorIdx, 0, ...items);
      } else {
        parent.children.push(...items);
      }
    },
    remove(node: TestChildNode): void {
      const parent = node.parent;
      if (parent === null) {
        return;
      }
      const idx = parent.children.indexOf(node);
      if (idx >= 0) {
        parent.children.splice(idx, 1);
      }
      node.parent = null;
    },
    getParent(node: TestChildNode): TestNode | null {
      return node.parent;
    },
    addEventListener(
      target: TestElementNode,
      type: string,
      handler: (...args: unknown[]) => unknown,
    ): void {
      let set = target.listeners.get(type);
      if (!set) {
        set = new Set();
        target.listeners.set(type, set);
      }
      set.add(handler);
    },
    removeEventListener(
      target: TestElementNode,
      type: string,
      handler: (...args: unknown[]) => unknown,
    ): void {
      target.listeners.get(type)?.delete(handler);
    },
  });

  function findByTestId(root: TestParentNode, testId: string): TestElementNode | null {
    for (const child of root.children) {
      if (child.kind !== 'element') {
        continue;
      }
      if (child.attributes.get('data-testid') === testId) {
        return child;
      }
      const nested = findByTestId(child, testId);
      if (nested !== null) {
        return nested;
      }
    }
    return null;
  }

  function collectTextContent(node: TestNode): string {
    if (node.kind === 'text') {
      return node.text;
    }
    if (node.kind === 'comment') {
      return '';
    }
    return node.children.map((child) => collectTextContent(child)).join('');
  }

  function clickElement(el: TestElementNode): void {
    const handlers = el.listeners.get('click');
    if (!handlers || handlers.size === 0) {
      throw new Error(
        `Expected click listener on element data-testid="${el.attributes.get('data-testid') ?? el.tag}"`,
      );
    }
    for (const handler of [...handlers]) {
      handler({ target: el, currentTarget: el });
    }
    flushSync();
  }

  return {
    renderer,
    createHostRoot: () => renderer.createElement('div'),
    findByTestId,
    collectTextContent,
    clickElement,
  };
}

/** 跳过字符串字面量，返回闭合引号之后的位置 */
function advancePastQuotedString(source: string, quoteIndex: number): number {
  const quote = source[quoteIndex];
  let idx = quoteIndex + 1;
  while (idx < source.length) {
    const ch = source[idx];
    if (ch === '\\') {
      idx += 2;
      continue;
    }
    if (ch === quote) {
      return idx + 1;
    }
    idx += 1;
  }
  throw new Error('Unterminated string literal in compiled Svelte output');
}

/** 将 Svelte 5 客户端编译产物中的顶层 ESM import/export 重写为依赖注入工厂体（仅用于真实客户端挂载测试） */
function rewriteCompiledClientModuleToFactory(compiledJs: string): string {
  let cursor = 0;
  const len = compiledJs.length;
  const prelude: string[] = [];

  while (cursor < len) {
    while (cursor < len && /\s/.test(compiledJs[cursor])) {
      cursor += 1;
    }
    if (compiledJs.startsWith('//', cursor)) {
      const nl = compiledJs.indexOf('\n', cursor);
      cursor = nl < 0 ? len : nl + 1;
      continue;
    }
    if (compiledJs.startsWith('/*', cursor)) {
      const end = compiledJs.indexOf('*/', cursor + 2);
      cursor = end < 0 ? len : end + 2;
      continue;
    }
    if (!/^import(?:\s|['"{*])/.test(compiledJs.slice(cursor, cursor + 8))) {
      break;
    }

    // 扫描完整 import 语句直到模块路径字符串闭合及可选分号，避免受注释或分号风格影响
    let scan = cursor + 'import'.length;
    let stmtEnd = -1;
    while (scan < len) {
      const ch = compiledJs[scan];
      if (ch === '\'' || ch === '"') {
        scan = advancePastQuotedString(compiledJs, scan);
        while (scan < len && (compiledJs[scan] === ' ' || compiledJs[scan] === '\t')) {
          scan += 1;
        }
        if (compiledJs[scan] === ';') {
          scan += 1;
        }
        stmtEnd = scan;
        break;
      }
      if (compiledJs.startsWith('//', scan)) {
        const nl = compiledJs.indexOf('\n', scan);
        scan = nl < 0 ? len : nl + 1;
        continue;
      }
      if (compiledJs.startsWith('/*', scan)) {
        const end = compiledJs.indexOf('*/', scan + 2);
        scan = end < 0 ? len : end + 2;
        continue;
      }
      scan += 1;
    }
    if (stmtEnd < 0) {
      throw new Error('Unexpected unterminated import statement in compiled Svelte output');
    }

    const stmt = compiledJs
      .slice(cursor, stmtEnd)
      .replace(/;+\s*$/, '')
      .trim();
    cursor = stmtEnd;

    if (/^import\s+['"]([^'"]+)['"]$/.test(stmt)) {
      continue;
    }

    const nsMatch = /^import\s+\*\s+as\s+([A-Za-z0-9_$]+)\s+from\s+['"]([^'"]+)['"]$/.exec(stmt);
    if (nsMatch) {
      prelude.push(`const ${nsMatch[1]} = __require(${JSON.stringify(nsMatch[2])});`);
      continue;
    }

    const mixedMatch =
      /^import\s+([A-Za-z0-9_$]+)\s*,\s*\{([\s\S]*?)\}\s*from\s+['"]([^'"]+)['"]$/.exec(stmt);
    if (mixedMatch) {
      const bindings = mixedMatch[2]
        .split(',')
        .map((part) => part.trim())
        .filter((part) => part.length > 0)
        .map((part) => part.replace(/\s+as\s+/, ': '))
        .join(', ');
      prelude.push(
        `const ${mixedMatch[1]} = __require(${JSON.stringify(mixedMatch[3])}).default;`,
      );
      if (bindings.length > 0) {
        prelude.push(`const { ${bindings} } = __require(${JSON.stringify(mixedMatch[3])});`);
      }
      continue;
    }

    const namedMatch = /^import\s*\{([\s\S]*?)\}\s*from\s+['"]([^'"]+)['"]$/.exec(stmt);
    if (namedMatch) {
      const bindings = namedMatch[1]
        .split(',')
        .map((part) => part.trim())
        .filter((part) => part.length > 0)
        .map((part) => part.replace(/\s+as\s+/, ': '))
        .join(', ');
      if (bindings.length > 0) {
        prelude.push(`const { ${bindings} } = __require(${JSON.stringify(namedMatch[2])});`);
      }
      continue;
    }

    const defaultMatch = /^import\s+([A-Za-z0-9_$]+)\s+from\s+['"]([^'"]+)['"]$/.exec(stmt);
    if (defaultMatch) {
      prelude.push(
        `const ${defaultMatch[1]} = __require(${JSON.stringify(defaultMatch[2])}).default;`,
      );
      continue;
    }

    throw new Error(`Unsupported import statement in compiled Svelte output: ${stmt}`);
  }

  let body = compiledJs.slice(cursor);
  body = body.replace(/^export\s+((?:async\s+)?function|const|let)\b/gm, '$1');
  const defaultFnRe = /^export\s+default\s+function\s+([A-Za-z0-9_$]+)\b/m;
  const defaultFnMatch = defaultFnRe.exec(body);
  if (defaultFnMatch) {
    body = body.replace(defaultFnRe, 'function $1');
    return `'use strict';\n${prelude.join('\n')}\n${body}\nreturn ${defaultFnMatch[1]};`;
  }
  const defaultExportRe = /^export\s+default\s+([A-Za-z0-9_$]+)\s*;?/m;
  if (!defaultExportRe.test(body)) {
    throw new Error('Expected "export default <Component>;" in compiled Svelte output');
  }
  body = body.replace(defaultExportRe, 'return $1;');
  return `'use strict';\n${prelude.join('\n')}\n${body}`;
}

/** 从真实磁盘源码按客户端模式编译并加载 DiffViewer.svelte + UnifiedDiff.svelte，复用 Vitest 同一 Svelte 5 运行时 */
async function compileClientDiffViewerForMount(
  renderer: ReturnType<typeof createInMemorySvelteRenderer>['renderer'],
): Promise<Component<ClientDiffViewerProps, Record<string, never>>> {
  const internalClientSpec = ['svelte', 'internal', 'client'].join('/');
  const svelteInternalClient: unknown = await import(internalClientSpec);

  const unifiedSource = fs.readFileSync(
    path.join(REPO_ROOT, 'src/components/diff-viewer/UnifiedDiff.svelte'),
    'utf8',
  );
  const unifiedCompiled = compile(unifiedSource, {
    filename: 'UnifiedDiff.svelte',
    generate: 'client',
    dev: false,
    discloseVersion: false,
    experimental: {
      customRenderer: CUSTOM_RENDERER_SPEC,
    },
  });

  const diffPreviewHandlesModule: unknown = await import(
    '../../src/components/diff-viewer/diffPreviewHandles'
  );
  const diffViewerPropSyncModule: unknown = await import(
    '../../src/components/diff-viewer/diffViewerPropSync'
  );
  const hunkActionsModelModule: unknown = await import(
    '../../src/components/diff-viewer/hunkActionsModel'
  );

  const sharedDeps: Record<string, unknown> = {
    [CUSTOM_RENDERER_SPEC]: { default: renderer },
    'svelte/internal/client': svelteInternalClient,
    svelte: svelteRuntime,
    '@tanstack/svelte-virtual': tanstackVirtualModule,
    '$lib/ipc': ipcModule,
    './shiki.worker': shikiWorkerModule,
    './unifiedDiffFormat': UnifiedDiffFormatModule,
    './unifiedDiffRows': UnifiedDiffRowsModule,
    './diffViewerModel': DiffViewerModelModule,
    './diffBasisModel': DiffBasisModelModule,
    './diffViewerController': DiffViewerControllerModule,
    './diffPreviewHandles': diffPreviewHandlesModule,
    './diffViewerPropSync': diffViewerPropSyncModule,
    './hunkActionsModel': hunkActionsModelModule,
  };

  const resolveDep = (deps: Record<string, unknown>, specifier: string): unknown => {
    if (!Object.prototype.hasOwnProperty.call(deps, specifier)) {
      throw new Error(`Missing test dependency for compiled Svelte module: "${specifier}"`);
    }
    return deps[specifier];
  };

  const compileLocalClientComponent = (
    filename: string,
    deps: Record<string, unknown>,
  ): unknown => {
    const source = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/diff-viewer', filename),
      'utf8',
    );
    const compiled = compile(source, {
      filename,
      generate: 'client',
      dev: false,
      discloseVersion: false,
      experimental: {
        customRenderer: CUSTOM_RENDERER_SPEC,
      },
    });
    const factory = new Function(
      '__require',
      rewriteCompiledClientModuleToFactory(compiled.js.code),
    ) as (req: (spec: string) => unknown) => unknown;
    return factory((spec) => resolveDep(deps, spec));
  };

  const clientHunkActions = compileLocalClientComponent(
    'HunkActions.svelte',
    sharedDeps,
  );
  const clientHunkDiscardDialog = compileLocalClientComponent(
    'HunkDiscardDialog.svelte',
    sharedDeps,
  );
  const unifiedDeps: Record<string, unknown> = {
    ...sharedDeps,
    './HunkActions.svelte': { default: clientHunkActions },
  };
  const unifiedFactory = new Function(
    '__require',
    rewriteCompiledClientModuleToFactory(unifiedCompiled.js.code),
  ) as (req: (spec: string) => unknown) => unknown;
  const clientUnifiedDiff = unifiedFactory((spec) => resolveDep(unifiedDeps, spec));

  const bodyDeps: Record<string, unknown> = {
    ...unifiedDeps,
    './UnifiedDiff.svelte': {
      ...UnifiedDiffModule,
      default: clientUnifiedDiff,
    },
  };
  const clientDiffViewerToolbar = compileLocalClientComponent(
    'DiffViewerToolbar.svelte',
    sharedDeps,
  );
  const clientDiffViewerBody = compileLocalClientComponent(
    'DiffViewerBody.svelte',
    bodyDeps,
  );

  const diffViewerSource = fs.readFileSync(
    path.join(REPO_ROOT, 'src/components/diff-viewer/DiffViewer.svelte'),
    'utf8',
  );
  const diffViewerCompiled = compile(diffViewerSource, {
    filename: 'DiffViewer.svelte',
    generate: 'client',
    dev: false,
    discloseVersion: false,
    experimental: {
      customRenderer: CUSTOM_RENDERER_SPEC,
    },
  });

  const viewerDeps: Record<string, unknown> = {
    ...bodyDeps,
    './DiffViewerToolbar.svelte': { default: clientDiffViewerToolbar },
    './DiffViewerBody.svelte': { default: clientDiffViewerBody },
    './HunkDiscardDialog.svelte': { default: clientHunkDiscardDialog },
  };

  const viewerFactory = new Function(
    '__require',
    rewriteCompiledClientModuleToFactory(diffViewerCompiled.js.code),
  ) as (req: (spec: string) => unknown) => unknown;
  const compiledViewer: unknown = viewerFactory((spec) => resolveDep(viewerDeps, spec));
  if (typeof compiledViewer !== 'function') {
    throw new Error('Expected compiled client DiffViewer default export to be a component function');
  }
  return compiledViewer as Component<ClientDiffViewerProps, Record<string, never>>;
}

async function flushMicrotasks(rounds = 6): Promise<void> {
  for (let i = 0; i < rounds; i += 1) {
    await Promise.resolve();
  }
}

describe('10E.1 双基准切换（Staged ↔ Unstaged）与 Ignore Whitespace（a07）', () => {
  it('同一文件依次写 A/B/C 时切换 Unstaged 与 Staged 及 Ignore Whitespace 精确透传请求并更新渲染', async () => {
    const requests: DiffRequest[] = [];
    const controller = createDiffViewerController({
      shikiClient: createShikiHighlightClient({
        inlineEngine: createShikiHighlightEngine(),
      }),
      fetcher: async (req) => {
        requests.push(req);
        if (req.basis === 'Staged') {
          return makeTextDiffResponse({
            repoId: req.repoId,
            repoPath: req.repoPath,
            displayPath: req.repoPath,
            basis: 'Staged',
            ignoreWhitespace: req.ignoreWhitespace,
            stateVersion: req.stateVersion,
            indexVersion: req.indexVersion,
            requestId: req.requestId,
            sourceFingerprint: `sha256:staged-${req.ignoreWhitespace ? 'iw' : 'raw'}`,
            oldPath: 'src/old-greet.ts',
            newPath: 'src/greet.ts',
            oldMode: '100644',
            newMode: '100755',
            lines: [
              {
                kind: 'Deletion',
                hunkId: 'hunk-0',
                oldLineNumber: 1,
                newLineNumber: null,
                content: 'const value = "A";',
              },
              {
                kind: 'Addition',
                hunkId: 'hunk-0',
                oldLineNumber: null,
                newLineNumber: 1,
                content: 'const value = "B";',
              },
            ],
          });
        }
        return makeTextDiffResponse({
          repoId: req.repoId,
          repoPath: req.repoPath,
          displayPath: req.repoPath,
          basis: 'Unstaged',
          ignoreWhitespace: req.ignoreWhitespace,
          stateVersion: req.stateVersion,
          indexVersion: req.indexVersion,
          requestId: req.requestId,
          sourceFingerprint: `sha256:unstaged-${req.ignoreWhitespace ? 'iw' : 'raw'}`,
          lines: [
            {
              kind: 'Deletion',
              hunkId: 'hunk-0',
              oldLineNumber: 1,
              newLineNumber: null,
              content: 'const value = "B";',
            },
            {
              kind: 'Addition',
              hunkId: 'hunk-0',
              oldLineNumber: null,
              newLineNumber: 1,
              content: 'const value = "C";',
            },
          ],
        });
      },
    });

    const target: DiffSelectionTarget = {
      repoId: 'repo-10e1',
      repoPath: 'src/greet.ts',
      displayPath: 'src/greet.ts',
      stateVersion: 12,
      indexVersion: 5,
    };

    // 1. 默认 Unstaged：展示 B -> C
    const unstagedRes = await controller.setTarget(target);
    expect(unstagedRes?.basis).toBe('Unstaged');
    expect(requests).toHaveLength(1);
    expect(requests[0]?.basis).toBe('Unstaged');
    expect(requests[0]?.ignoreWhitespace).toBe(false);
    expect(requests[0]?.requestId).toBeTruthy();
    expect(controller.getState().activeDiff?.lines.map((l) => l.content)).toEqual([
      'const value = "B";',
      'const value = "C";',
    ]);

    // 2. 切换至 Staged：展示 A -> B，并呈现重命名与权限变化元信息
    const stagedRes = await controller.setBasis('Staged');
    expect(stagedRes?.basis).toBe('Staged');
    expect(requests).toHaveLength(2);
    expect(requests[1]?.basis).toBe('Staged');
    expect(requests[1]?.ignoreWhitespace).toBe(false);
    expect(requests[1]?.requestId).not.toBe(requests[0]?.requestId);
    expect(controller.getState().activeDiff?.lines.map((l) => l.content)).toEqual([
      'const value = "A";',
      'const value = "B";',
    ]);

    // 3. 开启 Ignore Whitespace：触发新请求并透传 ignoreWhitespace: true
    const iwRes = await controller.setIgnoreWhitespace(true);
    expect(iwRes?.ignoreWhitespace).toBe(true);
    expect(requests).toHaveLength(3);
    expect(requests[2]?.basis).toBe('Staged');
    expect(requests[2]?.ignoreWhitespace).toBe(true);

    await controller.waitForHighlight();

    // 4. SSR 验证 DiffViewer 工具条、重命名、权限变化、基准激活态与忽略空白提示条
    const rendered = render(DiffViewer, {
      props: { controller },
    });
    expect(rendered.body).toContain('data-focus-scope="diff_viewer"');
    expect(extractTagByTestId(rendered.body, 'diff-viewer-root')).toContain('data-basis="Staged"');
    expect(extractTagByTestId(rendered.body, 'diff-viewer-root')).toContain(
      'data-ignore-whitespace="true"',
    );
    expect(extractTagByTestId(rendered.body, 'diff-basis-staged')).toContain(
      'aria-pressed="true"',
    );
    expect(extractTagByTestId(rendered.body, 'diff-basis-unstaged')).toContain(
      'aria-pressed="false"',
    );
    expect(extractTagByTestId(rendered.body, 'diff-ignore-whitespace-toggle')).toContain(
      'aria-pressed="true"',
    );
    expect(rendered.body).toContain('data-testid="diff-meta-rename"');
    expect(rendered.body).toContain('src/old-greet.ts → src/greet.ts');
    expect(rendered.body).toContain('data-testid="diff-meta-mode"');
    expect(rendered.body).toContain('100644 → 100755');
    expect(rendered.body).toContain('data-testid="unified-diff-ignore-whitespace-banner"');

    // 5. 关闭 Ignore Whitespace 并切回 Unstaged
    await controller.setIgnoreWhitespace(false);
    await controller.setBasis('Unstaged');
    expect(requests).toHaveLength(5);
    expect(requests[4]?.basis).toBe('Unstaged');
    expect(requests[4]?.ignoreWhitespace).toBe(false);

    controller.dispose();
  });
});

describe('10E.1 严格竞态保护：过期版本、错配 requestId/指纹与快切迟到响应丢弃（a07）', () => {
  it('validateDiffResponse 精确拦截全部失配字段（requestId / stateVersion / indexVersion / sourceFingerprint 等）', () => {
    const expected: ExpectedDiffResponseContext = {
      repoId: 'repo-a',
      repoPath: 'src/a.ts',
      basis: 'Unstaged',
      ignoreWhitespace: false,
      stateVersion: 10,
      indexVersion: 4,
      requestId: 'req-42',
      hunkIndex: 1,
      chunkIndex: 2,
      expectedSourceFingerprint: 'sha256:expected-fp',
    };

    const validResponse = makeTextDiffResponse({
      repoId: 'repo-a',
      repoPath: 'src/a.ts',
      basis: 'Unstaged',
      ignoreWhitespace: false,
      stateVersion: 10,
      indexVersion: 4,
      requestId: 'req-42',
      sourceFingerprint: 'sha256:expected-fp',
      chunkIndex: 2,
      chunks: [
        {
          hunkId: 'hunk-1',
          hunkIndex: 1,
          chunkIndex: 2,
          totalChunks: 3,
          offsetLines: 1000,
          offsetBytes: 4096,
          lineCount: 10,
          byteSize: 200,
        },
      ],
    });

    expect(validateDiffResponse(validResponse, expected)).toEqual({
      valid: true,
      reason: null,
    });
    expect(validateDiffResponse(validResponse, null)).toEqual({
      valid: false,
      reason: 'missing_target',
    });
    expect(
      validateDiffResponse({ ...validResponse, repoId: 'repo-other' }, expected).reason,
    ).toBe('repo_mismatch');
    expect(
      validateDiffResponse({ ...validResponse, repoPath: 'src/b.ts' }, expected).reason,
    ).toBe('path_mismatch');
    expect(
      validateDiffResponse({ ...validResponse, basis: 'Staged' }, expected).reason,
    ).toBe('basis_mismatch');
    expect(
      validateDiffResponse({ ...validResponse, ignoreWhitespace: true }, expected).reason,
    ).toBe('ignore_whitespace_mismatch');
    expect(
      validateDiffResponse({ ...validResponse, stateVersion: 9 }, expected).reason,
    ).toBe('stale_state_version');
    expect(
      validateDiffResponse({ ...validResponse, indexVersion: 3 }, expected).reason,
    ).toBe('stale_index_version');
    expect(
      validateDiffResponse({ ...validResponse, requestId: 'req-old' }, expected).reason,
    ).toBe('request_id_mismatch');
    expect(
      validateDiffResponse({ ...validResponse, requestId: null }, expected).reason,
    ).toBe('request_id_mismatch');
    expect(
      validateDiffResponse(
        { ...validResponse, sourceFingerprint: 'sha256:mutated-fp' },
        expected,
      ).reason,
    ).toBe('source_fingerprint_mismatch');
    expect(
      validateDiffResponse({ ...validResponse, chunkIndex: 0 }, expected).reason,
    ).toBe('chunk_index_mismatch');
    expect(
      validateDiffResponse(
        {
          ...validResponse,
          chunks: [{ ...validResponse.chunks[0], hunkIndex: 0, hunkId: 'hunk-0' }],
        },
        expected,
      ).reason,
    ).toBe('hunk_index_mismatch');
  });

  it('快速切换文件 A -> B 时，A 的迟到响应与迟到异常均被严格丢弃，绝不覆盖 B 视图', async () => {
    const resolvers = new Map<
      string,
      {
        resolve: (res: DiffResponse) => void;
        reject: (err: CommandError) => void;
        req: DiffRequest;
      }
    >();

    const controller = createDiffViewerController({
      fetcher: (req) =>
        new Promise<DiffResponse>((resolve, reject) => {
          resolvers.set(req.repoPath, { resolve, reject, req });
        }),
    });

    // 1. 选中 file-a.ts（慢请求挂起）
    const pendingA = controller.setTarget({
      repoId: 'repo-race',
      repoPath: 'src/file-a.ts',
      stateVersion: 20,
      indexVersion: 7,
    });
    expect(controller.getState().loading).toBe(true);

    // 2. 在 A 未返回前立刻切换到 file-b.ts（快请求先完成）
    const pendingB = controller.setTarget({
      repoId: 'repo-race',
      repoPath: 'src/file-b.ts',
      stateVersion: 20,
      indexVersion: 7,
    });

    const entryB = resolvers.get('src/file-b.ts');
    expect(entryB).toBeDefined();
    entryB?.resolve(
      makeTextDiffResponse({
        repoId: 'repo-race',
        repoPath: 'src/file-b.ts',
        displayPath: 'src/file-b.ts',
        stateVersion: 20,
        indexVersion: 7,
        requestId: entryB.req.requestId,
        sourceFingerprint: 'sha256:fp-b',
        lines: [
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 1,
            content: 'const winner = "file-b";',
          },
        ],
      }),
    );

    const resB = await pendingB;
    expect(resB?.repoPath).toBe('src/file-b.ts');
    expect(controller.getState().activeDiff?.repoPath).toBe('src/file-b.ts');
    expect(controller.getState().activeDiff?.sourceFingerprint).toBe('sha256:fp-b');

    // 3. 随后 file-a.ts 的迟到响应到达：必须被丢弃且绝不覆盖 file-b.ts
    const entryA = resolvers.get('src/file-a.ts');
    expect(entryA).toBeDefined();
    entryA?.resolve(
      makeTextDiffResponse({
        repoId: 'repo-race',
        repoPath: 'src/file-a.ts',
        displayPath: 'src/file-a.ts',
        stateVersion: 20,
        indexVersion: 7,
        requestId: entryA.req.requestId,
        sourceFingerprint: 'sha256:fp-a',
      }),
    );

    const resA = await pendingA;
    expect(resA).toBeNull();
    expect(controller.getState().activeDiff?.repoPath).toBe('src/file-b.ts');
    expect(controller.getState().activeDiff?.sourceFingerprint).toBe('sha256:fp-b');
    expect(controller.getState().droppedStaleCount).toBe(1);

    // 4. 外部注入过期 stateVersion / 错配 requestId 同样被拒收
    const staleReject = controller.applyExternalResponse(
      makeTextDiffResponse({
        repoId: 'repo-race',
        repoPath: 'src/file-b.ts',
        stateVersion: 19,
        indexVersion: 7,
        requestId: entryB?.req.requestId ?? 'req',
      }),
      { requestId: entryB?.req.requestId ?? 'req' },
    );
    expect(staleReject.valid).toBe(false);
    expect(staleReject.reason).toBe('stale_state_version');
    expect(controller.getState().activeDiff?.sourceFingerprint).toBe('sha256:fp-b');

    // 5. 切到 file-c.ts（慢请求挂起并最终失败）再立刻切到 file-d.ts（成功）：C 的迟到失败绝不污染 D
    const pendingC = controller.setTarget({
      repoId: 'repo-race',
      repoPath: 'src/file-c.ts',
      stateVersion: 21,
      indexVersion: 7,
    });
    const pendingD = controller.setTarget({
      repoId: 'repo-race',
      repoPath: 'src/file-d.ts',
      stateVersion: 21,
      indexVersion: 7,
    });
    const entryD = resolvers.get('src/file-d.ts');
    entryD?.resolve(
      makeTextDiffResponse({
        repoId: 'repo-race',
        repoPath: 'src/file-d.ts',
        displayPath: 'src/file-d.ts',
        stateVersion: 21,
        indexVersion: 7,
        requestId: entryD.req.requestId,
        sourceFingerprint: 'sha256:fp-d',
      }),
    );
    await pendingD;

    resolvers.get('src/file-c.ts')?.reject({
      code: 'StaleState',
      message: 'late error from file-c',
      retryable: true,
      details: null,
    });
    await pendingC;

    expect(controller.getState().activeDiff?.repoPath).toBe('src/file-d.ts');
    expect(controller.getState().error).toBeNull();

    controller.dispose();
  });
});

describe('10E.1 大体积摘要模式与按块展开完整性（a08）', () => {
  it('展示 summaryOnly 与三维 truncatedReasons，支持逐块展开、展开中状态感知、指纹漂移拒收与失败重试', async () => {
    const chunks: DiffChunkSlice[] = [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 2,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 2,
        byteSize: 64,
      },
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 1,
        totalChunks: 2,
        offsetLines: 2,
        offsetBytes: 64,
        lineCount: 2,
        byteSize: 64,
      },
      {
        hunkId: 'hunk-1',
        hunkIndex: 1,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 2,
        byteSize: 48,
      },
    ];

    const chunkLinesMap = new Map<string, DiffLine[]>([
      [
        '0:0',
        [
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 1,
            content: '/* chunk-0 start comment',
          },
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 2,
            content: '   inside chunk-0 comment',
          },
        ],
      ],
      [
        '0:1',
        [
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 3,
            content: '   chunk-1 end comment */',
          },
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 4,
            content: 'export const chunkOneReady = true;',
          },
        ],
      ],
      [
        '1:0',
        [
          {
            kind: 'Context',
            hunkId: 'hunk-1',
            oldLineNumber: 100,
            newLineNumber: 104,
            content: 'function secondHunk(): number {',
          },
          {
            kind: 'Addition',
            hunkId: 'hunk-1',
            oldLineNumber: null,
            newLineNumber: 105,
            content: '  return 42;',
          },
        ],
      ],
    ]);

    let failNextChunk10 = true;
    let mutateFingerprintFor01 = true;
    const deferred00: { resolve: ((res: DiffResponse) => void) | null } = { resolve: null };
    const chunkRequests: DiffRequest[] = [];

    const controller = createDiffViewerController({
      shikiClient: createShikiHighlightClient({
        inlineEngine: createShikiHighlightEngine(),
      }),
      fetcher: async (req) => {
        if (req.hunkIndex === undefined || req.hunkIndex === null) {
          return makeTextDiffResponse({
            repoId: req.repoId,
            repoPath: req.repoPath,
            displayPath: req.repoPath,
            stateVersion: req.stateVersion,
            indexVersion: req.indexVersion,
            requestId: req.requestId,
            sourceFingerprint: 'sha256:summary-v1',
            summaryOnly: true,
            truncatedReasons: ['MaxLines', 'MaxBytes', 'MaxLineChars'],
            totalLines: 4200,
            totalBytes: 700_000,
            maxLineChars: 3500,
            hunkCount: 2,
            chunkIndex: 0,
            totalChunks: chunks.length,
            lines: [],
            chunks,
          });
        }

        chunkRequests.push(req);
        const key = makeChunkKey(req.hunkIndex, req.chunkIndex ?? 0);

        if (key === '1:0' && failNextChunk10) {
          failNextChunk10 = false;
          const err: CommandError = {
            code: 'IoError',
            message: 'Simulated chunk read failure',
            retryable: true,
            details: null,
          };
          throw err;
        }

        const targetSlices = chunks.filter((s) => s.hunkIndex === req.hunkIndex);
        const targetSlice = targetSlices.find((s) => s.chunkIndex === (req.chunkIndex ?? 0));
        const response: DiffResponse = makeTextDiffResponse({
          repoId: req.repoId,
          repoPath: req.repoPath,
          displayPath: req.repoPath,
          stateVersion: req.stateVersion,
          indexVersion: req.indexVersion,
          requestId: req.requestId,
          sourceFingerprint:
            key === '0:1' && mutateFingerprintFor01
              ? 'sha256:drifted-fp'
              : 'sha256:summary-v1',
          summaryOnly: false,
          truncatedReasons: ['MaxLines', 'MaxBytes', 'MaxLineChars'],
          totalLines: 4200,
          totalBytes: 700_000,
          maxLineChars: 3500,
          hunkCount: 2,
          chunkIndex: req.chunkIndex ?? 0,
          totalChunks: targetSlice?.totalChunks ?? 1,
          offsetLines: targetSlice?.offsetLines ?? 0,
          offsetBytes: targetSlice?.offsetBytes ?? 0,
          lines: chunkLinesMap.get(key) ?? [],
          chunks: targetSlices,
        });

        if (key === '0:0') {
          return await new Promise<DiffResponse>((resolve) => {
            deferred00.resolve = resolve;
          }).then(() => response);
        }

        return response;
      },
    });

    await controller.setTarget({
      repoId: 'repo-big',
      repoPath: 'src/large.ts',
      stateVersion: 8,
      indexVersion: 3,
    });

    // 1. 初始摘要态：展示三个截断原因、已展开 0/3 分片，尚未挂载任何代码行
    const summaryRender = render(DiffViewer, { props: { controller } });
    expect(summaryRender.body).toContain('data-testid="unified-diff-summary-banner"');
    expect(summaryRender.body).toContain('data-truncated-reason="MaxLines"');
    expect(summaryRender.body).toContain('data-truncated-reason="MaxBytes"');
    expect(summaryRender.body).toContain('data-truncated-reason="MaxLineChars"');
    expect(summaryRender.body).toContain('已展开 0 / 3 分片');
    expect(summaryRender.body).toContain('data-testid="diff-expand-chunk-btn-0-0"');
    expect(summaryRender.body).toContain('data-testid="diff-expand-chunk-btn-0-1"');
    expect(summaryRender.body).toContain('data-testid="diff-expand-chunk-btn-1-0"');
    expect(summaryRender.body).not.toContain('data-testid="diff-line-row"');

    // 2. 触发分片 0:0 展开，检查展开中状态与并发防重入
    const expanding00 = controller.expandChunk(chunks[0]);
    expect(controller.getState().expandingChunkKeys.has('0:0')).toBe(true);
    const loadingChunkRender = render(DiffViewer, { props: { controller } });
    expect(loadingChunkRender.body).toContain('正在加载分片...');
    expect(extractTagByTestId(loadingChunkRender.body, 'diff-expand-chunk-btn-0-0')).toContain(
      'disabled',
    );

    // 并发重复点击同一分片直接忽略不重复请求
    const duplicate00 = await controller.expandChunk(chunks[0]);
    expect(duplicate00).toBeNull();
    expect(chunkRequests).toHaveLength(1);

    expect(deferred00.resolve).not.toBeNull();
    deferred00.resolve?.(makeTextDiffResponse());
    const expanded00 = await expanding00;
    expect(expanded00?.lines).toHaveLength(2);
    expect(controller.getState().expandingChunkKeys.has('0:0')).toBe(false);
    expect(controller.getState().expandedChunks.get('0:0')).toHaveLength(2);

    // 3. 展开分片 0:1 时收到指纹漂移响应 -> 必须被严格拒收不拼接
    const drifted01 = await controller.expandChunk(chunks[1]);
    expect(drifted01).toBeNull();
    expect(controller.getState().expandedChunks.has('0:1')).toBe(false);
    expect(controller.getState().lastDroppedReason).toBe('source_fingerprint_mismatch');

    // 指纹一致后成功展开 0:1
    mutateFingerprintFor01 = false;
    const expanded01 = await controller.expandChunk(chunks[1]);
    expect(expanded01?.lines).toHaveLength(2);
    expect(controller.getState().expandedChunks.get('0:1')).toHaveLength(2);

    // 4. 展开分片 1:0 首次失败 -> 记录结构化错误并可重试成功
    const failed10 = await controller.expandChunk(chunks[2]);
    expect(failed10).toBeNull();
    expect(controller.getState().chunkErrors.get('1:0')?.code).toBe('IoError');

    const errorChunkRender = render(DiffViewer, { props: { controller } });
    expect(errorChunkRender.body).toContain('data-testid="diff-chunk-error-1-0"');
    expect(errorChunkRender.body).toContain('重试展开分片');

    const retried10 = await controller.expandChunk(chunks[2]);
    expect(retried10?.lines).toHaveLength(2);
    expect(controller.getState().chunkErrors.has('1:0')).toBe(false);
    expect(controller.getState().expandedChunks.size).toBe(3);

    await controller.waitForHighlight();

    // 5. 全部分片展开后完整性核对：全部 6 行代码行完整存在且 Shiki 高亮 token 已渲染上屏
    const fullRender = render(DiffViewer, { props: { controller } });
    const fullPlainText = fullRender.body.replace(/<[^>]+>/g, '');
    expect(fullRender.body).toContain('已展开 3 / 3 分片');
    expect(fullRender.body).toMatch(/class="[^"]*\bdiff-token\b[^"]*"/);
    expect(fullPlainText).toContain('/* chunk-0 start comment');
    expect(fullPlainText).toContain('chunk-1 end comment */');
    expect(fullPlainText).toContain('export const chunkOneReady = true;');
    expect(fullPlainText).toContain('function secondHunk(): number {');
    expect(fullRender.body).not.toContain('data-testid="diff-chunk-expand-row"');

    controller.dispose();
  });

  it('多 Hunk 乱序按块展开（0:0 -> 1:0 -> 0:1）保留 Hunk 0 检查点且不跨 Hunk 串态', async () => {
    const slices: DiffChunkSlice[] = [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 2,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 2,
        byteSize: 64,
      },
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 1,
        totalChunks: 2,
        offsetLines: 2,
        offsetBytes: 64,
        lineCount: 2,
        byteSize: 64,
      },
      {
        hunkId: 'hunk-1',
        hunkIndex: 1,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 1,
        byteSize: 32,
      },
    ];

    const chunkPayload = new Map<string, DiffLine[]>([
      [
        '0:0',
        [
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 1,
            content: '/* hunk-0 open block comment',
          },
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 2,
            content: 'still inside hunk-0 comment',
          },
        ],
      ],
      [
        '1:0',
        [
          {
            kind: 'Addition',
            hunkId: 'hunk-1',
            oldLineNumber: null,
            newLineNumber: 80,
            content: 'export const unrelatedHunkOne = 1;',
          },
        ],
      ],
      [
        '0:1',
        [
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 3,
            content: 'continued hunk-0 comment after hunk-1',
          },
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 4,
            content: 'close hunk-0 comment */',
          },
        ],
      ],
    ]);

    const engine = createShikiHighlightEngine();
    const shikiClient = createShikiHighlightClient({ inlineEngine: engine });
    const controller = createDiffViewerController({
      shikiClient,
      fetcher: async (req) => {
        if (req.hunkIndex === undefined || req.hunkIndex === null) {
          return makeTextDiffResponse({
            repoId: req.repoId,
            repoPath: req.repoPath,
            displayPath: req.repoPath,
            stateVersion: req.stateVersion,
            indexVersion: req.indexVersion,
            requestId: req.requestId,
            sourceFingerprint: 'sha256:multi-hunk-fp',
            summaryOnly: true,
            truncatedReasons: ['MaxLines'],
            totalLines: 3600,
            totalBytes: 120_000,
            maxLineChars: 80,
            hunkCount: 2,
            chunkIndex: 0,
            totalChunks: slices.length,
            lines: [],
            chunks: slices,
          });
        }
        const key = makeChunkKey(req.hunkIndex, req.chunkIndex ?? 0);
        const hunkSlices = slices.filter((s) => s.hunkIndex === req.hunkIndex);
        return makeTextDiffResponse({
          repoId: req.repoId,
          repoPath: req.repoPath,
          displayPath: req.repoPath,
          stateVersion: req.stateVersion,
          indexVersion: req.indexVersion,
          requestId: req.requestId,
          sourceFingerprint: 'sha256:multi-hunk-fp',
          summaryOnly: false,
          truncatedReasons: ['MaxLines'],
          totalLines: 3600,
          totalBytes: 120_000,
          maxLineChars: 80,
          hunkCount: 2,
          chunkIndex: req.chunkIndex ?? 0,
          totalChunks: hunkSlices.length,
          lines: chunkPayload.get(key) ?? [],
          chunks: hunkSlices,
        });
      },
    });

    await controller.setTarget({
      repoId: 'repo-multi',
      repoPath: 'src/multi-hunk.ts',
      stateVersion: 3,
      indexVersion: 2,
    });

    // 乱序展开：先 0:0，再 1:0（不得清空 0:0 检查点），最后 0:1
    await controller.expandChunk(slices[0]);
    await controller.waitForHighlight();
    await controller.expandChunk(slices[2]);
    await controller.waitForHighlight();
    await controller.expandChunk(slices[1]);
    await controller.waitForHighlight();

    const state = controller.getState();
    const firstNonEmptyColor = (
      tokens: readonly HighlightedToken[] | undefined,
    ): string | undefined => tokens?.find((t) => t.content.trim().length > 0)?.color;

    const hunk0Chunk0Line1Key = makeDiffLineKey(
      'hunk-0',
      0,
      1,
      chunkPayload.get('0:0')![1],
    );
    const hunk1Chunk0Line0Key = makeDiffLineKey(
      'hunk-1',
      0,
      0,
      chunkPayload.get('1:0')![0],
    );
    const hunk0Chunk1Line0Key = makeDiffLineKey(
      'hunk-0',
      1,
      0,
      chunkPayload.get('0:1')![0],
    );

    const hunk0CommentColor = firstNonEmptyColor(state.highlightedLines.get(hunk0Chunk0Line1Key));
    const hunk1KeywordColor = firstNonEmptyColor(state.highlightedLines.get(hunk1Chunk0Line0Key));
    const hunk0ContinuedColor = firstNonEmptyColor(
      state.highlightedLines.get(hunk0Chunk1Line0Key),
    );

    // Hunk 0 的 0:1 续行精确保持 Hunk 0 的块注释颜色，而非 Hunk 1 的关键字/普通代码颜色
    expect(hunk0CommentColor).toBeTruthy();
    expect(hunk1KeywordColor).toBeTruthy();
    expect(hunk1KeywordColor).not.toBe(hunk0CommentColor);
    expect(hunk0ContinuedColor).toBe(hunk0CommentColor);

    controller.dispose();
    shikiClient.dispose();
    engine.dispose();
  });
});

describe('10E.1 虚拟行视口窗口化渲染验证（a08）', () => {
  it('5,000 行大 Diff 仅计算并渲染视口附近行，视口跳转后精确切换渲染窗口', () => {
    const totalCodeLines = 5_000;
    const bigLines: DiffLine[] = [];
    for (let i = 0; i < totalCodeLines; i += 1) {
      const hunkIdx = Math.floor(i / 1_000);
      bigLines.push({
        kind: i % 3 === 0 ? 'Addition' : i % 3 === 1 ? 'Deletion' : 'Context',
        hunkId: `hunk-${hunkIdx}`,
        oldLineNumber: i % 3 === 0 ? null : i + 1,
        newLineNumber: i % 3 === 1 ? null : i + 1,
        content: `const line_${i} = ${i}; // payload row ${i}`,
      });
    }

    const largeDiff = makeTextDiffResponse({
      repoPath: 'src/massive.ts',
      displayPath: 'src/massive.ts',
      totalLines: totalCodeLines,
      totalBytes: 200_000,
      hunkCount: 5,
      summaryOnly: false,
      lines: bigLines,
      chunks: [],
    });

    const allRows = buildUnifiedDiffRows(largeDiff);
    // 5,000 行代码 + 5 个 Hunk 头 = 5,005 行
    expect(allRows).toHaveLength(5_005);

    // 1. 纯窗口算法首屏与深处跳转验证
    const topWindow = computeVirtualWindow(allRows, {
      scrollTop: 0,
      viewportHeight: 440,
      rowHeight: 22,
      overscan: 6,
    });
    expect(topWindow.totalCount).toBe(5_005);
    expect(topWindow.totalHeight).toBe(5_005 * 22);
    expect(topWindow.startIndex).toBe(0);
    expect(topWindow.endIndex).toBe(25);
    expect(topWindow.items).toHaveLength(26);

    const middleWindow = computeVirtualWindow(allRows, {
      scrollTop: 44_000, // 第 2000 行
      viewportHeight: 440,
      rowHeight: 22,
      overscan: 6,
    });
    expect(middleWindow.startIndex).toBe(1_994);
    expect(middleWindow.endIndex).toBe(2_025);
    expect(middleWindow.items).toHaveLength(32);

    // 2. UnifiedDiff SSR 验证：5,005 行仅挂载首屏窗口内的几十行 DOM
    const topSsr = render(UnifiedDiff, {
      props: {
        diff: largeDiff,
        viewportHeight: 440,
        rowHeight: 22,
        overscan: 6,
        initialScrollTop: 0,
      },
    });
    const topViewportTag = extractTagByTestId(topSsr.body, 'unified-diff-viewport');
    expect(topViewportTag).toContain('data-total-rows="5005"');
    expect(topViewportTag).toContain('data-rendered-rows="26"');
    const renderedTopLineMatches = topSsr.body.match(/data-testid="diff-line-row"/g) ?? [];
    expect(renderedTopLineMatches.length).toBeLessThan(30);
    expect(topSsr.body).toContain('line_0');
    expect(topSsr.body).not.toContain('line_2000');

    // 3. 视口跳转到第 2000 行后，仅挂载目标窗口行，不再挂载首屏行
    const midSsr = render(UnifiedDiff, {
      props: {
        diff: largeDiff,
        viewportHeight: 440,
        rowHeight: 22,
        overscan: 6,
        initialScrollTop: 44_000,
      },
    });
    const midViewportTag = extractTagByTestId(midSsr.body, 'unified-diff-viewport');
    expect(midViewportTag).toContain('data-rendered-rows="32"');
    expect(midViewportTag).toContain('data-start-index="1994"');
    expect(midSsr.body).toContain('line_2000');
    expect(midSsr.body).not.toContain('line_0');
  });
});

describe('10E.1 Shiki Worker 按需语言映射、跨行语法状态与取消防串色（a08）', () => {
  it('准确映射常见语言扩展名与特殊文件名，未知扩展名安全回退纯文本且不抛异常', () => {
    const expectedMappings: ReadonlyArray<readonly [string, string]> = [
      ['src/app.ts', 'typescript'],
      ['src/view.tsx', 'tsx'],
      ['scripts/build.mjs', 'javascript'],
      ['src/Widget.jsx', 'jsx'],
      ['src/components/DiffViewer.svelte', 'svelte'],
      ['src-tauri/src/git/reader.rs', 'rust'],
      ['package.json', 'json'],
      ['docs/PROJECT_SPEC.md', 'markdown'],
      ['src/app.css', 'css'],
      ['index.html', 'html'],
      ['src-tauri/Cargo.toml', 'toml'],
      ['.github/workflows/desktop.yml', 'yaml'],
      ['scripts/release.sh', 'bash'],
      ['tools/analyze.py', 'python'],
      ['cmd/server/main.go', 'go'],
      ['db/schema.sql', 'sql'],
      ['C:\\Users\\Dev\\SRC\\MAIN.RS', 'rust'],
      ['deploy/Dockerfile', 'dockerfile'],
      ['Makefile', 'makefile'],
      ['.env.local', 'dotenv'],
    ];

    for (const [filePath, expectedLang] of expectedMappings) {
      expect(resolveLanguageFromPath(filePath)).toBe(expectedLang);
    }

    // 未知扩展名与无扩展名安全回退纯文本
    expect(resolveLanguageFromPath('data/custom.unknownext')).toBe(PLAIN_TEXT_LANGUAGE);
    expect(resolveLanguageFromPath('README')).toBe(PLAIN_TEXT_LANGUAGE);
    expect(resolveLanguageFromPath('')).toBe(PLAIN_TEXT_LANGUAGE);
    expect(resolveLanguageFromPath('archive.weird_fmt_123')).toBe(PLAIN_TEXT_LANGUAGE);
  });

  it('真实 Shiki v3 按需加载语言、延续跨行多行注释与模板字符串 GrammarState，双轨隔离不串状态', async () => {
    const engine = createShikiHighlightEngine({ maxLineLength: 200 });

    // 初始零语言加载（真正按需）
    expect(engine.getLoadedLanguages()).toHaveLength(0);

    // 1. 未知语言文件直接回退纯文本，不触发任何语言加载且不抛异常
    const plainRes = await engine.highlight({
      requestId: 'req-plain',
      epoch: 1,
      contextKey: 'ctx-plain',
      filePath: 'notes/demo.unknownext',
      lines: [{ lineKey: 'p0', content: 'raw unknown syntax /* not ts */' }],
    });
    expect(plainRes.type).toBe('result');
    if (plainRes.type === 'result') {
      expect(plainRes.language).toBe(PLAIN_TEXT_LANGUAGE);
      expect(plainRes.fallbackPlainText).toBe(true);
      expect(plainRes.lines.p0).toEqual([
        { content: 'raw unknown syntax /* not ts */', offset: 0 },
      ]);
    }
    expect(engine.getLoadedLanguages()).toHaveLength(0);

    // 2. 分块跨行多行注释：Chunk 0 打开 `/*` 未闭合 -> 保存检查点 -> Chunk 1 续接检查点保持注释作用域
    const chunk0 = await engine.highlight({
      requestId: 'req-ts-0',
      epoch: 1,
      contextKey: 'ctx-ts-file',
      filePath: 'src/comment.ts',
      theme: 'light',
      lines: [
        { lineKey: 'c0-0', content: '/* multi-line block comment start', kind: 'Addition' },
        { lineKey: 'c0-1', content: 'still inside comment on chunk 0', kind: 'Addition' },
      ],
      resetGrammarState: true,
      saveCheckpoint: '0:0',
    });
    expect(chunk0.type).toBe('result');
    expect(engine.getLoadedLanguages()).toEqual(['typescript']);
    expect(engine.hasCheckpoint('ctx-ts-file', '0:0')).toBe(true);

    if (chunk0.type === 'result') {
      expect(chunk0.language).toBe('typescript');
      expect(chunk0.fallbackPlainText).toBe(false);
      // 块 0 结尾仍处于块注释作用域中
      expect(chunk0.finalScopes.some((scope) => scope.includes('comment.block'))).toBe(true);
    }

    const chunk1 = await engine.highlight({
      requestId: 'req-ts-1',
      epoch: 1,
      contextKey: 'ctx-ts-file',
      filePath: 'src/comment.ts',
      theme: 'light',
      lines: [
        { lineKey: 'c1-0', content: 'continued comment in chunk 1', kind: 'Addition' },
        { lineKey: 'c1-1', content: '\\ No newline at end of file', kind: 'NoNewline' },
        { lineKey: 'c1-2', content: 'closing comment */', kind: 'Addition' },
        { lineKey: 'c1-3', content: 'export const answer = 42;', kind: 'Addition' },
      ],
      resumeFromCheckpoint: '0:0',
      saveCheckpoint: '0:1',
    });
    expect(chunk1.type).toBe('result');
    if (chunk1.type === 'result' && chunk0.type === 'result') {
      const firstNonEmptyColor = (tokens: readonly HighlightedToken[] | undefined): string | undefined =>
        tokens?.find((token) => token.content.trim().length > 0)?.color;

      const chunk0CommentColor = firstNonEmptyColor(chunk0.lines['c0-1']);
      const chunk1ContinuedCommentColor = firstNonEmptyColor(chunk1.lines['c1-0']);
      const keywordColor = firstNonEmptyColor(chunk1.lines['c1-3']);

      // Chunk 1 续行继承了 Chunk 0 的注释配色，且 NoNewline 未破坏注释状态，闭合后 export 恢复关键字色
      expect(chunk0CommentColor).toBeTruthy();
      expect(chunk1ContinuedCommentColor).toBe(chunk0CommentColor);
      expect(keywordColor).toBeTruthy();
      expect(keywordColor).not.toBe(chunk0CommentColor);
      expect(chunk1.finalScopes.some((scope) => scope.includes('comment.block'))).toBe(false);
    }

    // 3. 跨行模板字符串与 Deletion/Addition 双轨隔离验证
    const templateRes = await engine.highlight({
      requestId: 'req-ts-tpl',
      epoch: 1,
      contextKey: 'ctx-ts-tpl',
      filePath: 'src/template.ts',
      theme: 'dark',
      lines: [
        // 旧侧 Deletion 打开一个未闭合的块注释，不得污染新侧 Addition 的代码高亮
        { lineKey: 'd0', content: '/* old side unclosed comment', kind: 'Deletion' },
        { lineKey: 'a0', content: 'const message = `line one', kind: 'Addition' },
        { lineKey: 'a1', content: 'still inside template string', kind: 'Addition' },
        { lineKey: 'a2', content: 'end of template`;', kind: 'Addition' },
      ],
      resetGrammarState: true,
    });
    expect(templateRes.type).toBe('result');
    if (templateRes.type === 'result') {
      const firstNonEmptyColor = (tokens: readonly HighlightedToken[] | undefined): string | undefined =>
        tokens?.find((token) => token.content.trim().length > 0)?.color;

      const delCommentColor = firstNonEmptyColor(templateRes.lines.d0);
      const addConstColor = firstNonEmptyColor(templateRes.lines.a0);
      const tplMiddleColor = firstNonEmptyColor(templateRes.lines.a1);
      expect(delCommentColor).toBeTruthy();
      expect(addConstColor).toBeTruthy();
      expect(addConstColor).not.toBe(delCommentColor);
      expect(tplMiddleColor).toBeTruthy();
      expect(tplMiddleColor).not.toBe(addConstColor);
    }

    // 4. 超长单行超过 maxLineLength 安全回退纯文本
    const overLongContent = 'x'.repeat(250);
    const longRes = await engine.highlight({
      requestId: 'req-ts-long',
      epoch: 1,
      contextKey: 'ctx-ts-long',
      filePath: 'src/long.ts',
      lines: [{ lineKey: 'long-0', content: overLongContent, kind: 'Addition' }],
    });
    expect(longRes.type).toBe('result');
    if (longRes.type === 'result') {
      expect(longRes.lines['long-0']).toEqual([{ content: overLongContent, offset: 0 }]);
    }

    engine.dispose();
  });

  it('Context 行双轨同态不重复分词，Addition 未闭合注释经 Context 后绝不泄漏污染后续 Deletion 行', async () => {
    const baseAdapter = createShikiHighlighterAdapter();
    let tokenizeCalls = 0;
    const countedAdapter: ShikiHighlighterAdapter = {
      ensureLanguage: (lang) => baseAdapter.ensureLanguage(lang),
      ensureTheme: (theme) => baseAdapter.ensureTheme(theme),
      tokenizeLine: (params) => {
        tokenizeCalls += 1;
        return baseAdapter.tokenizeLine(params);
      },
      getLoadedLanguages: () => baseAdapter.getLoadedLanguages(),
      dispose: () => baseAdapter.dispose(),
    };

    const engine = createShikiHighlightEngine({ adapter: countedAdapter });

    // 1. 连续 4 行 Context 同态推进：每行严格只分词 1 次（总计 4 次，而非 8 次）
    const contextOnly = await engine.highlight({
      requestId: 'req-ctx-perf',
      epoch: 1,
      contextKey: 'ctx-perf',
      filePath: 'src/context.ts',
      theme: 'light',
      lines: [
        { lineKey: 'k0', content: 'const a = 1;', kind: 'Context' },
        { lineKey: 'k1', content: 'const b = 2;', kind: 'Context' },
        { lineKey: 'k2', content: 'const c = 3;', kind: 'Context' },
        { lineKey: 'k3', content: 'export const sum = a + b + c;', kind: 'Context' },
      ],
      resetGrammarState: true,
    });
    expect(contextOnly.type).toBe('result');
    expect(tokenizeCalls).toBe(4);

    // 2. Addition 打开未闭合块注释 -> 随后出现 Context -> 再出现 Deletion：
    //    Deletion 行位于旧侧轨道，不得继承新侧 Addition 打开的块注释状态
    const splitTrack = await engine.highlight({
      requestId: 'req-split-track',
      epoch: 1,
      contextKey: 'ctx-split-track',
      filePath: 'src/split-track.ts',
      theme: 'light',
      lines: [
        { lineKey: 'add-open', content: '/* new side unclosed comment', kind: 'Addition' },
        { lineKey: 'ctx-mid', content: 'const sharedContext = 1;', kind: 'Context' },
        { lineKey: 'del-after', content: 'export const oldCode = 2;', kind: 'Deletion' },
      ],
      resetGrammarState: true,
    });
    expect(splitTrack.type).toBe('result');
    if (splitTrack.type === 'result') {
      const firstColor = (tokens: readonly HighlightedToken[] | undefined): string | undefined =>
        tokens?.find((t) => t.content.trim().length > 0)?.color;

      const addCommentColor = firstColor(splitTrack.lines['add-open']);
      const delExportColor = firstColor(splitTrack.lines['del-after']);
      expect(addCommentColor).toBeTruthy();
      expect(delExportColor).toBeTruthy();
      expect(delExportColor).not.toBe(addCommentColor);
    }

    // 3. 显式指定不存在的 resumeFromCheckpoint 时回退干净初始态，绝不串联无关检查点或 store.latest
    const missingCpRes = await engine.highlight({
      requestId: 'req-missing-cp',
      epoch: 1,
      contextKey: 'ctx-split-track',
      filePath: 'src/split-track.ts',
      theme: 'light',
      lines: [{ lineKey: 'fresh-0', content: 'export const clean = true;', kind: 'Addition' }],
      resumeFromCheckpoint: 'nonexistent:99',
    });
    expect(missingCpRes.type).toBe('result');
    if (missingCpRes.type === 'result' && splitTrack.type === 'result') {
      const addCommentColor = splitTrack.lines['add-open']?.find((t) => t.content.trim().length > 0)?.color;
      const cleanExportColor = missingCpRes.lines['fresh-0']?.find((t) => t.content.trim().length > 0)?.color;
      expect(cleanExportColor).toBeTruthy();
      expect(cleanExportColor).not.toBe(addCommentColor);
    }

    engine.dispose();
  });

  it('快速切换文件与取消旧任务时发送 cancel 并丢弃迟到 Worker 帧，彻底杜绝串色', async () => {
    const harness = createManualWorkerHarness();
    const client = createShikiHighlightClient({
      workerFactory: () => harness.worker,
    });

    // 1. 文件 A 发起高亮（挂起未回）
    client.beginFileSession('ctx-file-a');
    const epochA = client.getCurrentEpoch();
    const promiseA = client.highlightLines({
      contextKey: 'ctx-file-a',
      filePath: 'src/a.ts',
      lines: [{ lineKey: 'a-0', content: 'const a = 1;' }],
    });

    const msgA = harness.sentMessages.find((m) => m.type === 'highlight');
    expect(msgA?.type).toBe('highlight');
    const reqIdA = msgA && msgA.type === 'highlight' ? msgA.requestId : '';
    expect(reqIdA).toBeTruthy();

    // 2. 迅速切换到文件 B：递增 epoch 并向 Worker 下发 cancel + clear_context
    const epochB = client.beginFileSession('ctx-file-b');
    expect(epochB).toBeGreaterThan(epochA);
    expect(
      harness.sentMessages.some((m) => m.type === 'cancel' && m.minEpoch === epochB),
    ).toBe(true);
    expect(
      harness.sentMessages.some(
        (m) => m.type === 'clear_context' && m.contextKey === 'ctx-file-a',
      ),
    ).toBe(true);

    // 文件 A 原 Promise 已立即以 cancelled 结算，不会挂死
    const outcomeA = await promiseA;
    expect(outcomeA.status).toBe('cancelled');

    // 3. 文件 B 发起高亮
    const promiseB = client.highlightLines({
      contextKey: 'ctx-file-b',
      filePath: 'src/b.rs',
      lines: [{ lineKey: 'b-0', content: 'fn main() {}' }],
    });
    const highlightMessages = harness.sentMessages.filter((m) => m.type === 'highlight');
    const msgB = highlightMessages[1];
    expect(msgB?.type).toBe('highlight');
    const reqIdB = msgB && msgB.type === 'highlight' ? msgB.requestId : '';

    // 4. 模拟迟到的旧文件帧先到达（应静默忽略），再返回正常 B 帧
    harness.emitOutbound({
      type: 'result',
      requestId: reqIdA,
      epoch: epochA,
      contextKey: 'ctx-file-a',
      language: 'typescript',
      theme: 'light',
      fallbackPlainText: false,
      lines: { 'a-0': [{ content: 'const a = 1;', offset: 0, color: '#ff0000' }] },
      finalScopes: [],
    });

    // 返回匹配的 B 帧 -> 正常结算为 ok
    harness.emitOutbound({
      type: 'result',
      requestId: reqIdB,
      epoch: epochB,
      contextKey: 'ctx-file-b',
      language: 'rust',
      theme: 'light',
      fallbackPlainText: false,
      lines: { 'b-0': [{ content: 'fn main() {}', offset: 0, color: '#005cc5' }] },
      finalScopes: [],
    });

    const outcomeB = await promiseB;
    expect(outcomeB.status).toBe('ok');
    if (outcomeB.status === 'ok') {
      expect(outcomeB.result.contextKey).toBe('ctx-file-b');
      expect(outcomeB.result.language).toBe('rust');
      expect(outcomeB.result.lines['b-0']?.[0]?.color).toBe('#005cc5');
    }

    // 4b. 模拟错配 contextKey 帧回传到当前 requestId -> 严格判为 stale 拦截
    const promiseB2 = client.highlightLines({
      contextKey: 'ctx-file-b',
      filePath: 'src/b.rs',
      lines: [{ lineKey: 'b-1', content: 'let x = 1;' }],
    });
    const highlightMessagesAfter = harness.sentMessages.filter((m) => m.type === 'highlight');
    const msgB2 = highlightMessagesAfter[2];
    expect(msgB2?.type).toBe('highlight');
    if (msgB2?.type === 'highlight') {
      harness.emitOutbound({
        type: 'result',
        requestId: msgB2.requestId,
        epoch: epochB,
        contextKey: 'ctx-file-a',
        language: 'typescript',
        theme: 'light',
        fallbackPlainText: false,
        lines: { 'b-1': [{ content: 'let x = 1;', offset: 0, color: '#ff0000' }] },
        finalScopes: [],
      });
    }
    const staleMismatchOutcome = await promiseB2;
    expect(staleMismatchOutcome.status).toBe('stale');

    // 5. 引擎内部在途 epoch 守卫直接校验：旧 epoch 请求被引擎直接返 cancelled
    const directEngine = createShikiHighlightEngine();
    directEngine.cancel({ minEpoch: 5 });
    const staleEngineRes = await directEngine.highlight({
      requestId: 'old-epoch-req',
      epoch: 3,
      contextKey: 'ctx-old',
      filePath: 'src/old.ts',
      lines: [{ lineKey: 'o-0', content: 'const old = true;' }],
    });
    expect(staleEngineRes.type).toBe('cancelled');

    directEngine.dispose();
    client.dispose();
    expect(harness.isTerminated()).toBe(true);
  });

  it('DiffViewerController 快切文件时不会把前一个文件的迟到高亮结果贴到新文件', async () => {
    const harness = createManualWorkerHarness();
    const shikiClient = createShikiHighlightClient({
      workerFactory: () => harness.worker,
    });

    const controller = createDiffViewerController({
      shikiClient,
      fetcher: async (req) =>
        makeTextDiffResponse({
          repoId: req.repoId,
          repoPath: req.repoPath,
          displayPath: req.repoPath,
          stateVersion: req.stateVersion,
          indexVersion: req.indexVersion,
          requestId: req.requestId,
          sourceFingerprint: `sha256:${req.repoPath}`,
          lines: [
            {
              kind: 'Addition',
              hunkId: 'hunk-0',
              oldLineNumber: null,
              newLineNumber: 1,
              content: req.repoPath.endsWith('.ts') ? 'const a = 1;' : 'let b = 2;',
            },
          ],
        }),
    });

    await controller.setTarget({
      repoId: 'repo-color',
      repoPath: 'src/first.ts',
      stateVersion: 1,
      indexVersion: 1,
    });

    const firstHighlightReq = harness.sentMessages.find((m) => m.type === 'highlight');
    expect(firstHighlightReq?.type).toBe('highlight');

    // 在 first.ts 高亮尚未回来前切换到 second.rs
    await controller.setTarget({
      repoId: 'repo-color',
      repoPath: 'src/second.rs',
      stateVersion: 1,
      indexVersion: 1,
    });

    const highlightReqs = harness.sentMessages.filter((m) => m.type === 'highlight');
    expect(highlightReqs).toHaveLength(2);
    const secondReq = highlightReqs[1];
    expect(secondReq?.type).toBe('highlight');

    // 先回吐 first.ts 的迟到高亮帧（带误导颜色），再回吐 second.rs 的真实高亮帧
    if (firstHighlightReq?.type === 'highlight') {
      harness.emitOutbound({
        type: 'result',
        requestId: firstHighlightReq.requestId,
        epoch: firstHighlightReq.epoch,
        contextKey: firstHighlightReq.contextKey,
        language: 'typescript',
        theme: 'light',
        fallbackPlainText: false,
        lines: {
          [firstHighlightReq.lines[0].lineKey]: [
            { content: 'WRONG_FILE_TOKEN', offset: 0, color: '#ff00ff' },
          ],
        },
        finalScopes: [],
      });
    }

    if (secondReq?.type === 'highlight') {
      const targetLineKey = secondReq.lines[0].lineKey;
      harness.emitOutbound({
        type: 'result',
        requestId: secondReq.requestId,
        epoch: secondReq.epoch,
        contextKey: secondReq.contextKey,
        language: 'rust',
        theme: 'light',
        fallbackPlainText: false,
        lines: {
          [targetLineKey]: [{ content: 'let b = 2;', offset: 0, color: '#005cc5' }],
        },
        finalScopes: [],
      });

      await controller.waitForHighlight();

      const finalState = controller.getState();
      expect(finalState.activeDiff?.repoPath).toBe('src/second.rs');
      expect(finalState.highlightLanguage).toBe('rust');
      expect(finalState.highlightedLines.size).toBe(1);
      expect(finalState.highlightedLines.get(targetLineKey)?.[0]?.content).toBe('let b = 2;');
      expect(finalState.highlightedLines.get(targetLineKey)?.[0]?.color).toBe('#005cc5');
    }

    controller.dispose();
    shikiClient.dispose();
  });
});

describe('10E.1 媒体/元数据/Binary/Split 渲染槽位、默认回退与源码规范门禁', () => {
  it('未传自定义槽位时为 Image / ModeOnly / RenameOnly / Binary / Split 渲染可读默认回退卡片', () => {
    // 1. Image 默认回退卡
    const imageDiff = makeTextDiffResponse({
      repoPath: 'assets/logo.png',
      displayPath: 'assets/logo.png',
      kind: 'Image',
      lines: [],
      chunks: [],
      imageDiff: {
        oldSide: {
          fingerprint: 'old-img',
          previewHandle: 'img-handle-old',
          width: 128,
          height: 128,
          byteSize: 4_096,
          format: 'png',
        },
        newSide: {
          fingerprint: 'new-img',
          previewHandle: 'img-handle-new',
          width: 256,
          height: 256,
          byteSize: 12_288,
          format: 'png',
        },
      },
    });
    const imageHtml = render(DiffViewer, { props: { diff: imageDiff } }).body;
    expect(imageHtml).toContain('data-testid="diff-fallback-image"');
    expect(imageHtml).toContain('PNG · 128 × 128 · 4.0 KiB');
    expect(imageHtml).toContain('PNG · 256 × 256 · 12.0 KiB');

    // 2. ModeOnly 默认回退卡（100644 -> 100755，无虚假文本 Hunk）
    const modeDiff = makeTextDiffResponse({
      repoPath: 'scripts/deploy.sh',
      displayPath: 'scripts/deploy.sh',
      kind: 'ModeOnly',
      oldMode: '100644',
      newMode: '100755',
      lines: [],
      chunks: [],
    });
    const modeHtml = render(DiffViewer, { props: { diff: modeDiff } }).body;
    expect(modeHtml).toContain('data-testid="diff-fallback-metadata"');
    expect(modeHtml).toContain('data-metadata-kind="ModeOnly"');
    expect(modeHtml).toContain('100644（普通文件） → 100755（可执行文件）');
    expect(modeHtml).not.toContain('data-testid="unified-diff-root"');

    // 3. RenameOnly 默认回退卡（oldPath -> newPath）
    const renameDiff = makeTextDiffResponse({
      repoPath: 'src/new-name.ts',
      displayPath: 'src/new-name.ts',
      kind: 'RenameOnly',
      oldPath: 'src/old-name.ts',
      newPath: 'src/new-name.ts',
      lines: [],
      chunks: [],
    });
    const renameHtml = render(DiffViewer, { props: { diff: renameDiff } }).body;
    expect(renameHtml).toContain('data-testid="diff-fallback-metadata"');
    expect(renameHtml).toContain('data-metadata-kind="RenameOnly"');
    expect(renameHtml).toContain('src/old-name.ts → src/new-name.ts');
    expect(renameHtml).not.toContain('data-testid="unified-diff-root"');

    // 4. Binary 默认回退卡
    const binaryDiff = makeTextDiffResponse({
      repoPath: 'assets/archive.bin',
      displayPath: 'assets/archive.bin',
      kind: 'Binary',
      totalBytes: 65_536,
      summaryOnly: true,
      contentText: "Binary file 'assets/archive.bin' (65536 bytes): Binary files differ",
      lines: [],
      chunks: [],
    });
    const binaryHtml = render(DiffViewer, { props: { diff: binaryDiff } }).body;
    expect(binaryHtml).toContain('data-testid="diff-fallback-binary"');
    expect(binaryHtml).toContain('64.0 KiB');
    expect(binaryHtml).toContain('Binary files differ');

    // 5. Split 默认预留回退卡
    const textDiff = makeTextDiffResponse();
    const splitFallbackHtml = render(DiffViewer, {
      props: { diff: textDiff, viewMode: 'split' },
    }).body;
    expect(splitFallbackHtml).toContain('data-testid="diff-fallback-split"');
    expect(splitFallbackHtml).toContain('data-testid="diff-fallback-switch-unified"');
  });

  it('传入自定义 Svelte 5 Snippet 槽位时按 DiffKind 与 Split 模式精准分发渲染', () => {
    const imageSlotSpy = vi.fn((d: DiffResponse) => `<div data-custom-image="${d.displayPath}">IMAGE_SLOT_OK</div>`);
    const metadataSlotSpy = vi.fn((d: DiffResponse) => `<div data-custom-meta="${d.kind}">METADATA_SLOT_OK</div>`);
    const binarySlotSpy = vi.fn((d: DiffResponse) => `<div data-custom-bin="${d.totalBytes}">BINARY_SLOT_OK</div>`);
    const splitSlotSpy = vi.fn(
      (ctx: DiffViewerSplitSlotContext) =>
        `<div data-custom-split="${ctx.diff.repoPath}" data-iw="${ctx.ignoreWhitespace}">SPLIT_SLOT_OK</div>`,
    );

    const imageSlot = createSsrTestSnippet<DiffResponse>(imageSlotSpy);
    const metadataSlot = createSsrTestSnippet<DiffResponse>(metadataSlotSpy);
    const binarySlot = createSsrTestSnippet<DiffResponse>(binarySlotSpy);
    const splitSlot = createSsrTestSnippet<DiffViewerSplitSlotContext>(splitSlotSpy);

    const imgHtml = render(DiffViewer, {
      props: {
        diff: makeTextDiffResponse({ kind: 'Image', displayPath: 'pic.webp', lines: [] }),
        imageSlot,
      },
    }).body;
    expect(imgHtml).toContain('data-testid="diff-slot-image"');
    expect(imgHtml).toContain('IMAGE_SLOT_OK');
    expect(imgHtml).not.toContain('data-testid="diff-fallback-image"');
    expect(imageSlotSpy).toHaveBeenCalledTimes(1);

    const metaHtml = render(DiffViewer, {
      props: {
        diff: makeTextDiffResponse({
          kind: 'ModeOnly',
          oldMode: '100644',
          newMode: '100755',
          lines: [],
        }),
        metadataSlot,
      },
    }).body;
    expect(metaHtml).toContain('data-testid="diff-slot-metadata"');
    expect(metaHtml).toContain('METADATA_SLOT_OK');
    expect(metaHtml).not.toContain('data-testid="diff-fallback-metadata"');
    expect(metadataSlotSpy).toHaveBeenCalledTimes(1);

    const binHtml = render(DiffViewer, {
      props: {
        diff: makeTextDiffResponse({ kind: 'Binary', totalBytes: 2048, lines: [] }),
        binarySlot,
      },
    }).body;
    expect(binHtml).toContain('data-testid="diff-slot-binary"');
    expect(binHtml).toContain('BINARY_SLOT_OK');
    expect(binHtml).not.toContain('data-testid="diff-fallback-binary"');
    expect(binarySlotSpy).toHaveBeenCalledTimes(1);

    const splitHtml = render(DiffViewer, {
      props: {
        diff: makeTextDiffResponse({ repoPath: 'src/split.ts', ignoreWhitespace: true }),
        viewMode: 'split',
        ignoreWhitespace: true,
        splitSlot,
      },
    }).body;
    expect(splitHtml).toContain('data-testid="diff-slot-split"');
    expect(splitHtml).toContain('SPLIT_SLOT_OK');
    expect(splitHtml).toContain('data-custom-split="src/split.ts"');
    expect(splitHtml).not.toContain('data-testid="diff-fallback-split"');
    expect(splitSlotSpy).toHaveBeenCalledTimes(1);
  });

  it('生产源码符合 lint 与样式 Token 红线（无硬编码色值/px/em、无不安全断言与调试残余）', () => {
    const prodFiles = [
      'src/components/diff-viewer/DiffViewer.svelte',
      'src/components/diff-viewer/UnifiedDiff.svelte',
      'src/components/diff-viewer/shiki.worker.ts',
    ];

    for (const relPath of prodFiles) {
      const content = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
      expect(content).not.toMatch(/\bas\s+unknown\s+as\b/);
      expect(content).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
      expect(content).not.toMatch(/@ts-(?:ignore|nocheck)\b/);
      expect(content).not.toMatch(/@tauri-apps\/api/);

      if (relPath.endsWith('.svelte')) {
        const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(content);
        expect(styleMatch).not.toBeNull();
        const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
        expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);
        expect(styleBody).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
        expect(styleBody).not.toMatch(/\brgba?\s*\(/i);
      }
    }

    // 确认 Diff 行键构造辅助与 UnifiedDiff 代码文本区开放选择类 .diff-content 存在
    const sampleLine: DiffLine = {
      kind: 'Addition',
      hunkId: 'hunk-0',
      oldLineNumber: null,
      newLineNumber: 1,
      content: 'const ok = true;',
    };
    expect(makeDiffLineKey('hunk-0', 0, 0, sampleLine)).toBe('hunk-0:c0:i0:Addition:n:1');

    const unifiedSrc = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/diff-viewer/UnifiedDiff.svelte'),
      'utf8',
    );
    expect(unifiedSrc).toContain('diff-content');
    expect(unifiedSrc).toContain('@tanstack/svelte-virtual');
  });
});

describe('10E.1 R1 缺陷回归：客户端挂载防循环（P0-01）、受控/非受控状态同步（P1-12）与 ES Worker 构建（P0-02）', () => {
  it('P0-01：客户端真实挂载 DiffViewer 并传入 pending fetcher 时仅发 1 次请求，绝不触发 effect_update_depth_exceeded', async () => {
    const host = createInMemorySvelteRenderer();
    const ClientDiffViewer = await compileClientDiffViewerForMount(host.renderer);
    const root = host.createHostRoot();

    const receivedRequests: DiffRequest[] = [];
    const pendingResolver: { fn: ((res: DiffResponse) => void) | null } = { fn: null };
    const pendingFetcher = vi.fn((req: DiffRequest) => {
      receivedRequests.push(req);
      return new Promise<DiffResponse>((resolve) => {
        pendingResolver.fn = resolve;
      });
    });

    const targetStore = writable<DiffSelectionTarget | null>({
      repoId: 'repo-p001',
      repoPath: 'src/loop-guard.ts',
      displayPath: 'src/loop-guard.ts',
      stateVersion: 1,
      indexVersion: 1,
    });
    const targetSignal = fromStore(targetStore);

    // 真实客户端 mount()：若未用 untrack 隔离订阅回调或缺少 pending 去重，此处将无限循环并抛出 effect_update_depth_exceeded
    const mounted = mount(ClientDiffViewer, {
      target: root,
      renderer: host.renderer,
      props: {
        get target() {
          return targetSignal.current;
        },
        fetcher: pendingFetcher,
      },
    });
    flushSync();

    expect(pendingFetcher).toHaveBeenCalledTimes(1);
    expect(receivedRequests).toHaveLength(1);
    expect(receivedRequests[0]?.repoPath).toBe('src/loop-guard.ts');
    expect(receivedRequests[0]?.basis).toBe('Unstaged');

    const rootEl = host.findByTestId(root, 'diff-viewer-root');
    const loadingEl = host.findByTestId(root, 'diff-viewer-loading');
    expect(rootEl?.attributes.get('data-basis')).toBe('Unstaged');
    expect(loadingEl).not.toBeNull();
    expect(host.collectTextContent(loadingEl!)).toContain('正在加载 Unstaged Diff...');

    // 首个请求仍在 pending（activeDiff === null）期间，重复传入等价新 target 对象必须命中在途去重，不重发请求
    targetSignal.current = {
      repoId: 'repo-p001',
      repoPath: 'src/loop-guard.ts',
      displayPath: 'src/loop-guard.ts',
      stateVersion: 1,
      indexVersion: 1,
    };
    flushSync();
    await flushMicrotasks();
    expect(pendingFetcher).toHaveBeenCalledTimes(1);

    // 放行首个 pending 响应后正常进入文本渲染态
    pendingResolver.fn?.(
      makeTextDiffResponse({
        repoId: 'repo-p001',
        repoPath: 'src/loop-guard.ts',
        displayPath: 'src/loop-guard.ts',
        stateVersion: 1,
        indexVersion: 1,
        requestId: receivedRequests[0]?.requestId,
      }),
    );
    await flushMicrotasks();
    flushSync();

    expect(host.findByTestId(root, 'diff-viewer-loading')).toBeNull();
    expect(host.findByTestId(root, 'unified-diff-root')).not.toBeNull();
    expect(pendingFetcher).toHaveBeenCalledTimes(1);

    // 切为空目标后重复设置 null 保持幂等，不触发多余请求
    targetSignal.current = null;
    flushSync();
    targetSignal.current = null;
    flushSync();
    expect(host.findByTestId(root, 'diff-viewer-empty')).not.toBeNull();
    expect(pendingFetcher).toHaveBeenCalledTimes(1);

    await unmount(mounted);
  });

  it('P0-01：控制器对空目标及首个请求 pending 期间的同目标 setTarget 严格幂等去重', async () => {
    let fetchCount = 0;
    const firstResolver: { fn: (() => void) | null } = { fn: null };
    const controller = createDiffViewerController({
      fetcher: (req) => {
        fetchCount += 1;
        return new Promise<DiffResponse>((resolve) => {
          firstResolver.fn = () =>
            resolve(
              makeTextDiffResponse({
                repoId: req.repoId,
                repoPath: req.repoPath,
                stateVersion: req.stateVersion,
                indexVersion: req.indexVersion,
                requestId: req.requestId,
              }),
            );
        });
      },
    });

    // 空目标重复 setTarget(null) 幂等：不递增 generation 也不广播多余变化
    const initialGen = controller.getState().selectionGeneration;
    const changes: number[] = [];
    const unsub = controller.subscribe((s) => changes.push(s.selectionGeneration));
    await controller.setTarget(null);
    await controller.setTarget(null);
    expect(controller.getState().selectionGeneration).toBe(initialGen);
    expect(changes).toHaveLength(0);
    unsub();

    // 同目标 pending（activeDiff === null）期间并发二次 setTarget：仅发起 1 次请求并共享在途结果
    const target: DiffSelectionTarget = {
      repoId: 'repo-dedup',
      repoPath: 'src/a.ts',
      stateVersion: 3,
      indexVersion: 2,
    };
    const p1 = controller.setTarget(target);
    const p2 = controller.setTarget({ ...target });
    expect(fetchCount).toBe(1);
    expect(controller.getState().activeDiff).toBeNull();
    expect(controller.getState().loading).toBe(true);

    firstResolver.fn?.();
    const [r1, r2] = await Promise.all([p1, p2]);
    expect(fetchCount).toBe(1);
    expect(r1?.repoPath).toBe('src/a.ts');
    expect(r2?.requestId).toBe(r1?.requestId);

    controller.dispose();
  });

  it('P1-12：初始传入 basis/ignoreWhitespace 且未传回调时，用户点击切换后 UI 与实际请求完全同步，后续切回不被旧 prop 挡回', async () => {
    const host = createInMemorySvelteRenderer();
    const ClientDiffViewer = await compileClientDiffViewerForMount(host.renderer);
    const root = host.createHostRoot();

    const requests: DiffRequest[] = [];
    const fetcher = vi.fn(async (req: DiffRequest) => {
      requests.push(req);
      return makeTextDiffResponse({
        repoId: req.repoId,
        repoPath: req.repoPath,
        displayPath: req.repoPath,
        basis: req.basis,
        ignoreWhitespace: req.ignoreWhitespace,
        stateVersion: req.stateVersion,
        indexVersion: req.indexVersion,
        requestId: req.requestId,
        sourceFingerprint: `sha256:${req.basis}-${req.ignoreWhitespace ? 'iw1' : 'iw0'}`,
      });
    });

    const mounted = mount(ClientDiffViewer, {
      target: root,
      renderer: host.renderer,
      props: {
        target: {
          repoId: 'repo-p112',
          repoPath: 'src/sync.ts',
          displayPath: 'src/sync.ts',
          stateVersion: 4,
          indexVersion: 2,
        },
        basis: 'Unstaged',
        ignoreWhitespace: false,
        fetcher,
      },
    });
    flushSync();
    await flushMicrotasks();
    flushSync();

    const rootEl = host.findByTestId(root, 'diff-viewer-root')!;
    const unstagedBtn = host.findByTestId(root, 'diff-basis-unstaged')!;
    const stagedBtn = host.findByTestId(root, 'diff-basis-staged')!;
    const iwBtn = host.findByTestId(root, 'diff-ignore-whitespace-toggle')!;

    expect(requests).toHaveLength(1);
    expect(requests[0]?.basis).toBe('Unstaged');
    expect(requests[0]?.ignoreWhitespace).toBe(false);
    expect(rootEl.attributes.get('data-basis')).toBe('Unstaged');
    expect(unstagedBtn.attributes.get('aria-pressed')).toBe('true');
    expect(stagedBtn.attributes.get('aria-pressed')).toBe('false');
    expect(iwBtn.attributes.get('aria-pressed')).toBe('false');

    // 1. 点击 Staged：实际请求与 UI 选中态同步切换为 Staged
    host.clickElement(stagedBtn);
    await flushMicrotasks();
    flushSync();

    expect(requests).toHaveLength(2);
    expect(requests[1]?.basis).toBe('Staged');
    expect(requests[1]?.ignoreWhitespace).toBe(false);
    expect(rootEl.attributes.get('data-basis')).toBe('Staged');
    expect(stagedBtn.attributes.get('aria-pressed')).toBe('true');
    expect(unstagedBtn.attributes.get('aria-pressed')).toBe('false');

    // 2. 点击 Ignore Whitespace：实际请求与 UI 开关态同步为 true
    host.clickElement(iwBtn);
    await flushMicrotasks();
    flushSync();

    expect(requests).toHaveLength(3);
    expect(requests[2]?.basis).toBe('Staged');
    expect(requests[2]?.ignoreWhitespace).toBe(true);
    expect(rootEl.attributes.get('data-ignore-whitespace')).toBe('true');
    expect(iwBtn.attributes.get('aria-pressed')).toBe('true');

    // 3. 切回 Unstaged：绝不被旧 prop basis="Unstaged" 挡回，正确发出 Unstaged 请求并同步 UI
    host.clickElement(unstagedBtn);
    await flushMicrotasks();
    flushSync();

    expect(requests).toHaveLength(4);
    expect(requests[3]?.basis).toBe('Unstaged');
    expect(requests[3]?.ignoreWhitespace).toBe(true);
    expect(rootEl.attributes.get('data-basis')).toBe('Unstaged');
    expect(unstagedBtn.attributes.get('aria-pressed')).toBe('true');
    expect(stagedBtn.attributes.get('aria-pressed')).toBe('false');

    // 4. 关掉 Ignore Whitespace：绝不被旧 prop ignoreWhitespace=false 挡回
    host.clickElement(iwBtn);
    await flushMicrotasks();
    flushSync();

    expect(requests).toHaveLength(5);
    expect(requests[4]?.basis).toBe('Unstaged');
    expect(requests[4]?.ignoreWhitespace).toBe(false);
    expect(rootEl.attributes.get('data-ignore-whitespace')).toBe('false');
    expect(iwBtn.attributes.get('aria-pressed')).toBe('false');

    await unmount(mounted);
  });

  it('P1-12：initialBasis/initialIgnoreWhitespace 非受控模式与受控模式（prop + on*Change）均保持 UI 与实际请求严格一致', async () => {
    const host = createInMemorySvelteRenderer();
    const ClientDiffViewer = await compileClientDiffViewerForMount(host.renderer);

    // A. 非受控显式初始属性模式
    const uncontrolledRoot = host.createHostRoot();
    const uncontrolledReqs: DiffRequest[] = [];
    const uncontrolledMounted = mount(ClientDiffViewer, {
      target: uncontrolledRoot,
      renderer: host.renderer,
      props: {
        target: {
          repoId: 'repo-init',
          repoPath: 'src/init.ts',
          stateVersion: 1,
          indexVersion: 1,
        },
        initialBasis: 'Staged',
        initialIgnoreWhitespace: true,
        fetcher: async (req) => {
          uncontrolledReqs.push(req);
          return makeTextDiffResponse({
            repoId: req.repoId,
            repoPath: req.repoPath,
            basis: req.basis,
            ignoreWhitespace: req.ignoreWhitespace,
            stateVersion: req.stateVersion,
            indexVersion: req.indexVersion,
            requestId: req.requestId,
          });
        },
      },
    });
    flushSync();
    await flushMicrotasks();
    flushSync();

    expect(uncontrolledReqs).toHaveLength(1);
    expect(uncontrolledReqs[0]?.basis).toBe('Staged');
    expect(uncontrolledReqs[0]?.ignoreWhitespace).toBe(true);
    expect(host.findByTestId(uncontrolledRoot, 'diff-viewer-root')?.attributes.get('data-basis')).toBe(
      'Staged',
    );
    expect(
      host.findByTestId(uncontrolledRoot, 'diff-viewer-root')?.attributes.get('data-ignore-whitespace'),
    ).toBe('true');

    await unmount(uncontrolledMounted);

    // B. 严格受控模式（提供 basis + onBasisChange）：仅由外部状态驱动，外部不更新时绝不擅自改 controller
    const controlledRoot = host.createHostRoot();
    const controlledReqs: DiffRequest[] = [];
    const basisStore = writable<DiffBasis>('Unstaged');
    const basisSignal = fromStore(basisStore);
    let allowParentUpdate = false;
    const onBasisChange = vi.fn((next: DiffBasis) => {
      if (allowParentUpdate) {
        basisSignal.current = next;
      }
    });

    const controlledMounted = mount(ClientDiffViewer, {
      target: controlledRoot,
      renderer: host.renderer,
      props: {
        target: {
          repoId: 'repo-ctrl',
          repoPath: 'src/ctrl.ts',
          stateVersion: 2,
          indexVersion: 1,
        },
        get basis() {
          return basisSignal.current;
        },
        onBasisChange,
        fetcher: async (req) => {
          controlledReqs.push(req);
          return makeTextDiffResponse({
            repoId: req.repoId,
            repoPath: req.repoPath,
            basis: req.basis,
            ignoreWhitespace: req.ignoreWhitespace,
            stateVersion: req.stateVersion,
            indexVersion: req.indexVersion,
            requestId: req.requestId,
          });
        },
      },
    });
    flushSync();
    await flushMicrotasks();
    flushSync();

    expect(controlledReqs).toHaveLength(1);
    expect(controlledReqs[0]?.basis).toBe('Unstaged');

    // 父组件暂不更新 basis：点击 Staged 只触发回调，controller 不发 Staged 请求，UI 与请求均保持 Unstaged
    const ctrlStagedBtn = host.findByTestId(controlledRoot, 'diff-basis-staged')!;
    host.clickElement(ctrlStagedBtn);
    await flushMicrotasks();
    flushSync();

    expect(onBasisChange).toHaveBeenCalledWith('Staged');
    expect(controlledReqs).toHaveLength(1);
    expect(host.findByTestId(controlledRoot, 'diff-viewer-root')?.attributes.get('data-basis')).toBe(
      'Unstaged',
    );

    // 允许父组件更新受控 basis 后：点击 Staged 同步更新 UI 并发起 Staged 请求
    allowParentUpdate = true;
    host.clickElement(ctrlStagedBtn);
    await flushMicrotasks();
    flushSync();

    expect(controlledReqs).toHaveLength(2);
    expect(controlledReqs[1]?.basis).toBe('Staged');
    expect(host.findByTestId(controlledRoot, 'diff-viewer-root')?.attributes.get('data-basis')).toBe(
      'Staged',
    );

    await unmount(controlledMounted);
  });

  it('P0-02：vite.config.ts 显式配置 ES Module Worker 格式以支持 Shiki 按需代码分割构建', () => {
    const viteConfigSrc = fs.readFileSync(path.join(REPO_ROOT, 'vite.config.ts'), 'utf8');
    expect(viteConfigSrc).toMatch(/worker\s*:\s*\{[\s\S]*?format\s*:\s*['"]es['"]/);
  });
});

describe('10E.1 R1 缺陷回归：Shiki 跨 Hunk 隔离、逆序分片一致（P1-13）、摘要 Hunk 标题（P2-03）与 Worker 失败降级（P2-04）', () => {
  it('P1-13：普通多 Hunk Diff 中前一个 Hunk 的未闭合注释或模板字符串绝不串色污染下一 Hunk', async () => {
    const firstNonEmptyColor = (
      tokens: readonly HighlightedToken[] | undefined,
    ): string | undefined => tokens?.find((t) => t.content.trim().length > 0)?.color;

    const hunk0Lines: DiffLine[] = [
      {
        kind: 'Addition',
        hunkId: 'hunk-0',
        oldLineNumber: null,
        newLineNumber: 1,
        content: '/* comment opens in hunk 0 and closes in omitted context',
      },
      {
        kind: 'Context',
        hunkId: 'hunk-0',
        oldLineNumber: 2,
        newLineNumber: 2,
        content: '   still inside comment at end of hunk 0',
      },
    ];
    const hunk1Lines: DiffLine[] = [
      {
        kind: 'Context',
        hunkId: 'hunk-1',
        oldLineNumber: 80,
        newLineNumber: 81,
        content: 'export function isolatedHunk(): number {',
      },
      {
        kind: 'Addition',
        hunkId: 'hunk-1',
        oldLineNumber: null,
        newLineNumber: 82,
        content: '  return 42;',
      },
    ];

    const engine = createShikiHighlightEngine();
    const shikiClient = createShikiHighlightClient({ inlineEngine: engine });
    const controller = createDiffViewerController({
      shikiClient,
      fetcher: async (req) =>
        makeTextDiffResponse({
          repoId: req.repoId,
          repoPath: req.repoPath,
          displayPath: req.repoPath,
          stateVersion: req.stateVersion,
          indexVersion: req.indexVersion,
          requestId: req.requestId,
          sourceFingerprint: 'sha256:cross-hunk-fp',
          hunkCount: 2,
          lines: [...hunk0Lines, ...hunk1Lines],
          chunks: [],
        }),
    });

    await controller.setTarget({
      repoId: 'repo-hunk-iso',
      repoPath: 'src/cross-hunk.ts',
      stateVersion: 1,
      indexVersion: 1,
    });
    await controller.waitForHighlight();

    const state = controller.getState();
    const hunk0Line1Key = makeDiffLineKey('hunk-0', 0, 1, hunk0Lines[1]);
    const hunk1Line0Key = makeDiffLineKey('hunk-1', 0, 0, hunk1Lines[0]);
    const commentColor = firstNonEmptyColor(state.highlightedLines.get(hunk0Line1Key));
    const exportColor = firstNonEmptyColor(state.highlightedLines.get(hunk1Line0Key));

    expect(commentColor).toBeTruthy();
    expect(exportColor).toBeTruthy();
    expect(exportColor).not.toBe(commentColor);

    // 直接通过 engine.highlight 单批次传入跨 Hunk 模板字符串，验证引擎底层亦按 hunkId 隔离不串色
    const directRes = await engine.highlight({
      requestId: 'req-cross-hunk-tpl',
      epoch: 10,
      contextKey: 'ctx-cross-hunk-tpl',
      filePath: 'src/tpl.ts',
      theme: 'light',
      resetGrammarState: true,
      lines: [
        { lineKey: 'h0-0', hunkId: 'hunk-0', kind: 'Addition', content: 'const s = `unclosed tpl' },
        { lineKey: 'h1-0', hunkId: 'hunk-1', kind: 'Addition', content: 'export const clean = 1;' },
      ],
    });
    expect(directRes.type).toBe('result');
    if (directRes.type === 'result') {
      const tplLineColor = directRes.lines['h0-0']?.find((t) => t.content.includes('unclosed'))?.color;
      const cleanExportColor = firstNonEmptyColor(directRes.lines['h1-0']);
      expect(tplLineColor).toBeTruthy();
      expect(cleanExportColor).toBeTruthy();
      expect(cleanExportColor).toBe(exportColor);
      expect(cleanExportColor).not.toBe(tplLineColor);
    }

    controller.dispose();
    shikiClient.dispose();
    engine.dispose();
  });

  it('P1-13：摘要分片逆序展开（0:2 -> 0:1 -> 0:0 与 0:1 -> 0:0）自动重算受影响后片，结果与顺序展开逐 Token 一致', async () => {
    const slices: DiffChunkSlice[] = [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 3,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 2,
        byteSize: 80,
      },
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 1,
        totalChunks: 3,
        offsetLines: 2,
        offsetBytes: 80,
        lineCount: 2,
        byteSize: 80,
      },
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 2,
        totalChunks: 3,
        offsetLines: 4,
        offsetBytes: 160,
        lineCount: 2,
        byteSize: 80,
      },
    ];

    const payload = new Map<string, DiffLine[]>([
      [
        '0:0',
        [
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 1,
            content: '/* open block comment in chunk 0',
          },
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 2,
            content: '   still comment at end of chunk 0',
          },
        ],
      ],
      [
        '0:1',
        [
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 3,
            content: '   continued comment in chunk 1 */',
          },
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 4,
            content: 'const banner = `multi-line template start',
          },
        ],
      ],
      [
        '0:2',
        [
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 5,
            content: '   template body in chunk 2`;',
          },
          {
            kind: 'Addition',
            hunkId: 'hunk-0',
            oldLineNumber: null,
            newLineNumber: 6,
            content: 'export const finished = true;',
          },
        ],
      ],
    ]);

    const makeController = () => {
      const engine = createShikiHighlightEngine();
      const shikiClient = createShikiHighlightClient({ inlineEngine: engine });
      const controller = createDiffViewerController({
        shikiClient,
        fetcher: async (req) => {
          if (req.hunkIndex === undefined || req.hunkIndex === null) {
            return makeTextDiffResponse({
              repoId: req.repoId,
              repoPath: req.repoPath,
              displayPath: req.repoPath,
              stateVersion: req.stateVersion,
              indexVersion: req.indexVersion,
              requestId: req.requestId,
              sourceFingerprint: 'sha256:reverse-slice-fp',
              summaryOnly: true,
              truncatedReasons: ['MaxLines'],
              totalLines: 3200,
              totalBytes: 120_000,
              hunkCount: 1,
              chunkIndex: 0,
              totalChunks: slices.length,
              lines: [],
              chunks: slices,
            });
          }
          const key = makeChunkKey(req.hunkIndex, req.chunkIndex ?? 0);
          return makeTextDiffResponse({
            repoId: req.repoId,
            repoPath: req.repoPath,
            displayPath: req.repoPath,
            stateVersion: req.stateVersion,
            indexVersion: req.indexVersion,
            requestId: req.requestId,
            sourceFingerprint: 'sha256:reverse-slice-fp',
            summaryOnly: false,
            truncatedReasons: ['MaxLines'],
            totalLines: 3200,
            totalBytes: 120_000,
            hunkCount: 1,
            chunkIndex: req.chunkIndex ?? 0,
            totalChunks: slices.length,
            lines: payload.get(key) ?? [],
            chunks: slices,
          });
        },
      });
      return { controller, shikiClient, engine };
    };

    const target: DiffSelectionTarget = {
      repoId: 'repo-rev',
      repoPath: 'src/reverse.ts',
      stateVersion: 2,
      indexVersion: 1,
    };

    // 顺序展开：0:0 -> 0:1 -> 0:2
    const forward = makeController();
    await forward.controller.setTarget(target);
    for (const idx of [0, 1, 2]) {
      await forward.controller.expandChunk(slices[idx]);
      await forward.controller.waitForHighlight();
    }

    // 逆序展开：0:2 -> 0:1 -> 0:0
    const reverse = makeController();
    await reverse.controller.setTarget(target);
    for (const idx of [2, 1, 0]) {
      await reverse.controller.expandChunk(slices[idx]);
      await reverse.controller.waitForHighlight();
    }

    // 两片逆序展开（0:1 -> 0:0）
    const twoSliceReverse = makeController();
    await twoSliceReverse.controller.setTarget(target);
    await twoSliceReverse.controller.expandChunk(slices[1]);
    await twoSliceReverse.controller.waitForHighlight();
    await twoSliceReverse.controller.expandChunk(slices[0]);
    await twoSliceReverse.controller.waitForHighlight();

    const forwardMap = forward.controller.getState().highlightedLines;
    const reverseMap = reverse.controller.getState().highlightedLines;
    const twoSliceMap = twoSliceReverse.controller.getState().highlightedLines;

    // 全部 3 片 6 行逐行逐 Token 与顺序展开完全一致
    for (const chunkIdx of [0, 1, 2]) {
      const chunkLines = payload.get(`0:${chunkIdx}`) ?? [];
      for (let i = 0; i < chunkLines.length; i += 1) {
        const lineKey = makeDiffLineKey('hunk-0', chunkIdx, i, chunkLines[i]);
        expect(reverseMap.get(lineKey)).toEqual(forwardMap.get(lineKey));
        if (chunkIdx < 2) {
          expect(twoSliceMap.get(lineKey)).toEqual(forwardMap.get(lineKey));
        }
      }
    }

    // 额外断言 chunk 1 第 0 行确实继承了 chunk 0 的块注释配色，而非关键字色
    const c0CommentKey = makeDiffLineKey('hunk-0', 0, 1, payload.get('0:0')![1]);
    const c1ContinuedKey = makeDiffLineKey('hunk-0', 1, 0, payload.get('0:1')![0]);
    const c2ExportKey = makeDiffLineKey('hunk-0', 2, 1, payload.get('0:2')![1]);
    const commentColor = reverseMap.get(c0CommentKey)?.find((t) => t.content.trim().length > 0)?.color;
    const continuedColor = reverseMap.get(c1ContinuedKey)?.find((t) => t.content.trim().length > 0)?.color;
    const exportColor = reverseMap.get(c2ExportKey)?.find((t) => t.content.trim().length > 0)?.color;
    expect(commentColor).toBeTruthy();
    expect(continuedColor).toBe(commentColor);
    expect(exportColor).toBeTruthy();
    expect(exportColor).not.toBe(commentColor);

    forward.controller.dispose();
    forward.shikiClient.dispose();
    forward.engine.dispose();
    reverse.controller.dispose();
    reverse.shikiClient.dispose();
    reverse.engine.dispose();
    twoSliceReverse.controller.dispose();
    twoSliceReverse.shikiClient.dispose();
    twoSliceReverse.engine.dispose();
  });

  it('P2-03：UnifiedDiff 摘要 Hunk 标题在未完整展开时不显示虚假总数，完整展开后按全部行号准确显示 +1,1000', () => {
    const slice0Lines: DiffLine[] = Array.from({ length: 500 }, (_, idx) => ({
      kind: 'Addition' as const,
      hunkId: 'hunk-0',
      oldLineNumber: null,
      newLineNumber: idx + 1,
      content: `const line_${idx + 1} = ${idx + 1};`,
    }));
    const slice1Lines: DiffLine[] = Array.from({ length: 500 }, (_, idx) => ({
      kind: 'Addition' as const,
      hunkId: 'hunk-0',
      oldLineNumber: null,
      newLineNumber: 500 + idx + 1,
      content: `const line_${500 + idx + 1} = ${500 + idx + 1};`,
    }));

    const slices: DiffChunkSlice[] = [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 2,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: 500,
        byteSize: 16_000,
      },
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 1,
        totalChunks: 2,
        offsetLines: 500,
        offsetBytes: 16_000,
        lineCount: 500,
        byteSize: 16_000,
      },
    ];

    const summaryDiff = makeTextDiffResponse({
      repoPath: 'src/thousand-lines.ts',
      displayPath: 'src/thousand-lines.ts',
      summaryOnly: true,
      truncatedReasons: ['MaxLines'],
      totalLines: 1000,
      totalBytes: 32_000,
      hunkCount: 1,
      chunkIndex: 0,
      totalChunks: 2,
      lines: [],
      chunks: slices,
    });

    // 1. 未展开任何分片：显示 Hunk #1 (hunk-0)
    const emptyRows = buildUnifiedDiffRows(summaryDiff, { expandedChunks: new Map() });
    expect(emptyRows[0]?.kind).toBe('hunk_header');
    expect(emptyRows[0]?.title).toBe('Hunk #1 (hunk-0)');

    // 2. 仅展开第 1 片（500 行）：绝不显示虚假总数 "+1,500"
    const partialFirstRows = buildUnifiedDiffRows(summaryDiff, {
      expandedChunks: new Map([['0:0', slice0Lines]]),
    });
    expect(partialFirstRows[0]?.title).toBe('Hunk #1 (hunk-0)');
    expect(partialFirstRows[0]?.title).not.toContain('+1,500');

    // 3. 仅展开第 2 片（501..1000）：绝不显示虚假总数 "+501,500"
    const partialSecondRows = buildUnifiedDiffRows(summaryDiff, {
      expandedChunks: new Map([['0:1', slice1Lines]]),
    });
    expect(partialSecondRows[0]?.title).toBe('Hunk #1 (hunk-0)');
    expect(partialSecondRows[0]?.title).not.toContain('+501,500');

    // 4. 两片全部展开：基于完整 1000 行计算准确标题 "@@ -0,0 +1,1000 @@ (hunk-0)"
    const fullExpanded = new Map<string, readonly DiffLine[]>([
      ['0:0', slice0Lines],
      ['0:1', slice1Lines],
    ]);
    const fullRows = buildUnifiedDiffRows(summaryDiff, { expandedChunks: fullExpanded });
    expect(fullRows[0]?.title).toBe('@@ -0,0 +1,1000 @@ (hunk-0)');

    const fullSsr = render(UnifiedDiff, {
      props: {
        diff: summaryDiff,
        expandedChunks: fullExpanded,
      },
    });
    expect(fullSsr.body).toContain('@@ -0,0 +1,1000 @@ (hunk-0)');
    expect(fullSsr.body).not.toContain('@@ -0,0 +1,500 @@');
  });

  it('P2-04：Shiki Worker 创建失败与运行时报错时释放失败实例、生产默认降级纯文本且后续连续请求不悬空', async () => {
    // 1. Worker 工厂创建抛错：生产默认降级纯文本，不重试坏工厂也不阻塞主线程
    let factoryCalls = 0;
    const brokenFactoryClient = createShikiHighlightClient({
      workerFactory: () => {
        factoryCalls += 1;
        throw new Error('Worker module load failed');
      },
    });

    const firstFallback = await brokenFactoryClient.highlightLines({
      contextKey: 'ctx-fail-init',
      filePath: 'src/app.ts',
      lines: [{ lineKey: 'l0', content: 'export const x = 1;', kind: 'Addition' }],
    });
    const secondFallback = await brokenFactoryClient.highlightLines({
      contextKey: 'ctx-fail-init',
      filePath: 'src/app.ts',
      lines: [{ lineKey: 'l1', content: 'export const y = 2;', kind: 'Addition' }],
    });

    expect(factoryCalls).toBe(1);
    expect(firstFallback.status).toBe('ok');
    expect(secondFallback.status).toBe('ok');
    if (firstFallback.status === 'ok' && secondFallback.status === 'ok') {
      expect(firstFallback.result.fallbackPlainText).toBe(true);
      expect(firstFallback.result.language).toBe(PLAIN_TEXT_LANGUAGE);
      expect(firstFallback.result.lines.l0).toEqual([{ content: 'export const x = 1;', offset: 0 }]);
      expect(secondFallback.result.fallbackPlainText).toBe(true);
      expect(secondFallback.result.lines.l1).toEqual([{ content: 'export const y = 2;', offset: 0 }]);
    }
    brokenFactoryClient.dispose();

    // 2. Worker 运行时 onerror：立即 terminate 清理坏实例、结算在途请求、后续连续请求走纯文本不悬空
    const harness = createManualWorkerHarness();
    let runtimeFactoryCalls = 0;
    const runtimeClient = createShikiHighlightClient({
      workerFactory: () => {
        runtimeFactoryCalls += 1;
        return harness.worker;
      },
    });

    const inFlightA = runtimeClient.highlightLines({
      contextKey: 'ctx-runtime-err',
      filePath: 'src/runtime.ts',
      lines: [{ lineKey: 'r0', content: 'const a = 1;', kind: 'Addition' }],
    });
    const inFlightB = runtimeClient.highlightLines({
      contextKey: 'ctx-runtime-err',
      filePath: 'src/runtime.ts',
      lines: [{ lineKey: 'r1', content: 'const b = 2;', kind: 'Addition' }],
    });
    expect(harness.sentMessages.filter((m) => m.type === 'highlight')).toHaveLength(2);

    // 触发运行时崩溃
    harness.emitError('Shiki worker crashed');

    expect(harness.isTerminated()).toBe(true);
    expect(harness.hasHandlers()).toBe(false);

    const [resA, resB] = await Promise.all([inFlightA, inFlightB]);
    expect(resA.status).toBe('ok');
    expect(resB.status).toBe('ok');
    if (resA.status === 'ok' && resB.status === 'ok') {
      expect(resA.result.fallbackPlainText).toBe(true);
      expect(resB.result.fallbackPlainText).toBe(true);
    }

    // 崩溃后连续请求不再复用坏 Worker、不再向坏 Worker 发消息、且立即完成不悬空
    const sentBefore = harness.sentMessages.length;
    const afterCrash = await runtimeClient.highlightLines({
      contextKey: 'ctx-runtime-err',
      filePath: 'src/runtime.ts',
      lines: [{ lineKey: 'r2', content: 'const c = 3;', kind: 'Addition' }],
    });
    expect(runtimeFactoryCalls).toBe(1);
    expect(harness.sentMessages.length).toBe(sentBefore);
    expect(afterCrash.status).toBe('ok');
    if (afterCrash.status === 'ok') {
      expect(afterCrash.result.fallbackPlainText).toBe(true);
      expect(afterCrash.result.language).toBe(PLAIN_TEXT_LANGUAGE);
    }
    runtimeClient.dispose();

    // 3. 显式设置 allowInlineFallback: true 时，Worker 创建失败可按需回退至内联 Shiki 引擎
    const explicitInlineClient = createShikiHighlightClient({
      allowInlineFallback: true,
      workerFactory: () => {
        throw new Error('Worker unavailable in test');
      },
    });
    const inlineOutcome = await explicitInlineClient.highlightLines({
      contextKey: 'ctx-inline-optin',
      filePath: 'src/optin.ts',
      lines: [{ lineKey: 'i0', content: 'export const ok = true;', kind: 'Addition' }],
    });
    expect(inlineOutcome.status).toBe('ok');
    if (inlineOutcome.status === 'ok') {
      expect(inlineOutcome.result.fallbackPlainText).toBe(false);
      expect(inlineOutcome.result.language).toBe('typescript');
    }
    explicitInlineClient.dispose();
  });
});
