// 12A.3 Split Diff 左右对齐虚拟滚动、占位行禁操作、Unified ↔ Split 滚位保留与双基准对齐回归单测

import fs from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'svelte/server';
import { compile } from 'svelte/compiler';
import type { Component } from 'svelte';
import * as TanstackVirtualModule from '@tanstack/svelte-virtual';
import * as ipcLibModule from '$lib/ipc';
import type {
  CommandError,
  DiffChunkSlice,
  DiffLine,
  DiffRequest,
  DiffResponse,
  FileStatusEntry,
} from '$lib/ipc';
import {
  APP_SHELL_DELIVERED_ACTION_IDS,
  APP_SHELL_DELIVERED_WAVES,
} from '../../src/app/shell-constants';
import { evaluateToolbarActionEnablement } from '../../src/components/toolbar/Toolbar.capability';
import {
  buildAlignedDiffRows,
  buildAlignedDiffRowsFromDiff,
  canOperateAlignedCell,
  captureAlignedScrollAnchor,
  computeAlignedColumnMetrics,
  createPlaceholderCell,
  isCodeCell,
  isPlaceholderCell,
  resolveAlignedRowIndexForAnchor,
  resolveAlignedScrollTopForAnchor,
  type AlignedSplitPairRow,
} from '../../src/components/diff-viewer/alignedRows';
import {
  buildUnifiedDiffRows,
  captureUnifiedScrollAnchor,
  resolveUnifiedScrollTopForAnchor,
} from '../../src/components/diff-viewer/unifiedDiffRows';
import * as unifiedDiffFormatModule from '../../src/components/diff-viewer/unifiedDiffFormat';
import * as unifiedDiffRowsModule from '../../src/components/diff-viewer/unifiedDiffRows';
import * as alignedRowsModule from '../../src/components/diff-viewer/alignedRows';
import * as splitHorizontalMetricsModule from '../../src/components/diff-viewer/splitHorizontalMetrics';
import * as splitSelectionModule from '../../src/components/diff-viewer/splitSelection';
import * as diffViewerModelModule from '../../src/components/diff-viewer/diffViewerModel';
import * as diffBasisModelModule from '../../src/components/diff-viewer/diffBasisModel';
import * as diffViewerControllerModule from '../../src/components/diff-viewer/diffViewerController';
import * as diffPreviewHandlesModule from '../../src/components/diff-viewer/diffPreviewHandles';
import * as diffViewerPropSyncModule from '../../src/components/diff-viewer/diffViewerPropSync';
import * as hunkActionsModelModule from '../../src/components/diff-viewer/hunkActionsModel';
import * as shikiWorkerModule from '../../src/components/diff-viewer/shiki.worker';
import {
  applyProgrammaticScrollTop,
  consumeProgrammaticScrollEcho,
  createProgrammaticScrollGuard,
} from '../../src/components/diff-viewer/unifiedDiffFormat';
import {
  buildSplitTrackWidthCss,
  evaluateSplitHorizontalReachability,
  measureMonospaceDisplayColumns,
} from '../../src/components/diff-viewer/splitHorizontalMetrics';
import {
  computeDragAutoScrollDelta,
  createSplitSelection,
  extendSplitSelection,
  extractSelectedSplitText,
  reconcileSplitSelection,
  resolveRowSelectionRange,
} from '../../src/components/diff-viewer/splitSelection';
import { createDiffViewerController } from '../../src/components/diff-viewer/diffViewerController';
import type { DiffViewerSplitSlotContext } from '../../src/components/diff-viewer/diffViewerModel';
import { createShikiHighlightClient, createShikiHighlightEngine } from '../../src/components/diff-viewer/shiki.worker';
import SplitDiff from '../../src/components/diff-viewer/SplitDiff.svelte';
import * as UnifiedDiffModule from '../../src/components/diff-viewer/UnifiedDiff.svelte';
import * as SplitDiffModule from '../../src/components/diff-viewer/SplitDiff.svelte';
import {
  REPO_ROOT,
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  svelteClientRuntime,
  unmount,
} from '../ui/a-shared';

type InMemoryHost = ReturnType<typeof createInMemorySvelteRenderer>;
type InMemoryRootNode = ReturnType<InMemoryHost['createHostRoot']>;
type InMemoryElement = NonNullable<ReturnType<InMemoryHost['findByTestId']>>;

function makeLine(
  kind: DiffLine['kind'],
  content: string,
  oldLineNumber: number | null,
  newLineNumber: number | null,
  hunkId = 'hunk-0',
): DiffLine {
  return {
    kind,
    content,
    oldLineNumber,
    newLineNumber,
    hunkId,
  };
}

function makeTextDiff(overrides: Partial<DiffResponse> = {}): DiffResponse {
  const lines = overrides.lines ?? [
    makeLine('Context', 'const header = true;', 1, 1, 'hunk-0'),
    makeLine('Deletion', 'const oldVal = 1;', 2, null, 'hunk-0'),
    makeLine('Addition', 'const newVal = 2;', null, 2, 'hunk-0'),
    makeLine('Context', 'export default true;', 3, 3, 'hunk-0'),
  ];
  return {
    repoId: overrides.repoId ?? 'repo-12a3',
    repoPath: overrides.repoPath ?? 'src/demo.ts',
    displayPath: overrides.displayPath ?? overrides.repoPath ?? 'src/demo.ts',
    oldPath: overrides.oldPath ?? null,
    newPath: overrides.newPath ?? null,
    oldMode: overrides.oldMode ?? '100644',
    newMode: overrides.newMode ?? '100644',
    basis: overrides.basis ?? 'Unstaged',
    kind: overrides.kind ?? 'Text',
    ignoreWhitespace: overrides.ignoreWhitespace ?? false,
    stateVersion: overrides.stateVersion ?? 1,
    indexVersion: overrides.indexVersion ?? 1,
    requestId: overrides.requestId ?? 'req-12a3-1',
    sourceFingerprint: overrides.sourceFingerprint ?? 'sha256:fp-12a3-1',
    commitOid: overrides.commitOid ?? null,
    parentOid: overrides.parentOid ?? null,
    hunkCount: overrides.hunkCount ?? 1,
    totalLines: overrides.totalLines ?? lines.length,
    totalBytes:
      overrides.totalBytes ?? lines.reduce((sum, item) => sum + item.content.length + 1, 0),
    maxLineChars:
      overrides.maxLineChars ??
      lines.reduce((max, item) => Math.max(max, item.content.length), 0),
    summaryOnly: overrides.summaryOnly ?? false,
    truncatedReasons: overrides.truncatedReasons ?? [],
    chunkIndex: overrides.chunkIndex ?? 0,
    totalChunks: overrides.totalChunks ?? 1,
    offsetLines: overrides.offsetLines ?? 0,
    offsetBytes: overrides.offsetBytes ?? 0,
    chunks: overrides.chunks ?? [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: lines.length,
        byteSize: lines.reduce((sum, item) => sum + item.content.length + 1, 0),
      },
    ],
    lines,
    contentText: overrides.contentText ?? null,
    imageDiff: overrides.imageDiff ?? null,
  };
}

/** 构造包含多段不对称修改块与大量上下文行的大文本 Diff，便于验证虚拟滚动与跨视图滚位映射 */
function makeLargeAsymmetricDiff(overrides: Partial<DiffResponse> = {}): DiffResponse {
  const lines: DiffLine[] = [];
  let oldNo = 1;
  let newNo = 1;

  // Hunk 0：前导上下文 + 12 删 12 增配对块（Unified 占 24 行，Split 仅占 12 行）+ 后置长上下文
  for (let i = 0; i < 6; i += 1) {
    lines.push(makeLine('Context', `// hunk0 lead ctx ${i}`, oldNo, newNo, 'hunk-0'));
    oldNo += 1;
    newNo += 1;
  }
  for (let i = 0; i < 12; i += 1) {
    lines.push(makeLine('Deletion', `const removed_${i} = ${i};`, oldNo, null, 'hunk-0'));
    oldNo += 1;
  }
  for (let i = 0; i < 12; i += 1) {
    lines.push(makeLine('Addition', `const added_${i} = ${i * 10};`, null, newNo, 'hunk-0'));
    newNo += 1;
  }
  for (let i = 0; i < 60; i += 1) {
    lines.push(makeLine('Context', `const middle_ctx_${i} = ${i};`, oldNo, newNo, 'hunk-0'));
    oldNo += 1;
    newNo += 1;
  }

  // Hunk 1：8 删 2 增（右侧补 6 个 placeholder）+ 120 行上下文
  oldNo += 20;
  newNo += 20;
  for (let i = 0; i < 8; i += 1) {
    lines.push(makeLine('Deletion', `const h1_del_${i} = true;`, oldNo, null, 'hunk-1'));
    oldNo += 1;
  }
  for (let i = 0; i < 2; i += 1) {
    lines.push(makeLine('Addition', `const h1_add_${i} = false;`, null, newNo, 'hunk-1'));
    newNo += 1;
  }
  for (let i = 0; i < 120; i += 1) {
    lines.push(makeLine('Context', `export const tail_${i} = ${i};`, oldNo, newNo, 'hunk-1'));
    oldNo += 1;
    newNo += 1;
  }

  const hunk0Lines = lines.filter((l) => l.hunkId === 'hunk-0');
  const hunk1Lines = lines.filter((l) => l.hunkId === 'hunk-1');

  return makeTextDiff({
    repoPath: 'src/large-asymmetric.ts',
    displayPath: 'src/large-asymmetric.ts',
    sourceFingerprint: 'sha256:large-asym',
    hunkCount: 2,
    lines,
    chunks: [
      {
        hunkId: 'hunk-0',
        hunkIndex: 0,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: 0,
        lineCount: hunk0Lines.length,
        byteSize: hunk0Lines.reduce((s, l) => s + l.content.length + 1, 0),
      },
      {
        hunkId: 'hunk-1',
        hunkIndex: 1,
        chunkIndex: 0,
        totalChunks: 1,
        offsetLines: 0,
        offsetBytes: hunk0Lines.reduce((s, l) => s + l.content.length + 1, 0),
        lineCount: hunk1Lines.length,
        byteSize: hunk1Lines.reduce((s, l) => s + l.content.length + 1, 0),
      },
    ],
    ...overrides,
  });
}

function collectElementsByTestId(
  node: InMemoryRootNode | InMemoryElement,
  testId: string,
  acc: InMemoryElement[] = [],
): InMemoryElement[] {
  if (node.kind === 'element' && node.getAttribute('data-testid') === testId) {
    acc.push(node);
  }
  for (const child of node.children) {
    if (child.kind === 'element') {
      collectElementsByTestId(child, testId, acc);
    }
  }
  return acc;
}

function collectAllDescendantElements(
  node: InMemoryRootNode | InMemoryElement,
  acc: InMemoryElement[] = [],
): InMemoryElement[] {
  for (const child of node.children) {
    if (child.kind === 'element') {
      acc.push(child);
      collectAllDescendantElements(child, acc);
    }
  }
  return acc;
}

/**
 * 局部编译 DiffViewer + DiffViewerBody（可选把动态 import('./SplitDiff.svelte') 绑定至真实编译的 ClientSplitDiff 或故障模拟）
 * 用于零侵入验证 DiffViewerBody 默认懒加载 SplitDiff、外部 splitSlot 优先及失败回退 diff-fallback-split。
 */
async function compileDiffViewerWithDynamicSplitLoader(
  renderer: ReturnType<typeof createInMemorySvelteRenderer>['renderer'],
  options: { splitLoadMode: 'resolve_real' | 'reject_load' },
): Promise<Component<Record<string, unknown>, Record<string, never>>> {
  const customRendererSpec = 'virtual:turret-12a3-renderer';
  const svelteInternalClientUrl = pathToFileURL(
    fs.realpathSync(path.resolve(REPO_ROOT, 'node_modules/svelte/src/internal/client/index.js')),
  ).href;
  const svelteInternalClient: unknown = await import(svelteInternalClientUrl);

  const rewriteToFactory = (code: string): string => {
    const prelude: string[] = [];
    const importRe = /^import\s+(?:(['"][^'"]+['"])|([\s\S]*?)\s+from\s+['"]([^'"]+)['"])\s*;?\s*/gm;
    let cursor = 0;
    let seq = 0;
    let match: RegExpExecArray | null;
    while ((match = importRe.exec(code)) !== null) {
      const gap = code.slice(cursor, match.index).trim();
      if (gap.length > 0 && !gap.startsWith('//') && !gap.startsWith('/*')) {
        break;
      }
      cursor = importRe.lastIndex;
      if (match[1] !== undefined) {
        // 忽略副作用导入（如 svelte/internal/flags/*）
        continue;
      }
      const clause = (match[2] ?? '').trim();
      const spec = match[3] ?? '';
      const modVar = `__m${seq}`;
      seq += 1;
      prelude.push(`const ${modVar} = __require(${JSON.stringify(spec)});`);
      if (clause.startsWith('* as ')) {
        prelude.push(`const ${clause.slice(5).trim()} = ${modVar};`);
        continue;
      }
      if (clause.startsWith('{') && clause.endsWith('}')) {
        const inner = clause.slice(1, -1).replace(/\s+as\s+/g, ': ');
        prelude.push(`const { ${inner} } = ${modVar};`);
        continue;
      }
      const commaIdx = clause.indexOf(',');
      if (commaIdx > 0) {
        const defName = clause.slice(0, commaIdx).trim();
        const rest = clause.slice(commaIdx + 1).trim();
        prelude.push(`const ${defName} = ${modVar}.default ?? ${modVar};`);
        if (rest.startsWith('* as ')) {
          prelude.push(`const ${rest.slice(5).trim()} = ${modVar};`);
        } else if (rest.startsWith('{') && rest.endsWith('}')) {
          const inner = rest.slice(1, -1).replace(/\s+as\s+/g, ': ');
          prelude.push(`const { ${inner} } = ${modVar};`);
        }
        continue;
      }
      prelude.push(`const ${clause} = ${modVar}.default ?? ${modVar};`);
    }

    let body = code.slice(cursor);
    body = body.replace(/^export\s+\*\s+(?:as\s+[A-Za-z0-9_$]+\s+)?from\s+['"][^'"]+['"]\s*;?/gm, '');
    body = body.replace(/^export\s*\{[\s\S]*?\}\s*(?:from\s+['"][^'"]+['"])?\s*;?/gm, '');
    body = body.replace(/^export\s+((?:async\s+)?function|const|let|var|class)\b/gm, '$1');

    const defaultFnRe = /^export\s+default\s+function\s+([A-Za-z0-9_$]+)\b/m;
    const defaultFnMatch = defaultFnRe.exec(body);
    if (defaultFnMatch) {
      body = body.replace(defaultFnRe, 'function $1');
      return `'use strict';\n${prelude.join('\n')}\n${body}\nreturn ${defaultFnMatch[1]};`;
    }
    body = body.replace(/^export\s+default\s+([A-Za-z0-9_$]+)\s*;?/m, 'return $1;');
    return `'use strict';\n${prelude.join('\n')}\n${body}`;
  };

  const baseDeps: Record<string, unknown> = {
    [customRendererSpec]: { default: renderer },
    'svelte/internal/client': svelteInternalClient,
    svelte: svelteClientRuntime,
    '@tanstack/svelte-virtual': TanstackVirtualModule,
    '$lib/ipc': ipcLibModule,
    './shiki.worker': shikiWorkerModule,
    './unifiedDiffFormat': unifiedDiffFormatModule,
    './unifiedDiffRows': unifiedDiffRowsModule,
    './alignedRows': alignedRowsModule,
    './splitHorizontalMetrics': splitHorizontalMetricsModule,
    './splitSelection': splitSelectionModule,
    './diffViewerModel': diffViewerModelModule,
    './diffBasisModel': diffBasisModelModule,
    './diffViewerController': diffViewerControllerModule,
    './diffPreviewHandles': diffPreviewHandlesModule,
    './diffViewerPropSync': diffViewerPropSyncModule,
    './hunkActionsModel': hunkActionsModelModule,
  };

  const compileLocal = (
    filename: string,
    deps: Record<string, unknown>,
    dynamicImportHandler?: (spec: string) => Promise<unknown>,
  ): unknown => {
    const src = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/diff-viewer', filename),
      'utf8',
    );
    const compiled = compile(src, {
      filename,
      generate: 'client',
      dev: false,
      discloseVersion: false,
      experimental: {
        customRenderer: customRendererSpec,
      },
    });
    const jsCode =
      dynamicImportHandler !== undefined
        ? compiled.js.code.replace(/\bimport\s*\(/g, '__dynamicImport(')
        : compiled.js.code;
    const factoryCode = rewriteToFactory(jsCode);
    const factory = new Function('__require', '__dynamicImport', factoryCode) as (
      req: (spec: string) => unknown,
      dynImp: (spec: string) => Promise<unknown>,
    ) => unknown;
    return factory(
      (spec) => {
        if (!Object.prototype.hasOwnProperty.call(deps, spec)) {
          throw new Error(`Missing dep "${spec}" for "${filename}"`);
        }
        return deps[spec];
      },
      dynamicImportHandler ??
        ((spec: string) => Promise.reject(new Error(`Unexpected dynamic import: ${spec}`))),
    );
  };

  const clientHunkActions = compileLocal('HunkActions.svelte', baseDeps);
  const clientHunkDiscardDialog = compileLocal('HunkDiscardDialog.svelte', baseDeps);
  const diffDeps: Record<string, unknown> = {
    ...baseDeps,
    './HunkActions.svelte': { default: clientHunkActions },
  };
  const clientUnified = compileLocal('UnifiedDiff.svelte', diffDeps);
  const clientSplit = compileLocal('SplitDiff.svelte', diffDeps);
  const clientToolbar = compileLocal('DiffViewerToolbar.svelte', baseDeps);

  const bodyDeps: Record<string, unknown> = {
    ...diffDeps,
    './UnifiedDiff.svelte': {
      ...UnifiedDiffModule,
      default: clientUnified,
    },
  };
  const clientBody = compileLocal('DiffViewerBody.svelte', bodyDeps, async (spec) => {
    if (spec === './SplitDiff.svelte') {
      if (options.splitLoadMode === 'resolve_real') {
        return {
          ...SplitDiffModule,
          default: clientSplit,
        };
      }
      throw new Error('Simulated dynamic import failure for SplitDiff');
    }
    throw new Error(`Unexpected dynamic import: ${spec}`);
  });

  const viewerDeps: Record<string, unknown> = {
    ...bodyDeps,
    './DiffViewerToolbar.svelte': { default: clientToolbar },
    './DiffViewerBody.svelte': { default: clientBody },
    './HunkDiscardDialog.svelte': { default: clientHunkDiscardDialog },
  };
  const clientViewer = compileLocal('DiffViewer.svelte', viewerDeps);
  return clientViewer as Component<Record<string, unknown>, Record<string, never>>;
}

describe('12A.3 alignedRows 对齐行模型：配对、空占位行、NoNewline、Hunk 头与分片保留', () => {
  it('修改块连续删除与新增按顺序两两配对，上下文行左右两侧一致并保留各自旧/新行号', () => {
    const diff = makeTextDiff({
      lines: [
        makeLine('Context', 'const a = 1;', 10, 10, 'hunk-0'),
        makeLine('Deletion', 'const b = 2;', 11, null, 'hunk-0'),
        makeLine('Deletion', 'const c = 3;', 12, null, 'hunk-0'),
        makeLine('Addition', 'const b = 20;', null, 11, 'hunk-0'),
        makeLine('Addition', 'const c = 30;', null, 12, 'hunk-0'),
        makeLine('Context', 'const d = 4;', 13, 13, 'hunk-0'),
      ],
    });

    const unified = buildUnifiedDiffRows(diff);
    const aligned = buildAlignedDiffRows(unified);

    // 1 个 hunk_header + 1 个 context + 2 个配对 modified + 1 个 context = 5 行（Unified 为 7 行）
    expect(unified).toHaveLength(7);
    expect(aligned).toHaveLength(5);
    expect(aligned[0].kind).toBe('hunk_header');
    if (aligned[0].kind === 'hunk_header') {
      expect(aligned[0].title).toContain('@@ -10,4 +10,4 @@');
    }

    const rowCtxTop = aligned[1] as AlignedSplitPairRow;
    expect(rowCtxTop.pairKind).toBe('context');
    expect(isCodeCell(rowCtxTop.left)).toBe(true);
    expect(isCodeCell(rowCtxTop.right)).toBe(true);
    if (isCodeCell(rowCtxTop.left) && isCodeCell(rowCtxTop.right)) {
      expect(rowCtxTop.left.line.content).toBe('const a = 1;');
      expect(rowCtxTop.right.line.content).toBe('const a = 1;');
      expect(rowCtxTop.left.lineNumber).toBe(10);
      expect(rowCtxTop.right.lineNumber).toBe(10);
    }

    const rowMod1 = aligned[2] as AlignedSplitPairRow;
    const rowMod2 = aligned[3] as AlignedSplitPairRow;
    expect(rowMod1.pairKind).toBe('modified');
    expect(rowMod2.pairKind).toBe('modified');
    if (isCodeCell(rowMod1.left) && isCodeCell(rowMod1.right)) {
      expect(rowMod1.left.line.content).toBe('const b = 2;');
      expect(rowMod1.left.lineNumber).toBe(11);
      expect(rowMod1.right.line.content).toBe('const b = 20;');
      expect(rowMod1.right.lineNumber).toBe(11);
    }
    if (isCodeCell(rowMod2.left) && isCodeCell(rowMod2.right)) {
      expect(rowMod2.left.line.content).toBe('const c = 3;');
      expect(rowMod2.left.lineNumber).toBe(12);
      expect(rowMod2.right.line.content).toBe('const c = 30;');
      expect(rowMod2.right.lineNumber).toBe(12);
    }

    const rowCtxBottom = aligned[4] as AlignedSplitPairRow;
    expect(rowCtxBottom.pairKind).toBe('context');
    if (isCodeCell(rowCtxBottom.left) && isCodeCell(rowCtxBottom.right)) {
      expect(rowCtxBottom.left.lineNumber).toBe(13);
      expect(rowCtxBottom.right.lineNumber).toBe(13);
    }
  });

  it('纯增、纯删及左右行数不等区段在较短一侧补空占位行，且占位行明确标记不可操作', () => {
    const diff = makeTextDiff({
      lines: [
        // 1. 纯删区段（2 行）
        makeLine('Deletion', 'drop_1();', 1, null, 'hunk-0'),
        makeLine('Deletion', 'drop_2();', 2, null, 'hunk-0'),
        makeLine('Context', 'sep_1();', 3, 1, 'hunk-0'),
        // 2. 纯增区段（2 行）
        makeLine('Addition', 'add_1();', null, 2, 'hunk-0'),
        makeLine('Addition', 'add_2();', null, 3, 'hunk-0'),
        makeLine('Context', 'sep_2();', 4, 4, 'hunk-0'),
        // 3. 左多右少（3 删 1 增 -> 右侧补 2 个占位行）
        makeLine('Deletion', 'old_a();', 5, null, 'hunk-0'),
        makeLine('Deletion', 'old_b();', 6, null, 'hunk-0'),
        makeLine('Deletion', 'old_c();', 7, null, 'hunk-0'),
        makeLine('Addition', 'new_a();', null, 5, 'hunk-0'),
        makeLine('Context', 'sep_3();', 8, 6, 'hunk-0'),
        // 4. 左少右多（1 删 3 增 -> 左侧补 2 个占位行）
        makeLine('Deletion', 'old_x();', 9, null, 'hunk-0'),
        makeLine('Addition', 'new_x();', null, 7, 'hunk-0'),
        makeLine('Addition', 'new_y();', null, 8, 'hunk-0'),
        makeLine('Addition', 'new_z();', null, 9, 'hunk-0'),
      ],
    });

    const aligned = buildAlignedDiffRowsFromDiff(diff);
    const pairs = aligned.filter((r): r is AlignedSplitPairRow => r.kind === 'pair');

    // 纯删 2 + ctx 1 + 纯增 2 + ctx 1 + (3删1增=3) + ctx 1 + (1删3增=3) = 13 对齐行
    expect(pairs).toHaveLength(13);

    // 纯删 2 行：左真实、右占位
    for (const row of pairs.slice(0, 2)) {
      expect(row.pairKind).toBe('deletion');
      expect(isCodeCell(row.left)).toBe(true);
      expect(canOperateAlignedCell(row.left)).toBe(true);
      expect(isPlaceholderCell(row.right)).toBe(true);
      expect(canOperateAlignedCell(row.right)).toBe(false);
      expect(row.right.interactive).toBe(false);
      expect(row.right.lineNumber).toBeNull();
      expect(row.right.lineKey).toBeNull();
      expect(row.right.line).toBeNull();
    }

    // 纯增 2 行：左占位、右真实
    for (const row of pairs.slice(3, 5)) {
      expect(row.pairKind).toBe('addition');
      expect(isPlaceholderCell(row.left)).toBe(true);
      expect(canOperateAlignedCell(row.left)).toBe(false);
      expect(row.left.interactive).toBe(false);
      expect(row.left.lineNumber).toBeNull();
      expect(isCodeCell(row.right)).toBe(true);
    }

    // 左多右少：第 1 行配对，第 2/3 行右侧补占位
    expect(pairs[6].pairKind).toBe('modified');
    expect(isCodeCell(pairs[6].left) && isCodeCell(pairs[6].right)).toBe(true);
    expect(pairs[7].pairKind).toBe('deletion');
    expect(isPlaceholderCell(pairs[7].right)).toBe(true);
    expect(pairs[8].pairKind).toBe('deletion');
    expect(isPlaceholderCell(pairs[8].right)).toBe(true);

    // 左少右多：第 1 行配对，第 2/3 行左侧补占位
    expect(pairs[10].pairKind).toBe('modified');
    expect(isCodeCell(pairs[10].left) && isCodeCell(pairs[10].right)).toBe(true);
    expect(pairs[11].pairKind).toBe('addition');
    expect(isPlaceholderCell(pairs[11].left)).toBe(true);
    expect(pairs[12].pairKind).toBe('addition');
    expect(isPlaceholderCell(pairs[12].left)).toBe(true);

    const metrics = computeAlignedColumnMetrics(aligned);
    expect(metrics.placeholderCount).toBe(8);
    expect(canOperateAlignedCell(createPlaceholderCell())).toBe(false);
  });

  it('精确保留三类 NoNewline 标记（仅旧侧、仅新侧、双侧）且不打断相邻删除/新增配对，跨 Hunk 不串配', () => {
    const diff = makeTextDiff({
      hunkCount: 3,
      lines: [
        // Hunk 0：旧文件末尾无换行，新文件有换行（不打断 old/new 配对）
        makeLine('Deletion', 'old tail no eol', 5, null, 'hunk-0'),
        makeLine('NoNewline', 'No newline at end of file', null, null, 'hunk-0'),
        makeLine('Addition', 'new tail with eol', null, 5, 'hunk-0'),
        // Hunk 1：仅新文件末尾无换行（且不能与 Hunk 0 串配）
        makeLine('Deletion', 'h1 old', 10, null, 'hunk-1'),
        makeLine('Addition', 'h1 new no eol', null, 10, 'hunk-1'),
        makeLine('NoNewline', 'No newline at end of file', null, null, 'hunk-1'),
        // Hunk 2：Context 后双侧均无末尾换行
        makeLine('Context', 'same eof', 20, 20, 'hunk-2'),
        makeLine('NoNewline', 'No newline at end of file', null, null, 'hunk-2'),
      ],
      chunks: [
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 0, totalChunks: 1, offsetLines: 0, offsetBytes: 0, lineCount: 3, byteSize: 64 },
        { hunkId: 'hunk-1', hunkIndex: 1, chunkIndex: 0, totalChunks: 1, offsetLines: 0, offsetBytes: 64, lineCount: 3, byteSize: 64 },
        { hunkId: 'hunk-2', hunkIndex: 2, chunkIndex: 0, totalChunks: 1, offsetLines: 0, offsetBytes: 128, lineCount: 2, byteSize: 48 },
      ],
    });

    const aligned = buildAlignedDiffRowsFromDiff(diff);
    const hunkHeaders = aligned.filter((r) => r.kind === 'hunk_header');
    expect(hunkHeaders).toHaveLength(3);

    const h0Pairs = aligned.filter(
      (r): r is AlignedSplitPairRow => r.kind === 'pair' && r.hunkId === 'hunk-0',
    );
    expect(h0Pairs).toHaveLength(2);
    // 第 1 行成功两两配对
    expect(h0Pairs[0].pairKind).toBe('modified');
    expect(isCodeCell(h0Pairs[0].left) && isCodeCell(h0Pairs[0].right)).toBe(true);
    // 第 2 行仅左侧有 NoNewline，右侧为占位行
    expect(h0Pairs[1].pairKind).toBe('no_newline');
    expect(isCodeCell(h0Pairs[1].left) && h0Pairs[1].left.line.kind === 'NoNewline').toBe(true);
    expect(isPlaceholderCell(h0Pairs[1].right)).toBe(true);

    const h1Pairs = aligned.filter(
      (r): r is AlignedSplitPairRow => r.kind === 'pair' && r.hunkId === 'hunk-1',
    );
    expect(h1Pairs).toHaveLength(2);
    expect(h1Pairs[0].pairKind).toBe('modified');
    expect(h1Pairs[1].pairKind).toBe('no_newline');
    expect(isPlaceholderCell(h1Pairs[1].left)).toBe(true);
    expect(isCodeCell(h1Pairs[1].right) && h1Pairs[1].right.line.kind === 'NoNewline').toBe(true);

    const h2Pairs = aligned.filter(
      (r): r is AlignedSplitPairRow => r.kind === 'pair' && r.hunkId === 'hunk-2',
    );
    expect(h2Pairs).toHaveLength(2);
    expect(h2Pairs[0].pairKind).toBe('context');
    expect(h2Pairs[1].pairKind).toBe('no_newline');
    expect(isCodeCell(h2Pairs[1].left) && h2Pairs[1].left.line.kind === 'NoNewline').toBe(true);
    expect(isCodeCell(h2Pairs[1].right) && h2Pairs[1].right.line.kind === 'NoNewline').toBe(true);
  });

  it('摘要模式保留跨列分片展开行，按需展开分片后正确转为左右对齐行', () => {
    const slice0: DiffChunkSlice = {
      hunkId: 'hunk-0',
      hunkIndex: 0,
      chunkIndex: 0,
      totalChunks: 2,
      offsetLines: 0,
      offsetBytes: 0,
      lineCount: 2,
      byteSize: 40,
    };
    const slice1: DiffChunkSlice = {
      hunkId: 'hunk-0',
      hunkIndex: 0,
      chunkIndex: 1,
      totalChunks: 2,
      offsetLines: 2,
      offsetBytes: 40,
      lineCount: 2,
      byteSize: 40,
    };
    const summaryDiff = makeTextDiff({
      summaryOnly: true,
      truncatedReasons: ['MaxLines'],
      totalLines: 4,
      totalBytes: 80,
      chunks: [slice0, slice1],
      lines: [],
      totalChunks: 2,
    });

    const collapsed = buildAlignedDiffRowsFromDiff(summaryDiff);
    expect(collapsed.map((r) => r.kind)).toEqual(['hunk_header', 'chunk_expand', 'chunk_expand']);

    const expandedChunks = new Map<string, readonly DiffLine[]>([
      [
        '0:0',
        [
          makeLine('Deletion', 'old_chunk0();', 1, null, 'hunk-0'),
          makeLine('Addition', 'new_chunk0();', null, 1, 'hunk-0'),
        ],
      ],
    ]);
    const chunkErr: CommandError = {
      code: 'IoError',
      message: '读取分片失败',
      retryable: true,
      details: {},
    };
    const partial = buildAlignedDiffRowsFromDiff(summaryDiff, {
      expandedChunks,
      chunkErrors: new Map([['0:1', chunkErr]]),
    });
    expect(partial.map((r) => r.kind)).toEqual(['hunk_header', 'pair', 'chunk_expand']);
    if (partial[2].kind === 'chunk_expand') {
      expect(partial[2].error?.code).toBe('IoError');
    }
  });
});

describe('12A.3 SplitDiff.svelte 渲染：空占位零操作、长行横向滚动与摘要交互', () => {
  it('空占位行在真实挂载 DOM 中无行号、无交互按钮、无 tabindex、无 .diff-content', async () => {
    const diff = makeTextDiff({
      lines: [
        makeLine('Deletion', 'only_old_1();', 1, null, 'hunk-0'),
        makeLine('Deletion', 'only_old_2();', 2, null, 'hunk-0'),
        makeLine('Context', 'shared();', 3, 1, 'hunk-0'),
        makeLine('Addition', 'only_new_1();', null, 2, 'hunk-0'),
      ],
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientSplitDiff = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/diff-viewer/SplitDiff.svelte',
        host.renderer,
      );
      mounted = mount(ClientSplitDiff, {
        target: root,
        renderer: host.renderer,
        props: {
          diff,
          viewportHeight: 320,
          rowHeight: 22,
        },
      });
      flushSync();

      const placeholders = collectElementsByTestId(root, 'split-cell-placeholder');
      // 2 个纯删的右侧占位 + 1 个纯增的左侧占位 = 3 个占位单元格
      expect(placeholders).toHaveLength(3);
      expect(placeholders.filter((el) => el.getAttribute('data-side') === 'right')).toHaveLength(2);
      expect(placeholders.filter((el) => el.getAttribute('data-side') === 'left')).toHaveLength(1);

      for (const placeholder of placeholders) {
        expect(placeholder.getAttribute('data-placeholder')).toBe('true');
        expect(placeholder.getAttribute('data-interactive')).toBe('false');
        expect(placeholder.getAttribute('aria-hidden')).toBe('true');
        expect(placeholder.getAttribute('tabindex')).toBeNull();
        expect(placeholder.listeners.size).toBe(0);
        // 占位单元格文本必须为空（无虚假行号、无 +/- 前缀）
        expect(host.getTextContent(placeholder).trim()).toBe('');

        const descendants = collectAllDescendantElements(placeholder);
        for (const desc of descendants) {
          expect(['button', 'input', 'a', 'select', 'textarea']).not.toContain(
            desc.tag.toLowerCase(),
          );
          expect(desc.getAttribute('tabindex')).toBeNull();
          expect(desc.listeners.size).toBe(0);
          expect(desc.getAttribute('class') ?? '').not.toContain('diff-content');
        }
      }

      // 真实代码单元格则完整展示行号、前缀与内容
      const codeCells = collectElementsByTestId(root, 'split-cell-code');
      expect(codeCells).toHaveLength(5);
      expect(
        codeCells.some(
          (el) =>
            el.getAttribute('data-side') === 'left' &&
            el.getAttribute('data-line-number') === '1' &&
            host.getTextContent(el).includes('only_old_1();'),
        ),
      ).toBe(true);
      expect(
        codeCells.some(
          (el) =>
            el.getAttribute('data-side') === 'right' &&
            el.getAttribute('data-line-number') === '2' &&
            host.getTextContent(el).includes('only_new_1();'),
        ),
      ).toBe(true);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('长行完整渲染不截断，且左右列横向滚动条相互独立控制各自列内容平移', async () => {
    const longLeft = `const leftLongPayload = "${'L'.repeat(240)}";`;
    const longRight = `const rightLongPayload = "${'R'.repeat(260)}";`;
    const diff = makeTextDiff({
      lines: [
        makeLine('Deletion', longLeft, 1, null, 'hunk-0'),
        makeLine('Addition', longRight, null, 1, 'hunk-0'),
      ],
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientSplitDiff = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/diff-viewer/SplitDiff.svelte',
        host.renderer,
      );
      mounted = mount(ClientSplitDiff, {
        target: root,
        renderer: host.renderer,
        props: {
          diff,
          viewportHeight: 240,
          rowHeight: 22,
        },
      });
      flushSync();

      const splitRoot = host.findByTestId(root, 'split-diff-root')!;
      expect(splitRoot.getAttribute('data-has-long-line')).toBe('true');
      expect(Number(splitRoot.getAttribute('data-max-left-chars'))).toBe(longLeft.length);
      expect(Number(splitRoot.getAttribute('data-max-right-chars'))).toBe(longRight.length);
      expect(host.getTextContent(root)).toContain(longLeft);
      expect(host.getTextContent(root)).toContain(longRight);

      // 仅拖动左侧横向滚动条，右侧保持 0 不漂移
      const leftHScroll = host.findByTestId(root, 'split-diff-hscroll-left')!;
      const rightHScroll = host.findByTestId(root, 'split-diff-hscroll-right')!;
      leftHScroll.scrollLeft = 180;
      host.dispatchEvent(leftHScroll, 'scroll');
      flushSync();
      expect(splitRoot.getAttribute('data-left-scroll-left')).toBe('180');
      expect(splitRoot.getAttribute('data-right-scroll-left')).toBe('0');

      const codeCells = collectElementsByTestId(root, 'split-cell-code');
      const leftCodeEl = collectAllDescendantElements(
        codeCells.find((c) => c.getAttribute('data-side') === 'left')!,
      ).find((el) => el.tag.toLowerCase() === 'code')!;
      const rightCodeEl = collectAllDescendantElements(
        codeCells.find((c) => c.getAttribute('data-side') === 'right')!,
      ).find((el) => el.tag.toLowerCase() === 'code')!;
      expect(leftCodeEl.getAttribute('style')).toContain('translateX(-180px)');
      expect(rightCodeEl.getAttribute('style') ?? '').not.toContain('translateX');

      // 独立拖动右侧横向滚动条，左右互不覆盖
      rightHScroll.scrollLeft = 240;
      host.dispatchEvent(rightHScroll, 'scroll');
      flushSync();
      expect(splitRoot.getAttribute('data-left-scroll-left')).toBe('180');
      expect(splitRoot.getAttribute('data-right-scroll-left')).toBe('240');
      expect(rightCodeEl.getAttribute('style')).toContain('translateX(-240px)');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('大 Diff 虚拟滚动只渲染视口及 overscan 子集，且左右列共用同一批对齐虚拟行无漂移', () => {
    const largeDiff = makeLargeAsymmetricDiff();
    const aligned = buildAlignedDiffRowsFromDiff(largeDiff);
    expect(aligned.length).toBeGreaterThan(200);

    const html = render(SplitDiff, {
      props: {
        diff: largeDiff,
        viewportHeight: 220,
        rowHeight: 22,
        overscan: 4,
      },
    }).body;

    expect(html).toContain('data-testid="split-diff-viewport"');
    expect(html).toContain(`data-total-rows="${aligned.length}"`);
    // 220px / 22px = 10 行可见 + 下方 4 行 overscan => 仅渲染约 14 行，远小于总行数
    const renderedRowsMatch = /data-rendered-rows="(\d+)"/.exec(html);
    expect(renderedRowsMatch).not.toBeNull();
    const renderedCount = Number(renderedRowsMatch?.[1] ?? '0');
    expect(renderedCount).toBeGreaterThan(0);
    expect(renderedCount).toBeLessThan(30);
  });

  it('摘要模式下在 SplitDiff 中点击分片展开按钮触发 onExpandChunk 回调', async () => {
    const slice0: DiffChunkSlice = {
      hunkId: 'hunk-0',
      hunkIndex: 0,
      chunkIndex: 0,
      totalChunks: 2,
      offsetLines: 0,
      offsetBytes: 0,
      lineCount: 10,
      byteSize: 256,
    };
    const summaryDiff = makeTextDiff({
      summaryOnly: true,
      truncatedReasons: ['MaxLines'],
      totalLines: 20,
      totalBytes: 512,
      chunks: [slice0],
      lines: [],
      totalChunks: 2,
    });
    const onExpandChunk = vi.fn();

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSplitDiff = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/diff-viewer/SplitDiff.svelte',
        host.renderer,
      );
      mounted = mount(ClientSplitDiff, {
        target: root,
        renderer: host.renderer,
        props: {
          diff: summaryDiff,
          onExpandChunk,
        },
      });
      flushSync();

      expect(host.findByTestId(root, 'split-diff-summary-banner')).not.toBeNull();
      const expandBtn = host.findByTestId(root, 'diff-expand-chunk-btn-0-0')!;
      expect(expandBtn).not.toBeNull();
      host.dispatchEvent(expandBtn, 'click');
      expect(onExpandChunk).toHaveBeenCalledTimes(1);
      expect(onExpandChunk).toHaveBeenCalledWith(slice0);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('12A.3 Unified ↔ Split 切换保留滚动位置与默认 SplitDiff / splitSlot 接入', () => {
  it('纯逻辑双向锚点映射：经过不对称配对块后 Unified ↔ Split 精确回到同一逻辑行（零像素漂移）', () => {
    const diff = makeLargeAsymmetricDiff();
    const unified = buildUnifiedDiffRows(diff);
    const aligned = buildAlignedDiffRows(unified);

    // 定位 Hunk 0 之后的 middle_ctx_25（它前面有 12 删 12 增块，Unified 与 Split 索引相差 12 行）
    const targetUnifiedIdx = unified.findIndex(
      (r) => r.kind === 'code_line' && r.line.content === 'const middle_ctx_25 = 25;',
    );
    expect(targetUnifiedIdx).toBeGreaterThan(30);

    const rowHeight = 22;
    const unifiedScrollTop = targetUnifiedIdx * rowHeight + 7;
    const fromUnifiedAnchor = captureUnifiedScrollAnchor(unified, unifiedScrollTop, rowHeight);
    expect(fromUnifiedAnchor).not.toBeNull();
    expect(fromUnifiedAnchor?.kind).toBe('code_line');

    // 映射到 Split：索引严格少 12 行（因 12 删 12 增两两配对），但指向同一逻辑行
    const mappedAlignedIdx = resolveAlignedRowIndexForAnchor(aligned, fromUnifiedAnchor);
    expect(mappedAlignedIdx).toBe(targetUnifiedIdx - 12);
    const mappedSplitTop = resolveAlignedScrollTopForAnchor(aligned, fromUnifiedAnchor, rowHeight);
    expect(mappedSplitTop).toBe((targetUnifiedIdx - 12) * rowHeight + 7);

    // 从 Split 滚动至 Hunk 1 的 tail_40 再映射回 Unified
    const targetAlignedTailIdx = aligned.findIndex(
      (r) =>
        r.kind === 'pair' &&
        isCodeCell(r.left) &&
        r.left.line.content === 'export const tail_40 = 40;',
    );
    expect(targetAlignedTailIdx).toBeGreaterThan(80);
    const splitScrollTop = targetAlignedTailIdx * rowHeight + 5;
    const fromSplitAnchor = captureAlignedScrollAnchor(aligned, splitScrollTop, rowHeight);
    const restoredUnifiedTop = resolveUnifiedScrollTopForAnchor(unified, fromSplitAnchor, rowHeight);
    const expectedUnifiedTailIdx = unified.findIndex(
      (r) => r.kind === 'code_line' && r.line.content === 'export const tail_40 = 40;',
    );
    expect(restoredUnifiedTop).toBe(expectedUnifiedTailIdx * rowHeight + 5);
  });

  it('端到端挂载 DiffViewer：不传 splitSlot 时默认加载 SplitDiff，Unified ↔ Split 来回切换精确保留滚动位置', async () => {
    const diff = makeLargeAsymmetricDiff();
    const unified = buildUnifiedDiffRows(diff);
    const aligned = buildAlignedDiffRows(unified);
    const rowHeight = 22;

    const targetUnifiedIdx = unified.findIndex(
      (r) => r.kind === 'code_line' && r.line.content === 'const middle_ctx_30 = 30;',
    );
    const expectedAlignedIdx = aligned.findIndex(
      (r) =>
        r.kind === 'pair' &&
        isCodeCell(r.left) &&
        r.left.line.content === 'const middle_ctx_30 = 30;',
    );
    expect(targetUnifiedIdx - expectedAlignedIdx).toBe(12);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientDiffViewer = await compileDiffViewerWithDynamicSplitLoader(host.renderer, {
        splitLoadMode: 'resolve_real',
      });

      mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          diff,
          viewportHeight: 220,
          rowHeight,
          overscan: 2,
        },
      });
      await flushMicrotasks(8);
      flushSync();

      // 1. Unified 视图滚动到 middle_ctx_30
      const unifiedViewport = host.findByTestId(root, 'unified-diff-viewport')!;
      expect(unifiedViewport).not.toBeNull();
      unifiedViewport.scrollTop = targetUnifiedIdx * rowHeight;
      host.dispatchEvent(unifiedViewport, 'scroll');
      flushSync();

      // 2. 点击工具栏 Split 按钮：自动加载内置 SplitDiff 并保留同一逻辑行位置
      host.dispatchEvent(host.findByTestId(root, 'diff-view-split')!, 'click');
      await flushMicrotasks(12);
      flushSync();

      expect(host.findByTestId(root, 'diff-default-split')).not.toBeNull();
      expect(host.findByTestId(root, 'diff-fallback-split')).toBeNull();
      const splitViewport = host.findByTestId(root, 'split-diff-viewport')!;
      expect(splitViewport).not.toBeNull();
      expect(Number(splitViewport.getAttribute('data-scroll-top'))).toBe(
        expectedAlignedIdx * rowHeight,
      );
      expect(host.getTextContent(splitViewport)).toContain('const middle_ctx_30 = 30;');

      // 3. 不滚动立即切回 Unified：精确回到原 Unified 滚动位置
      host.dispatchEvent(host.findByTestId(root, 'diff-view-unified')!, 'click');
      await flushMicrotasks(8);
      flushSync();

      const unifiedAfterBack = host.findByTestId(root, 'unified-diff-viewport')!;
      expect(Number(unifiedAfterBack.getAttribute('data-scroll-top'))).toBe(
        targetUnifiedIdx * rowHeight,
      );
      expect(host.getTextContent(unifiedAfterBack)).toContain('const middle_ctx_30 = 30;');

      // 4. 再切到 Split 并在 Split 中滚至 Hunk 1 的 tail_50，切回 Unified 精确同步到 tail_50
      host.dispatchEvent(host.findByTestId(root, 'diff-view-split')!, 'click');
      await flushMicrotasks(8);
      flushSync();

      const targetAlignedTailIdx = aligned.findIndex(
        (r) =>
          r.kind === 'pair' &&
          isCodeCell(r.left) &&
          r.left.line.content === 'export const tail_50 = 50;',
      );
      const expectedUnifiedTailIdx = unified.findIndex(
        (r) => r.kind === 'code_line' && r.line.content === 'export const tail_50 = 50;',
      );
      const splitViewport2 = host.findByTestId(root, 'split-diff-viewport')!;
      splitViewport2.scrollTop = targetAlignedTailIdx * rowHeight;
      host.dispatchEvent(splitViewport2, 'scroll');
      flushSync();

      host.dispatchEvent(host.findByTestId(root, 'diff-view-unified')!, 'click');
      await flushMicrotasks(8);
      flushSync();

      const unifiedAtTail = host.findByTestId(root, 'unified-diff-viewport')!;
      expect(Number(unifiedAtTail.getAttribute('data-scroll-top'))).toBe(
        expectedUnifiedTailIdx * rowHeight,
      );
      expect(host.getTextContent(unifiedAtTail)).toContain('export const tail_50 = 50;');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('动态加载失败时保留 diff-fallback-split 回退卡片，且外部注入 splitSlot 优先级高于默认 SplitDiff', async () => {
    const diff = makeTextDiff();
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      // 1. 动态加载失败：优雅保留 diff-fallback-split 及切回 Unified 按钮
      const ClientDiffViewerFallback = await compileDiffViewerWithDynamicSplitLoader(
        host.renderer,
        { splitLoadMode: 'reject_load' },
      );
      mounted = mount(ClientDiffViewerFallback, {
        target: root,
        renderer: host.renderer,
        props: {
          diff,
          initialViewMode: 'split',
        },
      });
      await flushMicrotasks(12);
      flushSync();

      expect(host.findByTestId(root, 'diff-fallback-split')).not.toBeNull();
      expect(host.findByTestId(root, 'diff-fallback-switch-unified')).not.toBeNull();

      // 点击回退卡按钮可安全切回 Unified
      host.dispatchEvent(host.findByTestId(root, 'diff-fallback-switch-unified')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'unified-diff-root')).not.toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }

    // 2. 外部注入 splitSlot 时始终优先渲染 diff-slot-split（压过默认 SplitDiff 实现）
    const hostPriority = createInMemorySvelteRenderer();
    const restorePriorityGlobals = hostPriority.installDomGlobals();
    const priorityRoot = hostPriority.createHostRoot();
    let mountedPriority: Record<string, unknown> | null = null;
    try {
      const ClientDiffViewerReal = await compileDiffViewerWithDynamicSplitLoader(
        hostPriority.renderer,
        { splitLoadMode: 'resolve_real' },
      );
      const customSlotContexts: DiffViewerSplitSlotContext[] = [];
      const customSplitSlot = Object.assign(
        (anchor: InMemoryElement, getCtx: () => DiffViewerSplitSlotContext) => {
          const ctx = getCtx();
          customSlotContexts.push(ctx);
          const marker = hostPriority.renderer.createElement('div');
          hostPriority.renderer.setAttribute(marker, 'data-testid', 'custom-split-slot-marker');
          const textNode = hostPriority.renderer.createText(
            `CUSTOM_SPLIT:${ctx.diff.repoPath}`,
          );
          hostPriority.renderer.insert(marker, textNode, null);
          const parent = hostPriority.renderer.getParent(anchor);
          if (parent !== null && (parent.kind === 'element' || parent.kind === 'fragment')) {
            hostPriority.renderer.insert(parent, marker, anchor);
          }
        },
        { __renderer: hostPriority.renderer },
      );
      mountedPriority = mount(ClientDiffViewerReal, {
        target: priorityRoot,
        renderer: hostPriority.renderer,
        props: {
          diff: makeTextDiff({ repoPath: 'src/priority-slot.ts' }),
          initialViewMode: 'split',
          viewportHeight: 360,
          splitSlot: customSplitSlot,
        },
      });
      await flushMicrotasks(12);
      flushSync();

      expect(hostPriority.findByTestId(priorityRoot, 'diff-slot-split')).not.toBeNull();
      expect(hostPriority.findByTestId(priorityRoot, 'diff-default-split')).toBeNull();
      expect(hostPriority.findByTestId(priorityRoot, 'diff-fallback-split')).toBeNull();
      expect(hostPriority.getTextContent(priorityRoot)).toContain('CUSTOM_SPLIT:src/priority-slot.ts');
      expect(customSlotContexts.length).toBeGreaterThanOrEqual(1);
      expect(customSlotContexts[0].viewportHeight).toBe(360);
    } finally {
      if (mountedPriority !== null) {
        await unmount(mountedPriority);
      }
      restorePriorityGlobals();
    }

    // 3. Commit 详情基准下的 SplitDiff 列头语义（旧版本 Parent / 新版本 Commit）
    const commitDiff = makeTextDiff({
      repoPath: 'src/commit-file.ts',
      displayPath: 'src/commit-file.ts',
      basis: 'Commit',
      commitOid: 'a'.repeat(40),
      parentOid: 'b'.repeat(40),
    });
    const commitSplitHtml = render(SplitDiff, {
      props: { diff: commitDiff },
    }).body;
    expect(commitSplitHtml).toContain('旧版本 · Parent');
    expect(commitSplitHtml).toContain('新版本 · Commit');
    expect(commitSplitHtml).toContain('const oldVal = 1;');
    expect(commitSplitHtml).toContain('const newVal = 2;');
  });
});

describe('12A.3 半选文件在 Staged / Unstaged 双基准下的 Split 对齐展示', () => {
  it('同一半选文件在 Unstaged 与 Staged 两种基准下各自按当前基准精确对齐，空侧无操作能力且切基准清空旧滚位', async () => {
    const partialFileStatus: FileStatusEntry = {
      repoPath: 'src/partial.ts',
      displayPath: 'src/partial.ts',
      oldPath: null,
      indexStatus: 'Modified',
      worktreeStatus: 'Modified',
      isConflicted: false,
    };

    const requests: DiffRequest[] = [];
    const controller = createDiffViewerController({
      shikiClient: createShikiHighlightClient({
        inlineEngine: createShikiHighlightEngine(),
      }),
      initialViewMode: 'split',
      fetcher: async (req) => {
        requests.push(req);
        if (req.basis === 'Unstaged') {
          return makeTextDiff({
            repoId: req.repoId,
            repoPath: req.repoPath,
            displayPath: req.repoPath,
            basis: 'Unstaged',
            ignoreWhitespace: req.ignoreWhitespace,
            stateVersion: req.stateVersion,
            indexVersion: req.indexVersion,
            requestId: req.requestId,
            sourceFingerprint: 'sha256:partial-unstaged',
            lines: [
              makeLine('Context', 'const stagedLine = "index";', 1, 1, 'hunk-0'),
              // Unstaged：纯删除 2 行（右侧补 2 个空占位行）
              makeLine('Deletion', 'const removedInWt1 = 1;', 2, null, 'hunk-0'),
              makeLine('Deletion', 'const removedInWt2 = 2;', 3, null, 'hunk-0'),
              makeLine('Context', 'const tail = 0;', 4, 2, 'hunk-0'),
            ],
          });
        }
        return makeTextDiff({
          repoId: req.repoId,
          repoPath: req.repoPath,
          displayPath: req.repoPath,
          basis: 'Staged',
          ignoreWhitespace: req.ignoreWhitespace,
          stateVersion: req.stateVersion,
          indexVersion: req.indexVersion,
          requestId: req.requestId,
          sourceFingerprint: 'sha256:partial-staged',
          lines: [
            makeLine('Context', 'const headBase = 0;', 1, 1, 'hunk-0'),
            // Staged：1 删 3 增（第 1 行配对，后 2 行左侧补 2 个空占位行）
            makeLine('Deletion', 'const stagedLine = "head";', 2, null, 'hunk-0'),
            makeLine('Addition', 'const stagedLine = "index";', null, 2, 'hunk-0'),
            makeLine('Addition', 'const stagedExtra1 = 1;', null, 3, 'hunk-0'),
            makeLine('Addition', 'const stagedExtra2 = 2;', null, 4, 'hunk-0'),
          ],
        });
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientDiffViewer = await compileDiffViewerWithDynamicSplitLoader(host.renderer, {
        splitLoadMode: 'resolve_real',
      });

      mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          target: {
            repoId: 'repo-partial',
            repoPath: 'src/partial.ts',
            displayPath: 'src/partial.ts',
            stateVersion: 3,
            indexVersion: 2,
          },
          fileStatus: partialFileStatus,
          viewportHeight: 300,
          rowHeight: 22,
        },
      });
      await flushMicrotasks(16);
      flushSync();

      // 1. Unstaged 基准（Worktree vs Index）
      expect(host.findByTestId(root, 'diff-dual-basis-badge')).not.toBeNull();
      const splitRootUnstaged = host.findByTestId(root, 'split-diff-root')!;
      expect(splitRootUnstaged.getAttribute('data-basis')).toBe('Unstaged');
      expect(host.getTextContent(host.findByTestId(root, 'split-column-header-left')!)).toContain(
        'Index',
      );
      expect(host.getTextContent(host.findByTestId(root, 'split-column-header-right')!)).toContain(
        'Working Tree',
      );
      expect(host.getTextContent(splitRootUnstaged)).toContain('removedInWt1');
      expect(host.getTextContent(splitRootUnstaged)).not.toContain('stagedExtra1');

      const unstagedPlaceholders = collectElementsByTestId(root, 'split-cell-placeholder');
      expect(unstagedPlaceholders).toHaveLength(2);
      expect(unstagedPlaceholders.every((p) => p.getAttribute('data-side') === 'right')).toBe(true);
      expect(unstagedPlaceholders.every((p) => p.getAttribute('data-interactive') === 'false')).toBe(
        true,
      );

      // 2. 切换至 Staged 基准（Index vs HEAD）
      host.dispatchEvent(host.findByTestId(root, 'diff-basis-staged')!, 'click');
      await flushMicrotasks(16);
      flushSync();

      const splitRootStaged = host.findByTestId(root, 'split-diff-root')!;
      expect(splitRootStaged.getAttribute('data-basis')).toBe('Staged');
      expect(host.getTextContent(host.findByTestId(root, 'split-column-header-left')!)).toContain(
        'HEAD',
      );
      expect(host.getTextContent(host.findByTestId(root, 'split-column-header-right')!)).toContain(
        'Index',
      );
      expect(host.getTextContent(splitRootStaged)).toContain('stagedExtra1');
      expect(host.getTextContent(splitRootStaged)).toContain('stagedExtra2');
      expect(host.getTextContent(splitRootStaged)).not.toContain('removedInWt1');

      const stagedPlaceholders = collectElementsByTestId(root, 'split-cell-placeholder');
      expect(stagedPlaceholders).toHaveLength(2);
      expect(stagedPlaceholders.every((p) => p.getAttribute('data-side') === 'left')).toBe(true);
      expect(stagedPlaceholders.every((p) => p.getAttribute('data-interactive') === 'false')).toBe(
        true,
      );

      // 3. 开启 Ignore Whitespace：Split 视图正确展示忽略空白只读提示横幅
      host.dispatchEvent(host.findByTestId(root, 'diff-ignore-whitespace-toggle')!, 'click');
      await flushMicrotasks(16);
      flushSync();
      expect(host.findByTestId(root, 'split-diff-ignore-whitespace-banner')).not.toBeNull();
      expect(requests.some((r) => r.basis === 'Staged' && r.ignoreWhitespace === true)).toBe(true);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      controller.dispose();
      restoreGlobals();
    }
  });
});

describe('12A.3 动作白名单与生产源码红线自检', () => {
  it('APP_SHELL_DELIVERED_ACTION_IDS 已纳入 view.diff_split 并使 Toolbar 能力评估将其识别为已实现', () => {
    expect(APP_SHELL_DELIVERED_ACTION_IDS.has('view.diff_split')).toBe(true);

    const evalRes = evaluateToolbarActionEnablement(
      'view.diff_split',
      {
        focusScope: 'diff_viewer',
        isTextInputFocused: false,
        hasRepo: true,
        hasSelection: false,
        hasStagedChanges: false,
        hasUnstagedChanges: false,
        hasActiveOperation: false,
        hasUpstream: false,
        isBusy: false,
      },
      {
        deliveredWaves: APP_SHELL_DELIVERED_WAVES,
        deliveredActionIds: APP_SHELL_DELIVERED_ACTION_IDS,
        hasHandler: true,
      },
    );
    expect(evalRes.implemented).toBe(true);
    expect(evalRes.enabled).toBe(true);
    expect(evalRes.reason).toBeNull();
  });

  it('SplitDiff.svelte 与 alignedRows.ts 严格遵循 lint 与样式 Token 红线（零硬编码 px/em/#hex 与禁用断言）', () => {
    const targets = [
      'src/components/diff-viewer/alignedRows.ts',
      'src/components/diff-viewer/unifiedDiffFormat.ts',
      'src/components/diff-viewer/splitHorizontalMetrics.ts',
      'src/components/diff-viewer/splitSelection.ts',
      'src/components/diff-viewer/SplitDiff.svelte',
    ];

    for (const relPath of targets) {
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
      }
    }
  });
});

describe('12A.3 第 2 轮 P1 定点回归：P1-01 长行行尾可达、P1-02 夹紧锚点保护、P1-03 续片对齐、P1-04 跨屏选区', () => {
  it('P1-01：中文/全角、Tab 缩进与 ASCII 长行按等宽显示列宽与代码可视宽计算横向范围，滚到最右端行尾完整可见', async () => {
    const chineseLongLine = `const 提示文案 = "${'汉'.repeat(60)}，全角ＡＢＣ"; // END_CN_TAIL`;
    const tabLongLine = `${'\t'.repeat(12)}const tabPayload = "aligned"; // END_TAB_TAIL`;
    const asciiLongLine = `const asciiPayload = "${'A'.repeat(180)}"; // END_ASCII_TAIL`;

    // 中文与 Tab 行的实际等宽显示列宽必须严格大于其 UTF-16 字符数
    const cnCols = measureMonospaceDisplayColumns(chineseLongLine);
    const tabCols = measureMonospaceDisplayColumns(tabLongLine);
    const asciiCols = measureMonospaceDisplayColumns(asciiLongLine);
    expect(cnCols).toBeGreaterThan(chineseLongLine.length + 50);
    expect(tabCols).toBe(12 * 8 + (tabLongLine.length - 12));
    expect(asciiCols).toBe(asciiLongLine.length);

    // 模拟真实桌面布局：半栏宽 300px、等宽字体 1ch=7.2px、经典 16px 垂直滚动条、行号 5ch+前缀 2ch+padding
    const cases = [
      { label: '中文/全角长行', content: chineseLongLine, fullWidthCharPx: 14.4 },
      { label: 'Tab 缩进长行', content: tabLongLine, fullWidthCharPx: 14.4 },
      { label: 'ASCII 长行', content: asciiLongLine, fullWidthCharPx: 14.4 },
    ];

    for (const item of cases) {
      const reach = evaluateSplitHorizontalReachability({
        content: item.content,
        paneWidthPx: 300,
        monoChWidthPx: 7.2,
        fullWidthCharPx: item.fullWidthCharPx,
        verticalScrollbarWidthPx: 16,
      });
      // 真实断言行尾可达性：拖至最右端后，行尾右边界必须完整落入代码可视区域内
      expect(reach.maxScrollLeftPx, item.label).toBeGreaterThan(0);
      expect(reach.tailRightEdgeAtMaxScrollPx, item.label).toBeLessThanOrEqual(
        reach.codeViewportWidthPx,
      );
      expect(reach.tailVisible, item.label).toBe(true);

      // 反向证明旧实现（content.length + 4ch，不含 gutter 与宽字符/Tab）在此布局下会裁切行尾
      const legacyTrackPx = Math.max(300, (item.content.length + 4) * 7.2);
      const legacyMaxScroll = Math.max(0, legacyTrackPx - 300);
      expect(reach.actualCodeContentWidthPx - legacyMaxScroll, `${item.label} 旧方案会越界`).toBeGreaterThan(
        reach.codeViewportWidthPx,
      );
    }

    // 核实 SplitDiff 样式将横向轨道与代码区统一到 --font-mono + --font-size-sm，并显式声明 tab-size: 8
    const splitSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/diff-viewer/SplitDiff.svelte'),
      'utf8',
    );
    expect(splitSource).toMatch(/\.split-hscroll-bar\s*\{[^}]*font-family:\s*var\(--font-mono\)/s);
    expect(splitSource).toMatch(/\.split-hscroll-bar\s*\{[^}]*font-size:\s*var\(--font-size-sm\)/s);
    expect(splitSource).toMatch(/\.split-line-code\s*\{[^}]*tab-size:\s*8/s);

    // 挂载 SplitDiff，验证中文/Tab 长行渲染轨道宽度表达式与 DOM 实测溢出兜底生效
    const diff = makeTextDiff({
      lines: [
        makeLine('Deletion', chineseLongLine, 1, null, 'hunk-0'),
        makeLine('Addition', tabLongLine, null, 1, 'hunk-0'),
        makeLine('Context', asciiLongLine, 2, 2, 'hunk-0'),
      ],
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSplitDiff = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/diff-viewer/SplitDiff.svelte',
        host.renderer,
      );
      mounted = mount(ClientSplitDiff, {
        target: root,
        renderer: host.renderer,
        props: {
          diff,
          viewportHeight: 240,
          rowHeight: 22,
        },
      });
      flushSync();

      const splitRoot = host.findByTestId(root, 'split-diff-root')!;
      expect(splitRoot.getAttribute('data-has-long-line')).toBe('true');
      expect(Number(splitRoot.getAttribute('data-max-left-display-cols'))).toBe(
        Math.max(cnCols, asciiCols),
      );
      expect(Number(splitRoot.getAttribute('data-max-right-display-cols'))).toBe(
        Math.max(tabCols, asciiCols),
      );

      const leftTrack = host.findByTestId(root, 'split-diff-hscroll-left')!.children[0];
      const rightTrack = host.findByTestId(root, 'split-diff-hscroll-right')!.children[0];
      expect(leftTrack?.kind).toBe('element');
      expect(rightTrack?.kind).toBe('element');
      if (leftTrack?.kind === 'element' && rightTrack?.kind === 'element') {
        expect(leftTrack.getAttribute('style')).toBe(
          buildSplitTrackWidthCss(Math.max(cnCols, asciiCols)),
        );
        expect(rightTrack.getAttribute('style')).toBe(
          buildSplitTrackWidthCss(Math.max(tabCols, asciiCols)),
        );
      }

      // 模拟宽字形在真实 DOM 中发生更宽溢出（如单汉字 18px）：由组件内部实测同步抬升轨道下界
      const wideFontProbe = evaluateSplitHorizontalReachability({
        content: chineseLongLine,
        paneWidthPx: 280,
        monoChWidthPx: 7.2,
        fullWidthCharPx: 18,
        verticalScrollbarWidthPx: 16,
      });
      const leftHScroll = host.findByTestId(root, 'split-diff-hscroll-left')!;
      leftHScroll.clientWidth = 280;
      const firstLeftCell = collectElementsByTestId(root, 'split-cell-code').find(
        (el) => el.getAttribute('data-side') === 'left',
      )!;
      const leftCodeViewport = firstLeftCell.querySelector('.split-code-viewport')!;
      const leftCodeEl = firstLeftCell.querySelector('.split-line-code')!;
      leftCodeViewport.clientWidth = Math.floor(wideFontProbe.codeViewportWidthPx);
      leftCodeEl.scrollWidth = Math.ceil(wideFontProbe.actualCodeContentWidthPx);

      // 触发横向滚动驱动 SplitDiff 内部实测 DOM 溢出宽度并更新轨道 CSS
      leftHScroll.scrollLeft = 400;
      host.dispatchEvent(leftHScroll, 'scroll');
      flushSync();

      expect(leftTrack?.kind).toBe('element');
      const updatedTrackStyle =
        leftTrack?.kind === 'element' ? (leftTrack.getAttribute('style') ?? '') : '';
      const measuredPxMatch = /,\s*(\d+)px\);$/.exec(updatedTrackStyle);
      expect(measuredPxMatch).not.toBeNull();
      const measuredMinTrackPx = Number(measuredPxMatch?.[1] ?? '0');

      const measuredReach = evaluateSplitHorizontalReachability({
        content: chineseLongLine,
        paneWidthPx: 280,
        monoChWidthPx: 7.2,
        fullWidthCharPx: 18,
        verticalScrollbarWidthPx: 16,
        measuredMinTrackWidthPx: measuredMinTrackPx,
      });
      expect(measuredReach.maxScrollLeftPx).toBeGreaterThanOrEqual(
        wideFontProbe.actualCodeContentWidthPx - wideFontProbe.codeViewportWidthPx,
      );
      expect(measuredReach.tailVisible).toBe(true);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P1-02：程序化滚动被浏览器夹紧后不覆盖原始逻辑锚点，切回 Unified 精确回到 2200px（零偏移）', async () => {
    // 1. 纯逻辑守卫边界核验：写入被夹紧 -> 同步与异步回声过滤 -> 真实用户滚动放行
    const guard = createProgrammaticScrollGuard();
    let clampedValue = 0;
    const clampedHost = {
      get scrollTop(): number {
        return clampedValue;
      },
      set scrollTop(val: number) {
        clampedValue = Math.max(0, Math.min(1782, val));
      },
    };
    const res = applyProgrammaticScrollTop(guard, clampedHost, 2200);
    expect(res.changed).toBe(true);
    expect(res.acceptedTop).toBe(1782);
    expect(consumeProgrammaticScrollEcho(guard, 1782)).toBe(true);
    // 回声消费后，真实用户滚到 1700 不被误吞
    expect(consumeProgrammaticScrollEcho(guard, 1700)).toBe(false);

    // 2. 完整复现报告夹紧场景：同一 Hunk 删除 100 行、新增 100 行
    //    Unified = 201 行（总高 4422px，视口 440px，最大滚位 3982px）
    //    Split   = 101 行（总高 2222px，视口 440px，最大滚位 1782px）
    const lines: DiffLine[] = [];
    for (let i = 1; i <= 100; i += 1) {
      lines.push(makeLine('Deletion', `const old_item_${i} = ${i};`, i, null, 'hunk-0'));
    }
    for (let i = 1; i <= 100; i += 1) {
      lines.push(makeLine('Addition', `const new_item_${i} = ${i * 2};`, null, i, 'hunk-0'));
    }
    const clampDiff = makeTextDiff({
      repoPath: 'src/clamp-repro.ts',
      displayPath: 'src/clamp-repro.ts',
      sourceFingerprint: 'sha256:clamp-repro',
      lines,
    });

    const unifiedRows = buildUnifiedDiffRows(clampDiff);
    const alignedRows = buildAlignedDiffRows(unifiedRows);
    expect(unifiedRows).toHaveLength(201);
    expect(alignedRows).toHaveLength(101);

    const rowHeight = 22;
    const viewportHeight = 440;

    // 包装内存宿主，对滚动容器真实模拟浏览器按 [0, totalHeight - viewportHeight] 夹紧 scrollTop 的行为
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const pendingScrollEchoes: InMemoryElement[] = [];

    const parseHeightPx = (styleStr: string | null): number | null => {
      if (!styleStr) {
        return null;
      }
      const match = /height:\s*(\d+(?:\.\d+)?)px/i.exec(styleStr);
      return match ? Number(match[1]) : null;
    };

    const installBrowserClampOnElement = (el: InMemoryElement): void => {
      let rawScrollTop = 0;
      Object.defineProperty(el, 'scrollTop', {
        configurable: true,
        enumerable: true,
        get(): number {
          return rawScrollTop;
        },
        set(next: number): void {
          const vpHeight = parseHeightPx(el.getAttribute('style')) ?? el.clientHeight;
          const firstChild = el.children.find((c) => c.kind === 'element');
          const canvasHeight =
            firstChild && firstChild.kind === 'element'
              ? (parseHeightPx(firstChild.getAttribute('style')) ?? el.scrollHeight)
              : el.scrollHeight;
          const maxScrollTop = Math.max(0, canvasHeight - vpHeight);
          const clamped = Number.isFinite(next)
            ? Math.min(Math.max(0, next), maxScrollTop)
            : 0;
          const prev = rawScrollTop;
          rawScrollTop = clamped;
          if (Math.abs(clamped - prev) >= 0.5) {
            pendingScrollEchoes.push(el);
          }
        },
      });
    };

    const origCreateElement = host.renderer.createElement.bind(host.renderer);
    const origSetAttribute = host.renderer.setAttribute.bind(host.renderer);
    const wrappedRenderer: typeof host.renderer = {
      ...host.renderer,
      createElement(name: string) {
        return origCreateElement(name);
      },
      setAttribute(element, key, value) {
        origSetAttribute(element, key, value);
        if (
          key === 'data-testid' &&
          (value === 'unified-diff-viewport' || value === 'split-diff-viewport')
        ) {
          installBrowserClampOnElement(element);
        }
      },
    };

    const flushNativeScrollEchoes = (): void => {
      while (pendingScrollEchoes.length > 0) {
        const el = pendingScrollEchoes.shift()!;
        if (el.listeners.has('scroll')) {
          host.dispatchEvent(el, 'scroll');
        }
      }
    };

    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientDiffViewer = await compileDiffViewerWithDynamicSplitLoader(wrappedRenderer, {
        splitLoadMode: 'resolve_real',
      });
      mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: wrappedRenderer,
        props: {
          diff: clampDiff,
          viewportHeight,
          rowHeight,
          overscan: 2,
        },
      });
      await flushMicrotasks(8);
      flushSync();
      pendingScrollEchoes.length = 0;

      // 步骤 1：在 Unified 主动滚动到 2200px（第 100 行，old_item_100）
      const unifiedViewport = host.findByTestId(root, 'unified-diff-viewport')!;
      unifiedViewport.scrollTop = 2200;
      expect(unifiedViewport.scrollTop).toBe(2200);
      flushNativeScrollEchoes();
      flushSync();

      // 步骤 2：切到 Split，Split 请求 2200px 但被浏览器真实夹紧到 1782px 并派发原生 scroll 回声
      host.dispatchEvent(host.findByTestId(root, 'diff-view-split')!, 'click');
      await flushMicrotasks(12);
      flushSync();

      const splitViewport = host.findByTestId(root, 'split-diff-viewport')!;
      expect(splitViewport.scrollTop).toBe(1782);
      // 派发浏览器夹紧后产生的异步 scroll 回声
      flushNativeScrollEchoes();
      flushSync();
      expect(splitViewport.scrollTop).toBe(1782);

      // 步骤 3：用户未在 Split 主动滚动，切回 Unified -> 必须精准回到原始 2200px（不得偏移为 1782px！）
      host.dispatchEvent(host.findByTestId(root, 'diff-view-unified')!, 'click');
      await flushMicrotasks(8);
      flushSync();

      const unifiedRestored = host.findByTestId(root, 'unified-diff-viewport')!;
      expect(unifiedRestored.scrollTop).toBe(2200);
      expect(Number(unifiedRestored.getAttribute('data-scroll-top'))).toBe(2200);
      flushNativeScrollEchoes();
      flushSync();
      expect(unifiedRestored.scrollTop).toBe(2200);

      // 步骤 4：再次切到 Split（仍夹紧到 1782px），此次用户真实向上滚动到 1100px（第 50 行），应覆盖原始锚点
      host.dispatchEvent(host.findByTestId(root, 'diff-view-split')!, 'click');
      await flushMicrotasks(8);
      flushSync();
      const splitViewport2 = host.findByTestId(root, 'split-diff-viewport')!;
      expect(splitViewport2.scrollTop).toBe(1782);
      flushNativeScrollEchoes();
      flushSync();

      splitViewport2.scrollTop = 1100;
      flushNativeScrollEchoes();
      flushSync();

      host.dispatchEvent(host.findByTestId(root, 'diff-view-unified')!, 'click');
      await flushMicrotasks(8);
      flushSync();
      const unifiedAfterUserScroll = host.findByTestId(root, 'unified-diff-viewport')!;
      expect(unifiedAfterUserScroll.scrollTop).toBe(1100);
      expect(Number(unifiedAfterUserScroll.getAttribute('data-scroll-top'))).toBe(1100);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P1-03：超过 128 KiB 单行续片在旧侧、新侧、双侧与跨分片边界下均不导致后续修改行错配，且保留原 lineKey 与高亮/锚点映射', () => {
    // 1. 旧侧超长单行（2 续片）+ 旧第 2 行 vs 新第 1/2 行普通文本
    const oldLongDiff = makeTextDiff({
      lines: [
        makeLine('Deletion', `OLD_L1_SEG0_${'x'.repeat(32)}`, 1, null, 'hunk-0'),
        makeLine('Deletion', 'OLD_L1_SEG1_TAIL', 1, null, 'hunk-0'),
        makeLine('Deletion', 'OLD_L2_NORMAL', 2, null, 'hunk-0'),
        makeLine('Addition', 'NEW_L1_NORMAL', null, 1, 'hunk-0'),
        makeLine('Addition', 'NEW_L2_NORMAL', null, 2, 'hunk-0'),
      ],
    });
    const oldLongUnified = buildUnifiedDiffRows(oldLongDiff);
    const oldLongAligned = buildAlignedDiffRows(oldLongUnified);
    const oldLongPairs = oldLongAligned.filter((r): r is AlignedSplitPairRow => r.kind === 'pair');

    expect(oldLongPairs).toHaveLength(3);
    // 第 1 对：旧 L1 首片 vs 新 L1
    expect(oldLongPairs[0].pairKind).toBe('modified');
    expect(isCodeCell(oldLongPairs[0].left) && !oldLongPairs[0].left.isContinuation).toBe(true);
    expect(isCodeCell(oldLongPairs[0].right) && oldLongPairs[0].right.line.content === 'NEW_L1_NORMAL').toBe(true);
    // 第 2 对：旧 L1 续片 vs 空占位（不把新 L2 误拉上来）
    expect(oldLongPairs[1].pairKind).toBe('deletion');
    expect(isCodeCell(oldLongPairs[1].left)).toBe(true);
    expect(isPlaceholderCell(oldLongPairs[1].right)).toBe(true);
    if (isCodeCell(oldLongPairs[1].left)) {
      expect(oldLongPairs[1].left.isContinuation).toBe(true);
      expect(oldLongPairs[1].left.line.content).toBe('OLD_L1_SEG1_TAIL');
      expect(oldLongPairs[1].left.lineNumber).toBe(1);
      // 保留续片原 lineKey 与 Unified 索引
      const origUnifiedRow = oldLongUnified[oldLongPairs[1].left.unifiedRowIndex];
      expect(origUnifiedRow.kind).toBe('code_line');
      if (origUnifiedRow.kind === 'code_line') {
        expect(oldLongPairs[1].left.lineKey).toBe(origUnifiedRow.lineKey);
      }
      // 验证锚点双向映射可精确定位到该续片行
      const segAnchor = captureUnifiedScrollAnchor(
        oldLongUnified,
        oldLongPairs[1].left.unifiedRowIndex * 22 + 4,
        22,
      );
      expect(resolveAlignedRowIndexForAnchor(oldLongAligned, segAnchor)).toBe(2);
      const backAnchor = captureAlignedScrollAnchor(oldLongAligned, 2 * 22 + 4, 22);
      expect(resolveUnifiedScrollTopForAnchor(oldLongUnified, backAnchor, 22)).toBe(
        oldLongPairs[1].left.unifiedRowIndex * 22 + 4,
      );
    }
    // 第 3 对：旧 L2 与新 L2 精准配对！
    expect(oldLongPairs[2].pairKind).toBe('modified');
    expect(isCodeCell(oldLongPairs[2].left) && oldLongPairs[2].left.line.content === 'OLD_L2_NORMAL').toBe(true);
    expect(isCodeCell(oldLongPairs[2].right) && oldLongPairs[2].right.line.content === 'NEW_L2_NORMAL').toBe(true);

    // 2. 新侧超长单行（2 续片）vs 旧侧 2 行普通文本
    const newLongDiff = makeTextDiff({
      lines: [
        makeLine('Deletion', 'OLD_1', 1, null, 'hunk-0'),
        makeLine('Deletion', 'OLD_2', 2, null, 'hunk-0'),
        makeLine('Addition', 'NEW_1_SEG0', null, 1, 'hunk-0'),
        makeLine('Addition', 'NEW_1_SEG1', null, 1, 'hunk-0'),
        makeLine('Addition', 'NEW_2', null, 2, 'hunk-0'),
      ],
    });
    const newLongPairs = buildAlignedDiffRowsFromDiff(newLongDiff).filter(
      (r): r is AlignedSplitPairRow => r.kind === 'pair',
    );
    expect(newLongPairs).toHaveLength(3);
    expect(newLongPairs[0].pairKind).toBe('modified');
    expect(newLongPairs[1].pairKind).toBe('addition');
    expect(isPlaceholderCell(newLongPairs[1].left)).toBe(true);
    expect(isCodeCell(newLongPairs[1].right) && newLongPairs[1].right.isContinuation).toBe(true);
    expect(newLongPairs[2].pairKind).toBe('modified');
    expect(isCodeCell(newLongPairs[2].left) && newLongPairs[2].left.line.content === 'OLD_2').toBe(true);
    expect(isCodeCell(newLongPairs[2].right) && newLongPairs[2].right.line.content === 'NEW_2').toBe(true);

    // 3. 双侧超长单行（旧 3 片 vs 新 2 片）+ 后续普通修改行 + 超长 Context 续片
    const bothLongDiff = makeTextDiff({
      lines: [
        makeLine('Deletion', 'OLD_1_S0', 1, null, 'hunk-0'),
        makeLine('Deletion', 'OLD_1_S1', 1, null, 'hunk-0'),
        makeLine('Deletion', 'OLD_1_S2', 1, null, 'hunk-0'),
        makeLine('Deletion', 'OLD_2_TAIL', 2, null, 'hunk-0'),
        makeLine('Addition', 'NEW_1_S0', null, 1, 'hunk-0'),
        makeLine('Addition', 'NEW_1_S1', null, 1, 'hunk-0'),
        makeLine('Addition', 'NEW_2_TAIL', null, 2, 'hunk-0'),
        makeLine('Context', 'CTX_3_S0', 3, 3, 'hunk-0'),
        makeLine('Context', 'CTX_3_S1', 3, 3, 'hunk-0'),
      ],
    });
    const bothPairs = buildAlignedDiffRowsFromDiff(bothLongDiff).filter(
      (r): r is AlignedSplitPairRow => r.kind === 'pair',
    );
    expect(bothPairs).toHaveLength(6);
    expect(bothPairs[0].pairKind).toBe('modified');
    expect(bothPairs[1].pairKind).toBe('modified');
    expect(isCodeCell(bothPairs[1].left) && bothPairs[1].left.isContinuation).toBe(true);
    expect(isCodeCell(bothPairs[1].right) && bothPairs[1].right.isContinuation).toBe(true);
    expect(bothPairs[2].pairKind).toBe('deletion');
    expect(isCodeCell(bothPairs[2].left) && bothPairs[2].left.line.content === 'OLD_1_S2').toBe(true);
    expect(isPlaceholderCell(bothPairs[2].right)).toBe(true);
    expect(bothPairs[3].pairKind).toBe('modified');
    expect(isCodeCell(bothPairs[3].left) && bothPairs[3].left.line.content === 'OLD_2_TAIL').toBe(true);
    expect(isCodeCell(bothPairs[3].right) && bothPairs[3].right.line.content === 'NEW_2_TAIL').toBe(true);
    expect(bothPairs[4].pairKind).toBe('context');
    expect(isCodeCell(bothPairs[4].left) && !bothPairs[4].left.isContinuation).toBe(true);
    expect(bothPairs[5].pairKind).toBe('context');
    expect(isCodeCell(bothPairs[5].left) && bothPairs[5].left.isContinuation).toBe(true);

    // 4. 续片跨分片边界（summaryOnly 下 chunk 0 末片与 chunk 1 首片共享同一逻辑行）
    const crossChunkDiff = makeTextDiff({
      summaryOnly: true,
      truncatedReasons: ['MaxLineChars'],
      totalLines: 5,
      totalBytes: 140 * 1024,
      totalChunks: 2,
      lines: [],
      chunks: [
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 0, totalChunks: 2, offsetLines: 0, offsetBytes: 0, lineCount: 1, byteSize: 128 * 1024 },
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 1, totalChunks: 2, offsetLines: 1, offsetBytes: 128 * 1024, lineCount: 4, byteSize: 12 * 1024 },
      ],
    });
    const expandedChunks = new Map<string, readonly DiffLine[]>([
      ['0:0', [makeLine('Deletion', 'CHUNK0_OLD1_SEG0', 1, null, 'hunk-0')]],
      [
        '0:1',
        [
          makeLine('Deletion', 'CHUNK1_OLD1_SEG1', 1, null, 'hunk-0'),
          makeLine('Deletion', 'CHUNK1_OLD2', 2, null, 'hunk-0'),
          makeLine('Addition', 'CHUNK1_NEW1', null, 1, 'hunk-0'),
          makeLine('Addition', 'CHUNK1_NEW2', null, 2, 'hunk-0'),
        ],
      ],
    ]);
    const crossUnified = buildUnifiedDiffRows(crossChunkDiff, { expandedChunks });
    const crossAligned = buildAlignedDiffRows(crossUnified);
    const crossPairs = crossAligned.filter((r): r is AlignedSplitPairRow => r.kind === 'pair');
    expect(crossPairs).toHaveLength(3);
    expect(isCodeCell(crossPairs[0].left) && crossPairs[0].left.chunkIndex === 0).toBe(true);
    expect(isCodeCell(crossPairs[0].right) && crossPairs[0].right.line.content === 'CHUNK1_NEW1').toBe(true);
    expect(isCodeCell(crossPairs[1].left) && crossPairs[1].left.chunkIndex === 1 && crossPairs[1].left.isContinuation).toBe(true);
    expect(isPlaceholderCell(crossPairs[1].right)).toBe(true);
    expect(isCodeCell(crossPairs[2].left) && crossPairs[2].left.line.content === 'CHUNK1_OLD2').toBe(true);
    expect(isCodeCell(crossPairs[2].right) && crossPairs[2].right.line.content === 'CHUNK1_NEW2').toBe(true);
  });

  it('P1-04：独立单列选区不混入另一列代码，跨虚拟窗口卸载起始节点后仍完整保留并正确复制', async () => {
    // 1. 纯模型验证：同列跨占位、跨 Hunk、含超长续片无缝拼接且绝不混入另一列
    const modelDiff = makeTextDiff({
      lines: [
        makeLine('Deletion', 'LEFT_LONG_PART1_', 1, null, 'hunk-0'),
        makeLine('Deletion', 'LEFT_LONG_PART2', 1, null, 'hunk-0'),
        makeLine('Deletion', 'LEFT_ONLY_LINE', 2, null, 'hunk-0'),
        makeLine('Addition', 'RIGHT_ONLY_A', null, 1, 'hunk-0'),
        makeLine('Context', 'SHARED_TAIL', 3, 2, 'hunk-0'),
      ],
    });
    const modelRows = buildAlignedDiffRowsFromDiff(modelDiff);
    const selStart = createSplitSelection(modelRows, 'left', 1, 5)!;
    const selExtended = extendSplitSelection(modelRows, selStart, 4, 6);
    const extractedLeft = extractSelectedSplitText(modelRows, selExtended);
    // 左第 1 行两续片无缝拼接，不含 RIGHT_ONLY_A，精准按起止字符偏移切片
    expect(extractedLeft).toBe('LONG_PART1_LEFT_LONG_PART2\nLEFT_ONLY_LINE\nSHARED');
    expect(extractedLeft).not.toContain('RIGHT_ONLY_A');

    // 2. 真实挂载大 Diff（>160 行，小视口 220px、overscan 2，每次仅渲染约 14 行），端到端测试：
    //    (a) 同列多行拖选（中途滑过右列单元格与空占位）不混入另一列；
    //    (b) 拖选跨虚拟窗口滚动使起始行 DOM 节点完全卸载后，copy 事件与 Cmd+C 均输出完整单列文本。
    const largeLines: DiffLine[] = [];
    for (let i = 1; i <= 160; i += 1) {
      largeLines.push(makeLine('Deletion', `LEFT_CODE_ROW_${String(i).padStart(3, '0')}_END`, i, null, 'hunk-0'));
    }
    for (let i = 1; i <= 160; i += 1) {
      largeLines.push(makeLine('Addition', `RIGHT_CODE_ROW_${String(i).padStart(3, '0')}_END`, null, i, 'hunk-0'));
    }
    const crossScreenDiff = makeTextDiff({
      repoPath: 'src/cross-screen-selection.ts',
      displayPath: 'src/cross-screen-selection.ts',
      sourceFingerprint: 'sha256:cross-screen-sel',
      lines: largeLines,
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const clipboardWrittenViaApi: string[] = [];
    Object.defineProperty(globalThis.navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          clipboardWrittenViaApi.push(text);
        },
      },
    });
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientSplitDiff = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/diff-viewer/SplitDiff.svelte',
        host.renderer,
      );
      mounted = mount(ClientSplitDiff, {
        target: root,
        renderer: host.renderer,
        props: {
          diff: crossScreenDiff,
          viewportHeight: 220,
          rowHeight: 22,
          overscan: 2,
        },
      });
      flushSync();

      const splitRoot = host.findByTestId(root, 'split-diff-root')!;
      const splitViewport = host.findByTestId(root, 'split-diff-viewport')!;

      const findCell = (alignedIndex: number, side: 'left' | 'right'): InMemoryElement | undefined =>
        collectElementsByTestId(root, 'split-cell-code').find(
          (el) =>
            el.getAttribute('data-aligned-index') === String(alignedIndex) &&
            el.getAttribute('data-side') === side,
        );

      // (a) 同列多行选择：从左列第 1 行偏移 0 起选 -> 拖动经过右列第 2 行 -> 到左列第 3 行结尾
      const leftRow1 = findCell(1, 'left')!;
      const rightRow2 = findCell(2, 'right')!;
      const leftRow3 = findCell(3, 'left')!;
      expect(leftRow1).toBeDefined();
      expect(rightRow2).toBeDefined();
      expect(leftRow3).toBeDefined();

      // clientX = 8 对应代码区左 padding 处（偏移 0）
      host.dispatchEvent(leftRow1, 'pointerdown', { button: 0, clientX: 8, clientY: 30, detail: 1 });
      // 模拟指针横跨进入右列单元格：选区必须继续锁定在 left 列，不混入任何 RIGHT_CODE_ROW
      host.dispatchEvent(rightRow2, 'pointermove', { clientX: 500, clientY: 52 });
      // 回到左列第 3 行末尾（大 clientX 夹紧到行尾）
      host.dispatchEvent(leftRow3, 'pointermove', { clientX: 900, clientY: 74 });
      host.dispatchWindowEvent('pointerup', { type: 'pointerup' });
      flushSync();

      expect(splitRoot.getAttribute('data-selection-side')).toBe('left');
      expect(splitRoot.getAttribute('data-selection-active')).toBe('true');

      let copiedSmall = '';
      let copyDefaultPrevented = false;
      host.dispatchEvent(splitRoot, 'copy', {
        clipboardData: {
          setData: (type: string, data: string) => {
            if (type === 'text/plain') {
              copiedSmall = data;
            }
          },
        },
        preventDefault: () => {
          copyDefaultPrevented = true;
        },
      });
      expect(copyDefaultPrevented).toBe(true);
      expect(copiedSmall).toBe(
        [
          'LEFT_CODE_ROW_001_END',
          'LEFT_CODE_ROW_002_END',
          'LEFT_CODE_ROW_003_END',
        ].join('\n'),
      );
      expect(copiedSmall).not.toContain('RIGHT_CODE_ROW_');

      // (b) 跨虚拟窗口拖选：从左列第 2 行字符偏移 5（clientX = 8 + 5 * 7.2 = 44）开始拖选
      const leftRow2 = findCell(2, 'left')!;
      expect(leftRow2).toBeDefined();
      host.dispatchEvent(leftRow2, 'pointerdown', { button: 0, clientX: 44, clientY: 52, detail: 1 });
      flushSync();

      // 向下滚动 100 行（scrollTop = 2200px），使起始行第 2 行彻底滚出虚拟窗口并被卸载出 DOM
      splitViewport.scrollTop = 2200;
      host.dispatchEvent(splitViewport, 'scroll');
      flushSync();

      // 关键断言：第 2 行 DOM 节点已确实被虚拟窗口卸载！
      expect(findCell(2, 'left')).toBeUndefined();
      // 但独立选区模型完整保留了起始行 2 及起始偏移 5
      expect(splitRoot.getAttribute('data-selection-anchor-row')).toBe('2');
      expect(splitRoot.getAttribute('data-selection-anchor-offset')).toBe('5');

      // 在新渲染出的第 105 行左列以偏移 14（clientX = 8 + 14 * 7.2 = 108.8）落点并结束拖选
      const leftRow105 = findCell(105, 'left')!;
      expect(leftRow105).toBeDefined();
      host.dispatchEvent(leftRow105, 'pointermove', { clientX: 108.8, clientY: 110 });
      host.dispatchWindowEvent('pointerup', { type: 'pointerup' });
      flushSync();

      expect(splitRoot.getAttribute('data-selection-focus-row')).toBe('105');
      expect(splitRoot.getAttribute('data-selection-focus-offset')).toBe('14');

      // 验证预期完整跨屏复制内容（第 2 行从偏移 5 起，中间第 3..104 行全部保留，第 105 行截到偏移 14）
      const expectedCrossScreenLines: string[] = [
        'LEFT_CODE_ROW_002_END'.slice(5),
      ];
      for (let i = 3; i <= 104; i += 1) {
        expectedCrossScreenLines.push(`LEFT_CODE_ROW_${String(i).padStart(3, '0')}_END`);
      }
      expectedCrossScreenLines.push('LEFT_CODE_ROW_105_END'.slice(0, 14));
      const expectedCrossScreenText = expectedCrossScreenLines.join('\n');

      // 路径 1：copy 事件复制
      let copiedCrossScreen = '';
      host.dispatchEvent(splitRoot, 'copy', {
        clipboardData: {
          setData: (type: string, data: string) => {
            if (type === 'text/plain') {
              copiedCrossScreen = data;
            }
          },
        },
        preventDefault: () => {},
      });
      expect(copiedCrossScreen).toBe(expectedCrossScreenText);
      expect(copiedCrossScreen).not.toContain('RIGHT_CODE_ROW_');

      // 路径 2：原生选区已因节点卸载失效时，Cmd+C 快捷键直接从独立行模型写入完整文本
      host.dispatchEvent(splitViewport, 'keydown', {
        metaKey: true,
        ctrlKey: false,
        altKey: false,
        key: 'c',
      });
      await flushMicrotasks(4);
      expect(clipboardWrittenViaApi).toEqual([expectedCrossScreenText]);

      // 验证按 Escape 清除选区，且未提前引入任何 M2 行级 Patch 按钮
      host.dispatchEvent(splitViewport, 'keydown', { key: 'Escape' });
      flushSync();
      expect(splitRoot.getAttribute('data-selection-active')).toBe('false');
      expect(host.getTextContent(splitRoot)).not.toContain('Stage Lines');
      expect(host.getTextContent(splitRoot)).not.toContain('Discard Lines');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('12A.3 第 3 轮 P1 定点回归：P1-01 逆序展开对齐与续片标记、P1-02 跨屏松手校正与边缘滚动、P1-03 展开前置分片选区稳定重定位', () => {
  it('P1-01：超长行仅展开尾片、逆序展开与正/逆序逐片恢复均不发生修改行错配，且 isContinuation 标记与锚点映射准确', async () => {
    // 复现报告精确样例：旧文件两行 old1（4B）与 130 KiB 的 'x'；新文件两行 new1、new2，全部修改
    // 严格按 Rust diff_lines.rs 分片规则切分为 3 片：
    //   Chunk 0: [Deletion(old=1, 'old1')]
    //   Chunk 1: [Deletion(old=2, 128 KiB 'x')]
    //   Chunk 2: [Deletion(old=2, 2 KiB 'x'), Addition(new=1, 'new1'), Addition(new=2, 'new2')]
    const seg0Content = 'x'.repeat(128 * 1024);
    const seg1Content = 'x'.repeat(2 * 1024);
    const chunk0Lines: DiffLine[] = [makeLine('Deletion', 'old1', 1, null, 'hunk-0')];
    const chunk1Lines: DiffLine[] = [makeLine('Deletion', seg0Content, 2, null, 'hunk-0')];
    const chunk2Lines: DiffLine[] = [
      makeLine('Deletion', seg1Content, 2, null, 'hunk-0'),
      makeLine('Addition', 'new1', null, 1, 'hunk-0'),
      makeLine('Addition', 'new2', null, 2, 'hunk-0'),
    ];
    const threeChunkDiff = makeTextDiff({
      summaryOnly: true,
      truncatedReasons: ['MaxLineChars'],
      totalLines: 5,
      totalBytes: 4 + seg0Content.length + seg1Content.length + 8,
      maxLineChars: seg0Content.length + seg1Content.length,
      totalChunks: 3,
      lines: [],
      chunks: [
        {
          hunkId: 'hunk-0',
          hunkIndex: 0,
          chunkIndex: 0,
          totalChunks: 3,
          offsetLines: 0,
          offsetBytes: 0,
          lineCount: 1,
          byteSize: 4,
        },
        {
          hunkId: 'hunk-0',
          hunkIndex: 0,
          chunkIndex: 1,
          totalChunks: 3,
          offsetLines: 1,
          offsetBytes: 4,
          lineCount: 1,
          byteSize: seg0Content.length,
        },
        {
          hunkId: 'hunk-0',
          hunkIndex: 0,
          chunkIndex: 2,
          totalChunks: 3,
          offsetLines: 2,
          offsetBytes: 4 + seg0Content.length,
          lineCount: 3,
          byteSize: seg1Content.length + 8,
        },
      ],
    });

    // 1. 仅展开尾片 Chunk 2：必须保持单侧展示，严禁把旧第 2 行尾片与 new1 错配，且尾片 isContinuation 必须为 true
    const onlyTailExpanded = new Map<string, readonly DiffLine[]>([['0:2', chunk2Lines]]);
    const onlyTailUnified = buildUnifiedDiffRows(threeChunkDiff, { expandedChunks: onlyTailExpanded });
    const onlyTailAligned = buildAlignedDiffRowsFromDiff(threeChunkDiff, {
      expandedChunks: onlyTailExpanded,
    });
    const onlyTailPairs = onlyTailAligned.filter((r): r is AlignedSplitPairRow => r.kind === 'pair');
    expect(onlyTailPairs).toHaveLength(3);
    expect(onlyTailPairs[0].pairKind).toBe('deletion');
    expect(isCodeCell(onlyTailPairs[0].left)).toBe(true);
    expect(isPlaceholderCell(onlyTailPairs[0].right)).toBe(true);
    if (isCodeCell(onlyTailPairs[0].left)) {
      expect(onlyTailPairs[0].left.lineNumber).toBe(2);
      expect(onlyTailPairs[0].left.isContinuation).toBe(true);
      expect(onlyTailPairs[0].left.line.content).toBe(seg1Content);
      // 保留尾片原 lineKey、Unified 索引与锚点往返映射
      const tailUnified = onlyTailUnified[onlyTailPairs[0].left.unifiedRowIndex];
      expect(tailUnified.kind).toBe('code_line');
      if (tailUnified.kind === 'code_line') {
        expect(onlyTailPairs[0].left.lineKey).toBe(tailUnified.lineKey);
      }
      const tailAlignedIdx = onlyTailAligned.indexOf(onlyTailPairs[0]);
      const toSplitAnchor = captureUnifiedScrollAnchor(
        onlyTailUnified,
        onlyTailPairs[0].left.unifiedRowIndex * 22 + 3,
        22,
      );
      expect(resolveAlignedRowIndexForAnchor(onlyTailAligned, toSplitAnchor)).toBe(tailAlignedIdx);
      const backToUnifiedAnchor = captureAlignedScrollAnchor(
        onlyTailAligned,
        tailAlignedIdx * 22 + 3,
        22,
      );
      expect(resolveUnifiedScrollTopForAnchor(onlyTailUnified, backToUnifiedAnchor, 22)).toBe(
        onlyTailPairs[0].left.unifiedRowIndex * 22 + 3,
      );
    }
    expect(onlyTailPairs[1].pairKind).toBe('addition');
    expect(isPlaceholderCell(onlyTailPairs[1].left)).toBe(true);
    expect(
      isCodeCell(onlyTailPairs[1].right) &&
        onlyTailPairs[1].right.line.content === 'new1' &&
        !onlyTailPairs[1].right.isContinuation,
    ).toBe(true);
    expect(onlyTailPairs[2].pairKind).toBe('addition');
    expect(isPlaceholderCell(onlyTailPairs[2].left)).toBe(true);
    expect(
      isCodeCell(onlyTailPairs[2].right) &&
        onlyTailPairs[2].right.line.content === 'new2' &&
        !onlyTailPairs[2].right.isContinuation,
    ).toBe(true);

    // 2. 逆序第 2 步：继续展开 Chunk 1（Chunk 0 仍折叠）-> 仍必须保持单侧展示，且首片 false / 尾片 true
    const reverseStep2Expanded = new Map<string, readonly DiffLine[]>([
      ['0:1', chunk1Lines],
      ['0:2', chunk2Lines],
    ]);
    const reverseStep2Pairs = buildAlignedDiffRowsFromDiff(threeChunkDiff, {
      expandedChunks: reverseStep2Expanded,
    }).filter((r): r is AlignedSplitPairRow => r.kind === 'pair');
    expect(reverseStep2Pairs).toHaveLength(4);
    expect(reverseStep2Pairs[0].pairKind).toBe('deletion');
    expect(isPlaceholderCell(reverseStep2Pairs[0].right)).toBe(true);
    expect(
      isCodeCell(reverseStep2Pairs[0].left) &&
        reverseStep2Pairs[0].left.line.content === seg0Content &&
        !reverseStep2Pairs[0].left.isContinuation,
    ).toBe(true);
    expect(reverseStep2Pairs[1].pairKind).toBe('deletion');
    expect(isPlaceholderCell(reverseStep2Pairs[1].right)).toBe(true);
    expect(
      isCodeCell(reverseStep2Pairs[1].left) &&
        reverseStep2Pairs[1].left.line.content === seg1Content &&
        reverseStep2Pairs[1].left.isContinuation,
    ).toBe(true);
    expect(reverseStep2Pairs[2].pairKind).toBe('addition');
    expect(isCodeCell(reverseStep2Pairs[2].right) && reverseStep2Pairs[2].right.line.content === 'new1').toBe(true);
    expect(reverseStep2Pairs[3].pairKind).toBe('addition');
    expect(isCodeCell(reverseStep2Pairs[3].right) && reverseStep2Pairs[3].right.line.content === 'new2').toBe(true);

    // 3. 逆序第 3 步：最后展开 Chunk 0（全部展开）-> 精准恢复为 old1|new1、old2首片|new2、old2尾片|空占位
    const fullExpanded = new Map<string, readonly DiffLine[]>([
      ['0:0', chunk0Lines],
      ['0:1', chunk1Lines],
      ['0:2', chunk2Lines],
    ]);
    const fullUnified = buildUnifiedDiffRows(threeChunkDiff, { expandedChunks: fullExpanded });
    const fullAligned = buildAlignedDiffRowsFromDiff(threeChunkDiff, {
      expandedChunks: fullExpanded,
    });
    const fullPairs = fullAligned.filter((r): r is AlignedSplitPairRow => r.kind === 'pair');
    expect(fullPairs).toHaveLength(3);
    expect(fullPairs[0].pairKind).toBe('modified');
    expect(
      isCodeCell(fullPairs[0].left) &&
        fullPairs[0].left.line.content === 'old1' &&
        !fullPairs[0].left.isContinuation,
    ).toBe(true);
    expect(
      isCodeCell(fullPairs[0].right) &&
        fullPairs[0].right.line.content === 'new1' &&
        !fullPairs[0].right.isContinuation,
    ).toBe(true);
    expect(fullPairs[1].pairKind).toBe('modified');
    expect(
      isCodeCell(fullPairs[1].left) &&
        fullPairs[1].left.line.content === seg0Content &&
        !fullPairs[1].left.isContinuation,
    ).toBe(true);
    expect(
      isCodeCell(fullPairs[1].right) &&
        fullPairs[1].right.line.content === 'new2' &&
        !fullPairs[1].right.isContinuation,
    ).toBe(true);
    expect(fullPairs[2].pairKind).toBe('deletion');
    expect(isPlaceholderCell(fullPairs[2].right)).toBe(true);
    expect(
      isCodeCell(fullPairs[2].left) &&
        fullPairs[2].left.line.content === seg1Content &&
        fullPairs[2].left.isContinuation,
    ).toBe(true);
    if (isCodeCell(fullPairs[2].left)) {
      const origUnified = fullUnified[fullPairs[2].left.unifiedRowIndex];
      expect(origUnified.kind === 'code_line' && origUnified.lineKey === fullPairs[2].left.lineKey).toBe(true);
    }

    // 4. 正序逐片展开（{0} -> {0,1} -> {0,1,2}）与中间空洞（{0,2}）验证
    const fwdStep1Pairs = buildAlignedDiffRowsFromDiff(threeChunkDiff, {
      expandedChunks: new Map([['0:0', chunk0Lines]]),
    }).filter((r): r is AlignedSplitPairRow => r.kind === 'pair');
    expect(fwdStep1Pairs).toHaveLength(1);
    expect(fwdStep1Pairs[0].pairKind).toBe('deletion');
    expect(isCodeCell(fwdStep1Pairs[0].left) && !fwdStep1Pairs[0].left.isContinuation).toBe(true);

    const fwdStep2Pairs = buildAlignedDiffRowsFromDiff(threeChunkDiff, {
      expandedChunks: new Map([
        ['0:0', chunk0Lines],
        ['0:1', chunk1Lines],
      ]),
    }).filter((r): r is AlignedSplitPairRow => r.kind === 'pair');
    expect(fwdStep2Pairs).toHaveLength(2);
    expect(fwdStep2Pairs[0].pairKind).toBe('deletion');
    expect(fwdStep2Pairs[1].pairKind).toBe('deletion');
    expect(isCodeCell(fwdStep2Pairs[1].left) && !fwdStep2Pairs[1].left.isContinuation).toBe(true);

    const middleGapPairs = buildAlignedDiffRowsFromDiff(threeChunkDiff, {
      expandedChunks: new Map([
        ['0:0', chunk0Lines],
        ['0:2', chunk2Lines],
      ]),
    }).filter((r): r is AlignedSplitPairRow => r.kind === 'pair');
    expect(middleGapPairs).toHaveLength(4);
    expect(middleGapPairs[0].pairKind).toBe('deletion');
    expect(isCodeCell(middleGapPairs[0].left) && !middleGapPairs[0].left.isContinuation).toBe(true);
    expect(middleGapPairs[1].pairKind).toBe('deletion');
    expect(
      isCodeCell(middleGapPairs[1].left) &&
        middleGapPairs[1].left.line.content === seg1Content &&
        middleGapPairs[1].left.isContinuation,
    ).toBe(true);
    expect(middleGapPairs[2].pairKind).toBe('addition');
    expect(middleGapPairs[3].pairKind).toBe('addition');

    // 5. 三段超长行（260 KiB = 128 KiB + 128 KiB + 4 KiB）逆序展开：中间片 seg1 与尾片 seg2 均标记 isContinuation=true
    const segMidContent = 'y'.repeat(128 * 1024);
    const segEndContent = 'z'.repeat(4 * 1024);
    const fourChunkDiff = makeTextDiff({
      summaryOnly: true,
      truncatedReasons: ['MaxLineChars'],
      totalLines: 6,
      totalBytes: 4 + seg0Content.length + segMidContent.length + segEndContent.length + 8,
      maxLineChars: seg0Content.length + segMidContent.length + segEndContent.length,
      totalChunks: 4,
      lines: [],
      chunks: [
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 0, totalChunks: 4, offsetLines: 0, offsetBytes: 0, lineCount: 1, byteSize: 4 },
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 1, totalChunks: 4, offsetLines: 1, offsetBytes: 4, lineCount: 1, byteSize: seg0Content.length },
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 2, totalChunks: 4, offsetLines: 2, offsetBytes: 4 + seg0Content.length, lineCount: 1, byteSize: segMidContent.length },
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 3, totalChunks: 4, offsetLines: 3, offsetBytes: 4 + seg0Content.length + segMidContent.length, lineCount: 3, byteSize: segEndContent.length + 8 },
      ],
    });
    const revMidTailPairs = buildAlignedDiffRowsFromDiff(fourChunkDiff, {
      expandedChunks: new Map<string, readonly DiffLine[]>([
        ['0:2', [makeLine('Deletion', segMidContent, 2, null, 'hunk-0')]],
        [
          '0:3',
          [
            makeLine('Deletion', segEndContent, 2, null, 'hunk-0'),
            makeLine('Addition', 'new1', null, 1, 'hunk-0'),
            makeLine('Addition', 'new2', null, 2, 'hunk-0'),
          ],
        ],
      ]),
    }).filter((r): r is AlignedSplitPairRow => r.kind === 'pair');
    expect(revMidTailPairs).toHaveLength(4);
    expect(isCodeCell(revMidTailPairs[0].left) && revMidTailPairs[0].left.isContinuation).toBe(true);
    expect(isPlaceholderCell(revMidTailPairs[0].right)).toBe(true);
    expect(isCodeCell(revMidTailPairs[1].left) && revMidTailPairs[1].left.isContinuation).toBe(true);
    expect(isPlaceholderCell(revMidTailPairs[1].right)).toBe(true);
    expect(revMidTailPairs[2].pairKind).toBe('addition');
    expect(revMidTailPairs[3].pairKind).toBe('addition');

    // 6. 同一 Hunk 内普通多行分片（无 >128 KiB 超长单行）不误判 isContinuation，且经过 Context 分隔后新修改块恢复配对
    const normalMultiChunkDiff = makeTextDiff({
      summaryOnly: true,
      truncatedReasons: ['MaxBytes'],
      totalLines: 405,
      totalBytes: 132 * 1024,
      maxLineChars: 328,
      totalChunks: 2,
      lines: [],
      chunks: [
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 0, totalChunks: 2, offsetLines: 0, offsetBytes: 0, lineCount: 400, byteSize: 131070 },
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 1, totalChunks: 2, offsetLines: 400, offsetBytes: 131070, lineCount: 5, byteSize: 200 },
      ],
    });
    const normalChunk1Pairs = buildAlignedDiffRowsFromDiff(normalMultiChunkDiff, {
      expandedChunks: new Map<string, readonly DiffLine[]>([
        [
          '0:1',
          [
            makeLine('Deletion', 'old_401', 401, null, 'hunk-0'),
            makeLine('Addition', 'new_1', null, 1, 'hunk-0'),
            makeLine('Context', 'ctx_sep', 402, 2, 'hunk-0'),
            makeLine('Deletion', 'old_403', 403, null, 'hunk-0'),
            makeLine('Addition', 'new_3', null, 3, 'hunk-0'),
          ],
        ],
      ]),
    }).filter((r): r is AlignedSplitPairRow => r.kind === 'pair');
    // 前置空洞后的旧 401 与新 1 保持单侧且非续片；Context 分隔后的旧 403 与新 3 正常配对为 modified
    expect(normalChunk1Pairs).toHaveLength(4);
    expect(normalChunk1Pairs[0].pairKind).toBe('deletion');
    expect(isCodeCell(normalChunk1Pairs[0].left) && !normalChunk1Pairs[0].left.isContinuation).toBe(true);
    expect(normalChunk1Pairs[1].pairKind).toBe('addition');
    expect(normalChunk1Pairs[2].pairKind).toBe('context');
    expect(normalChunk1Pairs[3].pairKind).toBe('modified');
    expect(isCodeCell(normalChunk1Pairs[3].left) && normalChunk1Pairs[3].left.line.content === 'old_403').toBe(true);
    expect(isCodeCell(normalChunk1Pairs[3].right) && normalChunk1Pairs[3].right.line.content === 'new_3').toBe(true);

    // 7. 真实 SplitDiff 挂载验证：仅展开 Chunk 2 时 DOM 呈现 data-continuation="true" 且无错配行
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSplitDiff = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/diff-viewer/SplitDiff.svelte',
        host.renderer,
      );
      mounted = mount(ClientSplitDiff, {
        target: root,
        renderer: host.renderer,
        props: {
          diff: threeChunkDiff,
          expandedChunks: onlyTailExpanded,
          viewportHeight: 300,
          rowHeight: 22,
          overscan: 2,
        },
      });
      flushSync();
      const pairRows = collectElementsByTestId(root, 'split-pair-row');
      expect(pairRows.map((el) => el.getAttribute('data-pair-kind'))).toEqual([
        'deletion',
        'addition',
        'addition',
      ]);
      const codeCells = collectElementsByTestId(root, 'split-cell-code');
      const tailLeftCell = codeCells.find(
        (el) => el.getAttribute('data-side') === 'left' && el.getAttribute('data-line-number') === '2',
      );
      expect(tailLeftCell?.getAttribute('data-continuation')).toBe('true');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P1-02：跨屏滚动后直接松手精确保留指针水平字符偏移，且支持视口上/下边缘持续自动滚动并同步更新终点与复制文本', async () => {
    // 1. 纯算法验证边缘自动滚动步长方向与边界区
    expect(
      computeDragAutoScrollDelta({ clientY: 110, viewportTop: 0, viewportBottom: 220, rowHeight: 22 }),
    ).toBe(0);
    expect(
      computeDragAutoScrollDelta({ clientY: 242, viewportTop: 0, viewportBottom: 220, rowHeight: 22 }),
    ).toBeGreaterThan(0);
    expect(
      computeDragAutoScrollDelta({ clientY: -22, viewportTop: 0, viewportBottom: 220, rowHeight: 22 }),
    ).toBeLessThan(0);

    // 2. 160 行样例，行高 22px，视口 220px（复现报告精确场景）
    const largeLines: DiffLine[] = [];
    for (let i = 1; i <= 160; i += 1) {
      largeLines.push(
        makeLine('Deletion', `LEFT_CODE_ROW_${String(i).padStart(3, '0')}_END`, i, null, 'hunk-0'),
      );
    }
    for (let i = 1; i <= 160; i += 1) {
      largeLines.push(
        makeLine('Addition', `RIGHT_CODE_ROW_${String(i).padStart(3, '0')}_END`, null, i, 'hunk-0'),
      );
    }
    const crossScreenDiff = makeTextDiff({
      repoPath: 'src/p1-02-scroll-release.ts',
      displayPath: 'src/p1-02-scroll-release.ts',
      sourceFingerprint: 'sha256:p1-02-scroll-release',
      lines: largeLines,
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const clipboardWritten: string[] = [];
    Object.defineProperty(globalThis.navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          clipboardWritten.push(text);
        },
      },
    });
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    const triggerCopy = (targetEl: InMemoryElement): string => {
      let copied = '';
      host.dispatchEvent(targetEl, 'copy', {
        clipboardData: {
          setData: (type: string, data: string) => {
            if (type === 'text/plain') {
              copied = data;
            }
          },
        },
        preventDefault: () => {},
      });
      return copied;
    };

    const findCell = (alignedIndex: number, side: 'left' | 'right'): InMemoryElement | undefined =>
      collectElementsByTestId(root, 'split-cell-code').find(
        (el) =>
          el.getAttribute('data-aligned-index') === String(alignedIndex) &&
          el.getAttribute('data-side') === side,
      );

    try {
      const ClientSplitDiff = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/diff-viewer/SplitDiff.svelte',
        host.renderer,
      );
      mounted = mount(ClientSplitDiff, {
        target: root,
        renderer: host.renderer,
        props: {
          diff: crossScreenDiff,
          viewportHeight: 220,
          rowHeight: 22,
          overscan: 2,
        },
      });
      flushSync();

      const splitRoot = host.findByTestId(root, 'split-diff-root')!;
      const splitViewport = host.findByTestId(root, 'split-diff-viewport')!;

      // (a) 报告复现路径：左列第 2 行偏移 5（clientX = 44, clientY = 52）起选 -> 一次滚动 2200px -> 不移动指针直接松手
      const leftRow2 = findCell(2, 'left')!;
      expect(leftRow2).toBeDefined();
      host.dispatchEvent(leftRow2, 'pointerdown', { button: 0, clientX: 44, clientY: 52, detail: 1 });
      flushSync();

      splitViewport.scrollTop = 2200;
      host.dispatchEvent(splitViewport, 'scroll');
      flushSync();

      // 确认第 2 行已卸载、第 102 行已挂载，直接派发无坐标 pointerup
      expect(findCell(2, 'left')).toBeUndefined();
      expect(findCell(102, 'left')).toBeDefined();
      host.dispatchWindowEvent('pointerup', { type: 'pointerup' });
      flushSync();

      expect(splitRoot.getAttribute('data-selection-anchor-row')).toBe('2');
      expect(splitRoot.getAttribute('data-selection-anchor-offset')).toBe('5');
      expect(splitRoot.getAttribute('data-selection-focus-row')).toBe('102');
      expect(splitRoot.getAttribute('data-selection-focus-offset')).toBe('5');

      const expectedDirectReleaseLines: string[] = ['LEFT_CODE_ROW_002_END'.slice(5)];
      for (let i = 3; i <= 101; i += 1) {
        expectedDirectReleaseLines.push(`LEFT_CODE_ROW_${String(i).padStart(3, '0')}_END`);
      }
      expectedDirectReleaseLines.push('LEFT_');
      const expectedDirectReleaseText = expectedDirectReleaseLines.join('\n');

      const copiedDirectRelease = triggerCopy(splitRoot);
      expect(copiedDirectRelease).toBe(expectedDirectReleaseText);
      expect(copiedDirectRelease.split('\n').at(-1)).toBe('LEFT_');
      expect(copiedDirectRelease).not.toContain('LEFT_CODE_ROW_102_END');
      expect(copiedDirectRelease).not.toContain('RIGHT_CODE_ROW_');

      host.dispatchEvent(splitViewport, 'keydown', {
        metaKey: true,
        ctrlKey: false,
        altKey: false,
        key: 'c',
      });
      await flushMicrotasks(4);
      expect(clipboardWritten).toEqual([expectedDirectReleaseText]);

      // (b) 模拟原生 caretPositionFromPoint 仅在虚拟行挂载后返回更精确字符偏移（8），验证挂载后与松手最终校正生效
      let caretCallsOnMounted102 = 0;
      Object.defineProperty(globalThis.document, 'caretPositionFromPoint', {
        configurable: true,
        value: (_x: number, _y: number) => {
          const mounted102 = findCell(102, 'left');
          const codeNode = mounted102?.querySelector('.split-line-code') ?? null;
          const firstText = codeNode?.children.find((child) => child.kind === 'text') ?? null;
          if (codeNode === null || firstText === null) {
            return null;
          }
          // 补齐标准 DOM Text/Node 属性供 tryResolveCaretOffsetFromDocument 沿 childNodes 遍历
          const textNodeLike = Object.assign(firstText, {
            nodeType: 3,
            textContent: firstText.text,
          });
          Object.defineProperty(codeNode, 'childNodes', {
            configurable: true,
            value: [textNodeLike],
          });
          caretCallsOnMounted102 += 1;
          return { offsetNode: textNodeLike, offset: 8 };
        },
      });
      try {
        splitViewport.scrollTop = 0;
        host.dispatchEvent(splitViewport, 'scroll');
        flushSync();
        const leftRow2Again = findCell(2, 'left')!;
        host.dispatchEvent(leftRow2Again, 'pointerdown', { button: 0, clientX: 44, clientY: 52, detail: 1 });
        flushSync();
        splitViewport.scrollTop = 2200;
        host.dispatchEvent(splitViewport, 'scroll');
        flushSync();
        host.dispatchWindowEvent('pointerup', { type: 'pointerup' });
        flushSync();

        expect(caretCallsOnMounted102).toBeGreaterThan(0);
        expect(splitRoot.getAttribute('data-selection-focus-row')).toBe('102');
        expect(splitRoot.getAttribute('data-selection-focus-offset')).toBe('8');
        expect(triggerCopy(splitRoot).split('\n').at(-1)).toBe('LEFT_COD');
      } finally {
        Reflect.deleteProperty(globalThis.document, 'caretPositionFromPoint');
      }

      // (b2) 当指针水平坐标确实位于行尾之后（clientX = 500），跨屏滚后直接松手应正确落到行尾（21）
      splitViewport.scrollTop = 0;
      host.dispatchEvent(splitViewport, 'scroll');
      flushSync();
      const leftRow2PastEnd = findCell(2, 'left')!;
      host.dispatchEvent(leftRow2PastEnd, 'pointerdown', { button: 0, clientX: 44, clientY: 52, detail: 1 });
      host.dispatchWindowEvent('pointermove', { clientX: 500, clientY: 52 });
      flushSync();
      splitViewport.scrollTop = 2200;
      host.dispatchEvent(splitViewport, 'scroll');
      flushSync();
      host.dispatchWindowEvent('pointerup', { type: 'pointerup' });
      flushSync();
      expect(splitRoot.getAttribute('data-selection-focus-row')).toBe('102');
      expect(splitRoot.getAttribute('data-selection-focus-offset')).toBe('21');
      expect(triggerCopy(splitRoot).split('\n').at(-1)).toBe('LEFT_CODE_ROW_102_END');

      // (c) 边缘持续自动滚动（下边缘外 22px 停留 -> 滚位持续推进 -> 松手停止并复制精确终点）
      vi.useFakeTimers();
      try {
        splitViewport.scrollTop = 0;
        host.dispatchEvent(splitViewport, 'scroll');
        flushSync();

        const startRow2 = findCell(2, 'left')!;
        expect(startRow2).toBeDefined();
        host.dispatchEvent(startRow2, 'pointerdown', { button: 0, clientX: 44, clientY: 52, detail: 1 });
        flushSync();

        // 指针移至下边缘外 22px（视口 0..220px -> clientY = 242）并保持不动
        host.dispatchWindowEvent('pointermove', { clientX: 44, clientY: 242 });
        flushSync();

        // 首帧 rAF 触发滚动，随后多个 16ms 周期持续自动向下滚动
        vi.advanceTimersByTime(1);
        flushSync();
        const scrollAfterFirstFrame = splitViewport.scrollTop;
        expect(scrollAfterFirstFrame).toBeGreaterThan(0);

        vi.advanceTimersByTime(16 * 12);
        flushSync();
        const scrollAfterHold = splitViewport.scrollTop;
        expect(scrollAfterHold).toBeGreaterThan(scrollAfterFirstFrame);

        const expectedBottomFocusRow = Math.floor((219 + scrollAfterHold) / 22);
        expect(expectedBottomFocusRow).toBeGreaterThan(15);

        // 直接松手，必须停止自动滚动且终点偏移保持在指针水平位置 5（非行尾 21）
        host.dispatchWindowEvent('pointerup', { type: 'pointerup' });
        flushSync();

        vi.advanceTimersByTime(16 * 5);
        flushSync();
        expect(splitViewport.scrollTop).toBe(scrollAfterHold);

        expect(splitRoot.getAttribute('data-selection-anchor-row')).toBe('2');
        expect(splitRoot.getAttribute('data-selection-anchor-offset')).toBe('5');
        expect(splitRoot.getAttribute('data-selection-focus-row')).toBe(String(expectedBottomFocusRow));
        expect(splitRoot.getAttribute('data-selection-focus-offset')).toBe('5');

        const copiedAutoScrollDown = triggerCopy(splitRoot);
        const downLines = copiedAutoScrollDown.split('\n');
        expect(downLines).toHaveLength(expectedBottomFocusRow - 2 + 1);
        expect(downLines[0]).toBe('LEFT_CODE_ROW_002_END'.slice(5));
        expect(downLines.at(-1)).toBe('LEFT_');
        expect(copiedAutoScrollDown).not.toContain('RIGHT_CODE_ROW_');

        // (d) 边缘持续自动滚动（上边缘外 22px 停留 -> 滚位持续向上回退 -> 松手停止并复制精确终点）
        splitViewport.scrollTop = 660;
        host.dispatchEvent(splitViewport, 'scroll');
        flushSync();

        const startRow35 = findCell(35, 'left')!;
        expect(startRow35).toBeDefined();
        host.dispatchEvent(startRow35, 'pointerdown', { button: 0, clientX: 44, clientY: 115, detail: 1 });
        flushSync();

        host.dispatchWindowEvent('pointermove', { clientX: 44, clientY: -22 });
        flushSync();

        vi.advanceTimersByTime(1 + 16 * 10);
        flushSync();
        const scrollAfterUpHold = splitViewport.scrollTop;
        expect(scrollAfterUpHold).toBeLessThan(660);

        const expectedTopFocusRow = Math.floor((0 + scrollAfterUpHold) / 22);
        expect(expectedTopFocusRow).toBeLessThan(30);

        host.dispatchWindowEvent('pointerup', { type: 'pointerup' });
        flushSync();

        vi.advanceTimersByTime(16 * 5);
        flushSync();
        expect(splitViewport.scrollTop).toBe(scrollAfterUpHold);

        expect(splitRoot.getAttribute('data-selection-anchor-row')).toBe('35');
        expect(splitRoot.getAttribute('data-selection-anchor-offset')).toBe('5');
        expect(splitRoot.getAttribute('data-selection-focus-row')).toBe(String(expectedTopFocusRow));
        expect(splitRoot.getAttribute('data-selection-focus-offset')).toBe('5');

        const copiedAutoScrollUp = triggerCopy(splitRoot);
        const upLines = copiedAutoScrollUp.split('\n');
        expect(upLines).toHaveLength(35 - expectedTopFocusRow + 1);
        expect(upLines[0]).toBe(
          `LEFT_CODE_ROW_${String(expectedTopFocusRow).padStart(3, '0')}_END`.slice(5),
        );
        expect(upLines.at(-1)).toBe('LEFT_');
      } finally {
        vi.useRealTimers();
      }
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P1-03：选区端点绑定稳定 lineKey；展开前置分片后仍指向原代码 C2222，行被移除或 lineKey 不唯一时安全清空选区', async () => {
    // 1. 纯模型验证：先展开 Chunk 1 选中 C2222，再展开 Chunk 0，选区自动重定位到新下标且复制结果不变
    const chunk0Lines: DiffLine[] = [
      makeLine('Context', 'AAAAA', 1, 1, 'hunk-0'),
      makeLine('Context', 'BBBBB', 2, 2, 'hunk-0'),
      makeLine('Context', 'E1111', 3, 3, 'hunk-0'),
    ];
    const chunk1Lines: DiffLine[] = [
      makeLine('Context', 'C2222', 4, 4, 'hunk-0'),
      makeLine('Context', 'D3333', 5, 5, 'hunk-0'),
    ];
    const twoChunkDiff = makeTextDiff({
      repoPath: 'src/p1-03-stable-selection.ts',
      displayPath: 'src/p1-03-stable-selection.ts',
      sourceFingerprint: 'sha256:p1-03-stable-sel',
      summaryOnly: true,
      truncatedReasons: ['MaxLines'],
      totalLines: 5,
      totalBytes: 30,
      totalChunks: 2,
      lines: [],
      chunks: [
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 0, totalChunks: 2, offsetLines: 0, offsetBytes: 0, lineCount: 3, byteSize: 18 },
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 1, totalChunks: 2, offsetLines: 3, offsetBytes: 18, lineCount: 2, byteSize: 12 },
      ],
    });

    const rowsBefore = buildAlignedDiffRowsFromDiff(twoChunkDiff, {
      expandedChunks: new Map([['0:1', chunk1Lines]]),
    });
    // 展开前：row 0 = hunk_header，row 1 = chunk_expand(0)，row 2 = C2222（行号 4）
    const selBefore = extendSplitSelection(
      rowsBefore,
      createSplitSelection(rowsBefore, 'left', 2, 0)!,
      2,
      5,
    );
    expect(selBefore.anchor.lineKey).toBe('hunk-0:c1:i0:Context:4:4');
    expect(extractSelectedSplitText(rowsBefore, selBefore)).toBe('C2222');

    // 展开前置分片 Chunk 0 后：row 2 变为 BBBBB（行号 2），C2222 移至 row 4（行号 4）
    const rowsAfter = buildAlignedDiffRowsFromDiff(twoChunkDiff, {
      expandedChunks: new Map([
        ['0:0', chunk0Lines],
        ['0:1', chunk1Lines],
      ]),
    });
    const reconciledAfter = reconcileSplitSelection(rowsAfter, selBefore);
    expect(reconciledAfter).not.toBeNull();
    expect(reconciledAfter?.anchor.rowIndex).toBe(4);
    expect(reconciledAfter?.focus.rowIndex).toBe(4);
    expect(reconciledAfter?.anchor.lineKey).toBe('hunk-0:c1:i0:Context:4:4');
    expect(extractSelectedSplitText(rowsAfter, selBefore)).toBe('C2222');
    expect(resolveRowSelectionRange(rowsAfter, selBefore, 2, 'left')).toBeNull();
    expect(resolveRowSelectionRange(rowsAfter, selBefore, 4, 'left')).toEqual({
      startOffset: 0,
      endOffset: 5,
    });

    // 2. 边界负例：目标行被移除 或 lineKey 不唯一时必须清空选区，绝不沿用失效下标
    const rowsRemoved = buildAlignedDiffRowsFromDiff(twoChunkDiff, {
      expandedChunks: new Map([['0:0', chunk0Lines]]),
    });
    expect(reconcileSplitSelection(rowsRemoved, selBefore)).toBeNull();
    expect(extractSelectedSplitText(rowsRemoved, selBefore)).toBe('');
    expect(resolveRowSelectionRange(rowsRemoved, selBefore, 2, 'left')).toBeNull();

    const duplicatedKeyRows = [rowsAfter[0], rowsAfter[4], rowsAfter[4]];
    expect(reconcileSplitSelection(duplicatedKeyRows, selBefore)).toBeNull();
    expect(extractSelectedSplitText(duplicatedKeyRows, selBefore)).toBe('');
    expect(resolveRowSelectionRange(duplicatedKeyRows, selBefore, 1, 'left')).toBeNull();

    // 2b. P1-01 + P1-03 联动：仅展开尾片时单侧选中右列 new1，全部分片展开后 new1 移至配对行，仍稳定复制 new1
    const seg0 = 'x'.repeat(128 * 1024);
    const seg1 = 'x'.repeat(2 * 1024);
    const reorderedDiff = makeTextDiff({
      summaryOnly: true,
      truncatedReasons: ['MaxLineChars'],
      totalLines: 5,
      totalBytes: 4 + seg0.length + seg1.length + 8,
      maxLineChars: seg0.length + seg1.length,
      totalChunks: 3,
      lines: [],
      chunks: [
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 0, totalChunks: 3, offsetLines: 0, offsetBytes: 0, lineCount: 1, byteSize: 4 },
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 1, totalChunks: 3, offsetLines: 1, offsetBytes: 4, lineCount: 1, byteSize: seg0.length },
        { hunkId: 'hunk-0', hunkIndex: 0, chunkIndex: 2, totalChunks: 3, offsetLines: 2, offsetBytes: 4 + seg0.length, lineCount: 3, byteSize: seg1.length + 8 },
      ],
    });
    const tailOnlyRows = buildAlignedDiffRowsFromDiff(reorderedDiff, {
      expandedChunks: new Map<string, readonly DiffLine[]>([
        [
          '0:2',
          [
            makeLine('Deletion', seg1, 2, null, 'hunk-0'),
            makeLine('Addition', 'new1', null, 1, 'hunk-0'),
            makeLine('Addition', 'new2', null, 2, 'hunk-0'),
          ],
        ],
      ]),
    });
    const new1RowBefore = tailOnlyRows.findIndex(
      (r) => r.kind === 'pair' && isCodeCell(r.right) && r.right.line.content === 'new1',
    );
    expect(new1RowBefore).toBe(4);
    const new1Sel = extendSplitSelection(
      tailOnlyRows,
      createSplitSelection(tailOnlyRows, 'right', new1RowBefore, 0)!,
      new1RowBefore,
      4,
    );
    expect(extractSelectedSplitText(tailOnlyRows, new1Sel)).toBe('new1');
    const allExpandedRows = buildAlignedDiffRowsFromDiff(reorderedDiff, {
      expandedChunks: new Map<string, readonly DiffLine[]>([
        ['0:0', [makeLine('Deletion', 'old1', 1, null, 'hunk-0')]],
        ['0:1', [makeLine('Deletion', seg0, 2, null, 'hunk-0')]],
        [
          '0:2',
          [
            makeLine('Deletion', seg1, 2, null, 'hunk-0'),
            makeLine('Addition', 'new1', null, 1, 'hunk-0'),
            makeLine('Addition', 'new2', null, 2, 'hunk-0'),
          ],
        ],
      ]),
    });
    const new1Reconciled = reconcileSplitSelection(allExpandedRows, new1Sel);
    expect(new1Reconciled?.anchor.rowIndex).toBe(1);
    expect(extractSelectedSplitText(allExpandedRows, new1Sel)).toBe('new1');

    // 3. 端到端真实 DiffViewer + diffChunkExpander + SplitDiff 挂载复现：
    //    先点击展开 Chunk 1 -> 选中其首行 C2222 -> 再点击展开前置 Chunk 0 -> 不重新选择直接复制仍为 C2222
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const clipboardWritten: string[] = [];
    Object.defineProperty(globalThis.navigator, 'clipboard', {
      configurable: true,
      value: {
        writeText: async (text: string) => {
          clipboardWritten.push(text);
        },
      },
    });
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    const fetcher = async (req: DiffRequest): Promise<DiffResponse> => {
      if (req.hunkIndex === 0 && req.chunkIndex === 0) {
        return makeTextDiff({
          ...twoChunkDiff,
          summaryOnly: false,
          stateVersion: req.stateVersion,
          indexVersion: req.indexVersion,
          requestId: req.requestId ?? null,
          chunkIndex: 0,
          totalChunks: 2,
          offsetLines: 0,
          offsetBytes: 0,
          lines: chunk0Lines,
        });
      }
      if (req.hunkIndex === 0 && req.chunkIndex === 1) {
        return makeTextDiff({
          ...twoChunkDiff,
          summaryOnly: false,
          stateVersion: req.stateVersion,
          indexVersion: req.indexVersion,
          requestId: req.requestId ?? null,
          chunkIndex: 1,
          totalChunks: 2,
          offsetLines: 3,
          offsetBytes: 18,
          lines: chunk1Lines,
        });
      }
      return makeTextDiff({
        ...twoChunkDiff,
        stateVersion: req.stateVersion,
        indexVersion: req.indexVersion,
        requestId: req.requestId ?? null,
      });
    };

    try {
      const ClientDiffViewer = await compileDiffViewerWithDynamicSplitLoader(host.renderer, {
        splitLoadMode: 'resolve_real',
      });
      const controller = createDiffViewerController({
        fetcher,
        initialViewMode: 'split',
        initialBasis: twoChunkDiff.basis,
      });
      await controller.setTarget({
        repoId: twoChunkDiff.repoId,
        repoPath: twoChunkDiff.repoPath,
        stateVersion: twoChunkDiff.stateVersion,
        indexVersion: twoChunkDiff.indexVersion,
      });

      mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          viewportHeight: 300,
          rowHeight: 22,
          overscan: 2,
        },
      });
      await flushMicrotasks(12);
      flushSync();

      // 步骤 1：先点击展开后一个分片 Chunk 1
      const expandChunk1Btn = host.findByTestId(root, 'diff-expand-chunk-btn-0-1')!;
      expect(expandChunk1Btn).toBeDefined();
      host.dispatchEvent(expandChunk1Btn, 'click');
      await flushMicrotasks(12);
      flushSync();

      const splitRoot = host.findByTestId(root, 'split-diff-root')!;
      const splitViewport = host.findByTestId(root, 'split-diff-viewport')!;
      const findCodeCellByLineNumber = (
        lineNumber: string,
        side: 'left' | 'right',
      ): InMemoryElement | undefined =>
        collectElementsByTestId(root, 'split-cell-code').find(
          (el) =>
            el.getAttribute('data-side') === side &&
            el.getAttribute('data-line-number') === lineNumber,
        );

      const c2222Before = findCodeCellByLineNumber('4', 'left')!;
      expect(c2222Before).toBeDefined();
      expect(c2222Before.getAttribute('data-aligned-index')).toBe('2');

      // 步骤 2：选中 C2222（偏移 0..5）
      host.dispatchEvent(c2222Before, 'pointerdown', { button: 0, clientX: 8, clientY: 50, detail: 1 });
      host.dispatchEvent(c2222Before, 'pointermove', { clientX: 8 + 5 * 7.2, clientY: 50 });
      host.dispatchWindowEvent('pointerup', { type: 'pointerup' });
      flushSync();

      expect(splitRoot.getAttribute('data-selection-anchor-row')).toBe('2');
      expect(splitRoot.getAttribute('data-selection-anchor-key')).toBe('hunk-0:c1:i0:Context:4:4');
      expect(splitRoot.getAttribute('data-selection-active')).toBe('true');

      const copyCurrentSelection = (): string => {
        let copied = '';
        host.dispatchEvent(splitRoot, 'copy', {
          clipboardData: {
            setData: (type: string, data: string) => {
              if (type === 'text/plain') {
                copied = data;
              }
            },
          },
          preventDefault: () => {},
        });
        return copied;
      };
      expect(copyCurrentSelection()).toBe('C2222');

      // 步骤 3：点击展开前置分片 Chunk 0（不重新选择）
      const expandChunk0Btn = host.findByTestId(root, 'diff-expand-chunk-btn-0-0')!;
      expect(expandChunk0Btn).toBeDefined();
      host.dispatchEvent(expandChunk0Btn, 'click');
      await flushMicrotasks(12);
      flushSync();

      // 验证选区已按稳定 lineKey 自动重定位至 rowIndex=4（行号 4，C2222），rowIndex=2（行号 2，BBBBB）未选中
      const bbbbbCell = findCodeCellByLineNumber('2', 'left')!;
      const c2222After = findCodeCellByLineNumber('4', 'left')!;
      expect(bbbbbCell.getAttribute('data-aligned-index')).toBe('2');
      expect(bbbbbCell.getAttribute('data-selected')).toBe('false');
      expect(c2222After.getAttribute('data-aligned-index')).toBe('4');
      expect(c2222After.getAttribute('data-selected')).toBe('true');
      expect(splitRoot.getAttribute('data-selection-anchor-row')).toBe('4');
      expect(splitRoot.getAttribute('data-selection-focus-row')).toBe('4');
      expect(splitRoot.getAttribute('data-selection-anchor-key')).toBe('hunk-0:c1:i0:Context:4:4');

      // copy 事件与 Cmd+C 均稳定复制原选区 C2222，绝不静默变成 BBBBB
      expect(copyCurrentSelection()).toBe('C2222');
      host.dispatchEvent(splitViewport, 'keydown', {
        metaKey: true,
        ctrlKey: false,
        altKey: false,
        key: 'c',
      });
      await flushMicrotasks(4);
      expect(clipboardWritten).toEqual(['C2222']);

      // 步骤 4：保持同一 diff 与 sourceFingerprint，仅从 expandedChunks 移除 Chunk 1 使目标行消失 -> SplitDiff 必须自动清空选区
      await unmount(mounted);
      mounted = null;

      let currentExpandedChunks: ReadonlyMap<string, readonly DiffLine[]> = new Map([
        ['0:1', chunk1Lines],
      ]);
      const removalListeners = new Set<() => void>();
      const removalController = {
        getState: () => ({
          target: {
            repoId: twoChunkDiff.repoId,
            repoPath: twoChunkDiff.repoPath,
            stateVersion: twoChunkDiff.stateVersion,
            indexVersion: twoChunkDiff.indexVersion,
          },
          basis: twoChunkDiff.basis,
          ignoreWhitespace: false,
          viewMode: 'split' as const,
          theme: 'light' as const,
          activeDiff: twoChunkDiff,
          loading: false,
          error: null,
          expandedChunks: currentExpandedChunks,
          expandingChunkKeys: new Set<string>(),
          chunkErrors: new Map<string, CommandError>(),
          highlightedLines: new Map(),
          highlightPending: false,
          highlightLanguage: undefined,
          droppedStaleCount: 0,
          lastDroppedReason: null,
        }),
        subscribe(fn: () => void) {
          removalListeners.add(fn);
          return () => {
            removalListeners.delete(fn);
          };
        },
        emit() {
          for (const fn of removalListeners) {
            fn();
          }
        },
        setTarget: async () => null,
        setBasis: async () => null,
        setIgnoreWhitespace: async () => null,
        setViewMode: () => {},
        setTheme: () => {},
        loadDiff: async () => null,
        expandChunk: async () => null,
        applyExternalResponse: () => ({ valid: true as const }),
        markPreviewHandlesHandedOff: () => {},
        releasePreviewHandle: async () => {},
        waitForHighlight: async () => {},
        dispose: () => {},
      };

      mounted = mount(ClientDiffViewer, {
        target: root,
        renderer: host.renderer,
        props: {
          controller: removalController,
          viewportHeight: 300,
          rowHeight: 22,
          overscan: 2,
        },
      });
      await flushMicrotasks(12);
      flushSync();

      const splitRoot2 = host.findByTestId(root, 'split-diff-root')!;
      const c2222ForRemoval = collectElementsByTestId(root, 'split-cell-code').find(
        (el) => el.getAttribute('data-side') === 'left' && el.getAttribute('data-line-number') === '4',
      )!;
      expect(c2222ForRemoval).toBeDefined();
      host.dispatchEvent(c2222ForRemoval, 'pointerdown', { button: 0, clientX: 8, clientY: 50, detail: 1 });
      host.dispatchEvent(c2222ForRemoval, 'pointermove', { clientX: 8 + 5 * 7.2, clientY: 50 });
      host.dispatchWindowEvent('pointerup', { type: 'pointerup' });
      flushSync();
      expect(splitRoot2.getAttribute('data-selection-active')).toBe('true');

      currentExpandedChunks = new Map([['0:0', chunk0Lines]]);
      removalController.emit();
      await flushMicrotasks(8);
      flushSync();
      expect(splitRoot2.getAttribute('data-selection-active')).toBe('false');
      expect(splitRoot2.getAttribute('data-selection-side')).toBe('');
      let copiedAfterRemoval = '';
      host.dispatchEvent(splitRoot2, 'copy', {
        clipboardData: {
          setData: (_type: string, data: string) => {
            copiedAfterRemoval = data;
          },
        },
        preventDefault: () => {},
      });
      expect(copiedAfterRemoval).toBe('');

      controller.dispose();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('12A.3 第 4 轮 P1 定点回归：P1-03 较高视口下程序化滚动夹紧可见行完整性', () => {
  it('P1-03：实际视口高度（900/800px）大于传入/默认 480px 时，切至 Split 夹紧后顶部可见行完整挂载、顶部空白为 0 且不破坏 Unified 原始锚点', async () => {
    // 沿用 100 行删除 + 100 行新增夹紧回归样例（Unified 201 行 / 4422px，Split 101 行 / 2222px，行高 22px）
    const lines: DiffLine[] = [];
    for (let i = 1; i <= 100; i += 1) {
      lines.push(makeLine('Deletion', `const old_tall_${i} = ${i};`, i, null, 'hunk-0'));
    }
    for (let i = 1; i <= 100; i += 1) {
      lines.push(makeLine('Addition', `const new_tall_${i} = ${i * 2};`, null, i, 'hunk-0'));
    }
    const clampDiff = makeTextDiff({
      repoPath: 'src/tall-viewport-clamp-repro.ts',
      displayPath: 'src/tall-viewport-clamp-repro.ts',
      sourceFingerprint: 'sha256:tall-viewport-clamp-repro',
      lines,
    });
    const unifiedRows = buildUnifiedDiffRows(clampDiff);
    const alignedRows = buildAlignedDiffRows(unifiedRows);
    expect(unifiedRows).toHaveLength(201);
    expect(alignedRows).toHaveLength(101);

    const rowHeight = 22;

    const parseHeightPx = (styleStr: string | null): number | null => {
      if (!styleStr) {
        return null;
      }
      const match = /height:\s*(\d+(?:\.\d+)?)px/i.exec(styleStr);
      return match ? Number(match[1]) : null;
    };

    const parseTranslateYPx = (styleStr: string | null): number | null => {
      if (!styleStr) {
        return null;
      }
      const match = /translateY\(\s*(-?\d+(?:\.\d+)?)px\s*\)/i.exec(styleStr);
      return match ? Number(match[1]) : null;
    };

    interface RenderedVirtualRowInfo {
      readonly index: number;
      readonly top: number;
      readonly size: number;
    }

    const collectRenderedSplitRows = (viewportEl: InMemoryElement): RenderedVirtualRowInfo[] => {
      const rowEls = viewportEl.querySelectorAll('.split-virtual-row');
      const rows: RenderedVirtualRowInfo[] = [];
      for (const rowEl of rowEls) {
        const rawIndex = rowEl.getAttribute('data-virtual-index');
        const styleStr = rowEl.getAttribute('style');
        const top = parseTranslateYPx(styleStr);
        const size = parseHeightPx(styleStr) ?? rowHeight;
        if (rawIndex !== null && top !== null) {
          rows.push({
            index: Number(rawIndex),
            top,
            size,
          });
        }
      }
      rows.sort((a, b) => a.index - b.index);
      return rows;
    };

    interface ViewportClampScenario {
      readonly label: string;
      readonly actualClientHeight: number;
      readonly passedViewportHeight: number;
      readonly overscan?: number;
      readonly expectedSplitScrollTop: number;
      readonly expectedFirstVisibleIndex: number;
      readonly expectedExactStartIndex?: number;
      readonly verifyResizeFrom480?: boolean;
    }

    const runScenario = async (scenario: ViewportClampScenario): Promise<void> => {
      const host = createInMemorySvelteRenderer();
      const restoreGlobals = host.installDomGlobals();
      const pendingScrollEchoes: InMemoryElement[] = [];

      // 安装可主动触发的 ResizeObserver，验证容器在 flex 布局下动态增高时也能同步实测高度
      const resizeEntries = new Map<unknown, Set<() => void>>();
      class TrackingResizeObserver {
        private readonly cb: (entries: unknown[]) => void;
        private readonly targets = new Set<unknown>();
        constructor(cb: (entries: unknown[]) => void) {
          this.cb = cb;
        }
        observe(target: unknown): void {
          this.targets.add(target);
          let listeners = resizeEntries.get(target);
          if (!listeners) {
            listeners = new Set();
            resizeEntries.set(target, listeners);
          }
          listeners.add(this.notify);
        }
        unobserve(target: unknown): void {
          this.targets.delete(target);
          resizeEntries.get(target)?.delete(this.notify);
        }
        disconnect(): void {
          for (const target of this.targets) {
            resizeEntries.get(target)?.delete(this.notify);
          }
          this.targets.clear();
        }
        private readonly notify = (): void => {
          this.cb([]);
        };
      }
      Object.defineProperty(globalThis, 'ResizeObserver', {
        configurable: true,
        writable: true,
        value: TrackingResizeObserver,
      });
      Object.defineProperty(globalThis.window, 'ResizeObserver', {
        configurable: true,
        writable: true,
        value: TrackingResizeObserver,
      });

      const triggerResizeOnElement = (target: InMemoryElement): void => {
        const callbacks = resizeEntries.get(target);
        if (!callbacks) {
          return;
        }
        for (const fn of [...callbacks]) {
          fn();
        }
      };

      const initialHeight = scenario.verifyResizeFrom480 ? 480 : scenario.actualClientHeight;

      const installRealClientHeightClamp = (el: InMemoryElement): void => {
        el.clientHeight = initialHeight;
        el.offsetHeight = initialHeight;
        let rawScrollTop = 0;
        Object.defineProperty(el, 'scrollTop', {
          configurable: true,
          enumerable: true,
          get(): number {
            return rawScrollTop;
          },
          set(next: number): void {
            // 真实浏览器中 flex: 1 容器按实际 clientHeight 夹紧 scrollTop，而非按传入/默认 480px
            const vpHeight = el.clientHeight > 0 ? el.clientHeight : scenario.passedViewportHeight;
            const firstChild = el.children.find((c) => c.kind === 'element');
            const canvasHeight =
              firstChild && firstChild.kind === 'element'
                ? (parseHeightPx(firstChild.getAttribute('style')) ?? el.scrollHeight)
                : el.scrollHeight;
            const maxScrollTop = Math.max(0, canvasHeight - vpHeight);
            const clamped = Number.isFinite(next)
              ? Math.min(Math.max(0, next), maxScrollTop)
              : 0;
            const prev = rawScrollTop;
            rawScrollTop = clamped;
            if (Math.abs(clamped - prev) >= 0.5) {
              pendingScrollEchoes.push(el);
            }
          },
        });
      };

      const origCreateElement = host.renderer.createElement.bind(host.renderer);
      const origSetAttribute = host.renderer.setAttribute.bind(host.renderer);
      const wrappedRenderer: typeof host.renderer = {
        ...host.renderer,
        createElement(name: string) {
          return origCreateElement(name);
        },
        setAttribute(element, key, value) {
          origSetAttribute(element, key, value);
          if (
            key === 'data-testid' &&
            (value === 'unified-diff-viewport' || value === 'split-diff-viewport')
          ) {
            installRealClientHeightClamp(element);
          }
        },
      };

      const flushNativeScrollEchoes = (): void => {
        while (pendingScrollEchoes.length > 0) {
          const el = pendingScrollEchoes.shift()!;
          if (el.listeners.has('scroll')) {
            host.dispatchEvent(el, 'scroll');
          }
        }
      };

      const root = host.createHostRoot();
      let mounted: Record<string, unknown> | null = null;
      try {
        const ClientDiffViewer = await compileDiffViewerWithDynamicSplitLoader(wrappedRenderer, {
          splitLoadMode: 'resolve_real',
        });
        const props: Record<string, unknown> = {
          diff: clampDiff,
          viewportHeight: scenario.passedViewportHeight,
          rowHeight,
        };
        if (scenario.overscan !== undefined) {
          props.overscan = scenario.overscan;
        }
        mounted = mount(ClientDiffViewer, {
          target: root,
          renderer: wrappedRenderer,
          props,
        });
        await flushMicrotasks(8);
        flushSync();
        pendingScrollEchoes.length = 0;

        // 1. Unified 主动滚动到 2200px（第 100 行，old_tall_100）
        const unifiedViewport = host.findByTestId(root, 'unified-diff-viewport')!;
        unifiedViewport.scrollTop = 2200;
        expect(unifiedViewport.scrollTop, scenario.label).toBe(2200);
        flushNativeScrollEchoes();
        flushSync();

        // 2. 切换至 Split：程序化滚动请求 2200px，被实际高度容器夹紧并派发原生回声
        host.dispatchEvent(host.findByTestId(root, 'diff-view-split')!, 'click');
        await flushMicrotasks(12);
        flushSync();

        const splitViewport = host.findByTestId(root, 'split-diff-viewport')!;
        flushNativeScrollEchoes();
        flushSync();

        // 若为 ResizeObserver 动态拉高场景，模拟容器从 480px 撑高到目标实际高度并伴随浏览器自动再夹紧
        if (scenario.verifyResizeFrom480) {
          splitViewport.clientHeight = scenario.actualClientHeight;
          splitViewport.offsetHeight = scenario.actualClientHeight;
          splitViewport.scrollTop = splitViewport.scrollTop;
          triggerResizeOnElement(splitViewport);
          flushSync();
          flushNativeScrollEchoes();
          flushSync();
        }

        expect(splitViewport.scrollTop, `${scenario.label} 实际滚位`).toBe(
          scenario.expectedSplitScrollTop,
        );

        // 3. 真实扫描已挂载 DOM 行索引与 translateY 位置，断言顶部零空白且覆盖全部可见行
        const renderedRows = collectRenderedSplitRows(splitViewport);
        expect(renderedRows.length, `${scenario.label} 应挂载有效虚拟行`).toBeGreaterThan(0);

        const firstRow = renderedRows[0];
        const lastRow = renderedRows[renderedRows.length - 1];
        const topBlankPx = Math.max(0, firstRow.top - splitViewport.scrollTop);
        expect(topBlankPx, `${scenario.label} 视口顶部空白必须为 0`).toBe(0);
        expect(firstRow.top, `${scenario.label} 首渲染行顶部不应高于实际滚位造成空白`).toBeLessThanOrEqual(
          splitViewport.scrollTop,
        );
        expect(firstRow.index, `${scenario.label} 起始渲染行必须覆盖应显示首行`).toBeLessThanOrEqual(
          scenario.expectedFirstVisibleIndex,
        );
        if (scenario.expectedExactStartIndex !== undefined) {
          expect(firstRow.index, `${scenario.label} 精确起始渲染索引`).toBe(
            scenario.expectedExactStartIndex,
          );
        }
        expect(
          lastRow.top + lastRow.size,
          `${scenario.label} 末渲染行底部应覆盖视口底边`,
        ).toBeGreaterThanOrEqual(splitViewport.scrollTop + scenario.actualClientHeight);

        const renderedIndexSet = new Set(renderedRows.map((item) => item.index));
        for (let idx = scenario.expectedFirstVisibleIndex; idx < alignedRows.length; idx += 1) {
          expect(
            renderedIndexSet.has(idx),
            `${scenario.label} 应完整挂载可见行索引 ${idx}`,
          ).toBe(true);
        }

        // 4. 非 Resize 二次夹紧路径下，切回 Unified 必须仍精确还原 2200px（保持首轮 P1-02 逻辑锚点完整）
        if (!scenario.verifyResizeFrom480) {
          host.dispatchEvent(host.findByTestId(root, 'diff-view-unified')!, 'click');
          await flushMicrotasks(8);
          flushSync();
          const unifiedRestored = host.findByTestId(root, 'unified-diff-viewport')!;
          expect(unifiedRestored.scrollTop, `${scenario.label} 切回 Unified 应保持 2200px`).toBe(
            2200,
          );
          expect(
            Number(unifiedRestored.getAttribute('data-scroll-top')),
            `${scenario.label} Unified data-scroll-top 应保持 2200`,
          ).toBe(2200);
        }
      } finally {
        if (mounted !== null) {
          await unmount(mounted);
        }
        restoreGlobals();
      }
    };

    // 复现表全部场景：900/480（覆盖 60–68 及以上）、800/480（覆盖 64 起）、ResizeObserver 480->900、900/900、440/440
    await runScenario({
      label: '实际高度 900px > 默认传入 480px',
      actualClientHeight: 900,
      passedViewportHeight: 480,
      expectedSplitScrollTop: 1322,
      expectedFirstVisibleIndex: 60,
      expectedExactStartIndex: 50,
    });

    await runScenario({
      label: '实际高度 800px > 默认传入 480px',
      actualClientHeight: 800,
      passedViewportHeight: 480,
      expectedSplitScrollTop: 1422,
      expectedFirstVisibleIndex: 64,
      expectedExactStartIndex: 54,
    });

    await runScenario({
      label: 'ResizeObserver 容器从 480px 动态拉高至 900px',
      actualClientHeight: 900,
      passedViewportHeight: 480,
      expectedSplitScrollTop: 1322,
      expectedFirstVisibleIndex: 60,
      verifyResizeFrom480: true,
    });

    await runScenario({
      label: '实际高度与传入一致 900px / 900px',
      actualClientHeight: 900,
      passedViewportHeight: 900,
      expectedSplitScrollTop: 1322,
      expectedFirstVisibleIndex: 60,
      expectedExactStartIndex: 50,
    });

    await runScenario({
      label: '实际高度与传入一致 440px / 440px (overscan=2)',
      actualClientHeight: 440,
      passedViewportHeight: 440,
      overscan: 2,
      expectedSplitScrollTop: 1782,
      expectedFirstVisibleIndex: 81,
      expectedExactStartIndex: 79,
    });
  });
});
