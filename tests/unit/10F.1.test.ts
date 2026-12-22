import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import type { Snippet } from 'svelte';
import { render } from 'svelte/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_SIDEBAR_WIDTH,
  MIN_WINDOW_WIDTH,
  SPLITTER_TOTAL_WIDTH,
  resolveLayoutColumnWidths,
  setIpcTransportAdapter,
  type CommandError,
  type LayoutSnapshot,
  type WindowKind,
} from '$lib/ipc';
import {
  DEFAULT_WORKING_COPY_COMPOSER_RATIO,
  MIN_VISIBLE_TITLEBAR_HEIGHT,
  MIN_VISIBLE_TITLEBAR_WIDTH,
  MIN_WINDOW_HEIGHT,
  WORKING_COPY_COMPOSER_MAX_RATIO,
  WORKING_COPY_COMPOSER_MIN_RATIO,
  clampWindowToVisibleDisplays,
  computeThreeColumnRatiosFromDrag,
  computeVerticalSplitterAriaBounds,
  createDefaultLayoutPersistenceAdapter,
  createLayoutStore,
  layoutStore,
  sanitizeLayoutSnapshot,
  validateLayoutOwnership,
  type DisplayRect,
  type LayoutPersistenceAdapter,
  type VerticalSplitterKind,
} from '$stores/layout.svelte';
import * as AppModule from '../../src/App.svelte';
import WorkingCopySplit from '../../src/components/working-copy/WorkingCopySplit.svelte';
import * as WorkingCopySplitModule from '../../src/components/working-copy/WorkingCopySplit.svelte';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

/**
 * 以兼容 tsc --noEmit（declare module '*.svelte' 仅声明 default）与 svelte-check 的方式
 * 安全读取 .svelte 组件 <script module lang="ts"> 导出的常量与纯逻辑函数。
 */
function readModuleExport<T>(mod: object, exportName: string): T {
  if (!(exportName in mod)) {
    throw new Error(`Expected module export "${exportName}" to exist`);
  }
  const candidate: unknown = Reflect.get(mod, exportName);
  const widened: unknown = candidate;
  return widened as T;
}

interface SsrRendererLike {
  push: (chunk: string) => void;
}

/** 构造与 Svelte 5 svelte/server RenderTag 协议兼容的无参测试 Snippet */
function createSsrTestSnippet(html: string): Snippet<[]> {
  const fn: unknown = (renderer: SsrRendererLike) => {
    renderer.push(html);
  };
  return fn as Snippet<[]>;
}

/** 按 data-testid 提取单个 HTML 起始标签 */
function extractTagByTestId(html: string, testId: string): string {
  const escaped = testId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = new RegExp(`<[^>]*data-testid="${escaped}"[^>]*>`).exec(html);
  expect(
    match,
    `Expected element with data-testid="${testId}" to be rendered`,
  ).not.toBeNull();
  return match?.[0] ?? '';
}

interface SplitterPointerEventLike {
  pointerId: number;
  clientY: number;
  button?: number;
  pointerType?: string;
  preventDefault?: () => void;
}

interface SplitterKeyEventLike {
  key: string;
  altKey?: boolean;
  ctrlKey?: boolean;
  metaKey?: boolean;
  shiftKey?: boolean;
  defaultPrevented?: boolean;
  preventDefault?: () => void;
}

interface SplitterWindowTargetLike {
  addEventListener(type: string, listener: (event: unknown) => void): void;
  removeEventListener(type: string, listener: (event: unknown) => void): void;
}

interface SplitterElementCaptureLike {
  setPointerCapture?: (pointerId: number) => void;
  releasePointerCapture?: (pointerId: number) => void;
}

interface WorkingCopyDragScope {
  repoId: string | null;
  selectionGeneration: number;
}

interface WorkingCopyDragSessionMeta extends WorkingCopyDragScope {
  pointerId: number;
}

type WorkingCopyDragCancelReason =
  | 'repo_switch'
  | 'blur'
  | 'pointercancel'
  | 'dispose';

interface WorkingCopySplitDragControllerOptions {
  getCurrentRatio: () => number;
  getContainerHeight: () => number;
  getSplitterHeight?: () => number;
  getMinComposerHeight: () => number;
  getMinFilesHeight: () => number;
  getScope?: () => WorkingCopyDragScope;
  getWindowTarget?: () => SplitterWindowTargetLike | null;
  getCaptureElement?: () => SplitterElementCaptureLike | null;
  onDraggingChange?: (dragging: boolean) => void;
  onRatioChange?: (nextRatio: number, session?: WorkingCopyDragSessionMeta) => void;
  onCommitRatio?: (finalRatio: number, session?: WorkingCopyDragSessionMeta) => void;
  onCancelDrag?: (
    reason: WorkingCopyDragCancelReason,
    session?: WorkingCopyDragSessionMeta,
    startRatio?: number,
  ) => void;
}

interface WorkingCopySplitDragController {
  readonly isDragging: boolean;
  readonly activeSession: WorkingCopyDragSessionMeta | null;
  start(event: SplitterPointerEventLike): boolean;
  cancel(reason?: WorkingCopyDragCancelReason): void;
  dispose(): void;
}

interface VerticalDragSessionMeta {
  repoId: string | null;
  selectionGeneration: number;
  splitter: VerticalSplitterKind;
  pointerId: number;
}

interface VerticalSplitterDragController {
  readonly activeSplitter: VerticalSplitterKind | null;
  readonly activeSession: VerticalDragSessionMeta | null;
  start(
    splitter: VerticalSplitterKind,
    event: { pointerId: number; clientX: number; button?: number; pointerType?: string; preventDefault?: () => void },
  ): boolean;
  cancel(reason?: WorkingCopyDragCancelReason): void;
  dispose(): void;
}

const DEFAULT_COMPOSER_RATIO_EXPORT = readModuleExport<number>(
  WorkingCopySplitModule,
  'DEFAULT_COMPOSER_RATIO',
);
const MIN_COMPOSER_RATIO_EXPORT = readModuleExport<number>(
  WorkingCopySplitModule,
  'MIN_COMPOSER_RATIO',
);
const MAX_COMPOSER_RATIO_EXPORT = readModuleExport<number>(
  WorkingCopySplitModule,
  'MAX_COMPOSER_RATIO',
);
const resolveComposerRatioBounds = readModuleExport<
  (
    containerHeight?: number,
    minComposerHeight?: number,
    minFilesHeight?: number,
    splitterHeight?: number,
  ) => {
    minRatio: number;
    maxRatio: number;
    availableHeight: number;
    isInsufficientHeight: boolean;
  }
>(WorkingCopySplitModule, 'resolveComposerRatioBounds');
const clampComposerRatio = readModuleExport<
  (
    ratio: number,
    containerHeight?: number,
    minComposerHeight?: number,
    minFilesHeight?: number,
    splitterHeight?: number,
  ) => number
>(WorkingCopySplitModule, 'clampComposerRatio');
const computeComposerRatioFromPointerDelta = readModuleExport<
  (
    startRatio: number,
    deltaY: number,
    containerHeight: number,
    minComposerHeight?: number,
    minFilesHeight?: number,
    splitterHeight?: number,
  ) => number
>(WorkingCopySplitModule, 'computeComposerRatioFromPointerDelta');
const resolveSplitterKeyRatio = readModuleExport<
  (
    currentRatio: number,
    event: SplitterKeyEventLike,
    options?: {
      step?: number;
      containerHeight?: number;
      splitterHeight?: number;
      minComposerHeight?: number;
      minFilesHeight?: number;
    },
  ) => number | null
>(WorkingCopySplitModule, 'resolveSplitterKeyRatio');
const createWorkingCopySplitDragController = readModuleExport<
  (options: WorkingCopySplitDragControllerOptions) => WorkingCopySplitDragController
>(WorkingCopySplitModule, 'createWorkingCopySplitDragController');
const createVerticalSplitterDragController = readModuleExport<
  (options: {
    getScope: () => WorkingCopyDragScope;
    getViewportWidth: () => number;
    getWindowTarget?: () => SplitterWindowTargetLike | null;
    onActiveSplitterChange?: (splitter: VerticalSplitterKind | null) => void;
    onDragDelta: (
      splitter: VerticalSplitterKind,
      deltaX: number,
      viewportWidth: number,
      session: VerticalDragSessionMeta,
    ) => void;
    onCommit: (session: VerticalDragSessionMeta) => void;
    onCancel?: (reason: WorkingCopyDragCancelReason, session: VerticalDragSessionMeta) => void;
  }) => VerticalSplitterDragController
>(AppModule, 'createVerticalSplitterDragController');

/** 创建可观测的模拟窗口事件目标，便于断言拖拽监听 100% 释放 */
function createMockWindowEventTarget() {
  const listeners = new Map<string, Set<(event: unknown) => void>>();

  const target: SplitterWindowTargetLike = {
    addEventListener(type, listener) {
      let bucket = listeners.get(type);
      if (!bucket) {
        bucket = new Set();
        listeners.set(type, bucket);
      }
      bucket.add(listener);
    },
    removeEventListener(type, listener) {
      const bucket = listeners.get(type);
      if (!bucket) {
        return;
      }
      bucket.delete(listener);
      if (bucket.size === 0) {
        listeners.delete(type);
      }
    },
  };

  function dispatch(type: string, event: unknown): void {
    const bucket = listeners.get(type);
    if (!bucket) {
      return;
    }
    for (const listener of Array.from(bucket)) {
      listener(event);
    }
  }

  function listenerCount(): number {
    let total = 0;
    for (const bucket of listeners.values()) {
      total += bucket.size;
    }
    return total;
  }

  return { target, dispatch, listenerCount };
}

/** 创建可记录读写次数的内存持久化适配器 */
function createInMemoryLayoutAdapter() {
  const storage = new Map<string, LayoutSnapshot>();
  const savedLayouts: LayoutSnapshot[] = [];
  const loadRequests: Array<{ repoId: string | null; windowKind: WindowKind }> = [];

  const makeKey = (repoId: string | null, windowKind: WindowKind): string =>
    `${windowKind}::${repoId ?? '__global__'}`;

  const adapter: LayoutPersistenceAdapter = {
    async load(repoId, windowKind) {
      loadRequests.push({ repoId, windowKind });
      const existing = storage.get(makeKey(repoId, windowKind));
      if (existing) {
        return { ...existing };
      }
      return {
        ...DEFAULT_MAIN_LAYOUT,
        repoId,
        windowKind,
      };
    },
    async save(layout) {
      const copy = { ...layout };
      storage.set(makeKey(copy.repoId, copy.windowKind), copy);
      savedLayouts.push(copy);
    },
  };

  return {
    adapter,
    storage,
    savedLayouts,
    loadRequests,
    seed(layout: LayoutSnapshot) {
      storage.set(makeKey(layout.repoId, layout.windowKind), { ...layout });
    },
  };
}

/** 创建可控 resolve/reject 的延迟 Promise */
function createDeferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

afterEach(() => {
  setIpcTransportAdapter(null);
  layoutStore.reset();
  vi.useRealTimers();
});

describe('10F.1 三栏拖动、最小列宽钳位（160/280/260）与 900px 窗口不裁切', () => {
  it('拖动 left-center 与 center-right 分隔线准确按方向重算宽度与比例，且比例和严格为 1.0', () => {
    const base: LayoutSnapshot = { ...DEFAULT_MAIN_LAYOUT };
    const viewport = 1280;
    const before = resolveLayoutColumnWidths(base, viewport);

    // 1. 向右拖动左-中分隔线 +40px：左栏 +40，中栏 -40，右栏保持不变
    const draggedLeft = computeThreeColumnRatiosFromDrag(base, 'left-center', 40, viewport);
    expect(draggedLeft.sidebarWidth).toBe(before.sidebarWidth + 40);
    expect(draggedLeft.middleWidth).toBe(before.middleWidth - 40);
    expect(draggedLeft.rightWidth).toBe(before.rightWidth);
    expect(
      draggedLeft.sidebarWidth +
        draggedLeft.middleWidth +
        draggedLeft.rightWidth +
        SPLITTER_TOTAL_WIDTH,
    ).toBe(viewport);
    expect(
      Math.abs(
        draggedLeft.sidebarRatio + draggedLeft.middleRatio + draggedLeft.rightRatio - 1.0,
      ),
    ).toBeLessThanOrEqual(1e-12);

    // 2. 向左拖动中-右分隔线 -60px：右栏 +60，中栏 -60，左栏保持不变
    const draggedRightWider = computeThreeColumnRatiosFromDrag(
      base,
      'center-right',
      -60,
      viewport,
    );
    expect(draggedRightWider.sidebarWidth).toBe(before.sidebarWidth);
    expect(draggedRightWider.rightWidth).toBe(before.rightWidth + 60);
    expect(draggedRightWider.middleWidth).toBe(before.middleWidth - 60);

    // 3. 向右拖动中-右分隔线 +50px：中栏 +50，右栏 -50，左栏保持不变
    const draggedRightNarrower = computeThreeColumnRatiosFromDrag(
      base,
      'center-right',
      50,
      viewport,
    );
    expect(draggedRightNarrower.sidebarWidth).toBe(before.sidebarWidth);
    expect(draggedRightNarrower.rightWidth).toBe(before.rightWidth - 50);
    expect(draggedRightNarrower.middleWidth).toBe(before.middleWidth + 50);
    expect(
      Math.abs(
        draggedRightNarrower.sidebarRatio +
          draggedRightNarrower.middleRatio +
          draggedRightNarrower.rightRatio -
          1.0,
      ),
    ).toBeLessThanOrEqual(1e-12);
  });

  it('极端拖动与 900px 最小窗口宽度下严格守住 160 / 280 / 260 最小列宽且绝不裁切右栏', () => {
    const base: LayoutSnapshot = { ...DEFAULT_MAIN_LAYOUT, width: MIN_WINDOW_WIDTH };

    // 极端向左拖左-中分隔线
    const minLeft = computeThreeColumnRatiosFromDrag(
      base,
      'left-center',
      -5000,
      MIN_WINDOW_WIDTH,
    );
    expect(minLeft.sidebarWidth).toBe(MIN_SIDEBAR_WIDTH);
    expect(minLeft.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(minLeft.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(
      minLeft.sidebarWidth + minLeft.middleWidth + minLeft.rightWidth + SPLITTER_TOTAL_WIDTH,
    ).toBe(MIN_WINDOW_WIDTH);

    // 极端向右拖左-中分隔线（不得把中栏压缩到 280 以下）
    const maxLeft = computeThreeColumnRatiosFromDrag(
      base,
      'left-center',
      5000,
      MIN_WINDOW_WIDTH,
    );
    expect(maxLeft.middleWidth).toBe(MIN_MIDDLE_WIDTH);
    expect(maxLeft.sidebarWidth).toBeGreaterThanOrEqual(MIN_SIDEBAR_WIDTH);
    expect(maxLeft.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(
      maxLeft.sidebarWidth + maxLeft.middleWidth + maxLeft.rightWidth + SPLITTER_TOTAL_WIDTH,
    ).toBe(MIN_WINDOW_WIDTH);

    // 极端向左拖中-右分隔线（右栏达到最大，中栏守住 280）
    const maxRight = computeThreeColumnRatiosFromDrag(
      base,
      'center-right',
      -5000,
      MIN_WINDOW_WIDTH,
    );
    expect(maxRight.middleWidth).toBe(MIN_MIDDLE_WIDTH);
    expect(maxRight.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(
      maxRight.sidebarWidth +
        maxRight.middleWidth +
        maxRight.rightWidth +
        SPLITTER_TOTAL_WIDTH,
    ).toBe(MIN_WINDOW_WIDTH);

    // 极端向右拖中-右分隔线（右栏守住 260）
    const minRight = computeThreeColumnRatiosFromDrag(
      base,
      'center-right',
      5000,
      MIN_WINDOW_WIDTH,
    );
    expect(minRight.rightWidth).toBe(MIN_RIGHT_PANEL_WIDTH);
    expect(minRight.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(
      minRight.sidebarWidth +
        minRight.middleWidth +
        minRight.rightWidth +
        SPLITTER_TOTAL_WIDTH,
    ).toBe(MIN_WINDOW_WIDTH);

    // 通过 Store 验证 900px 视口下的响应式 columnWidths 精确求和且无裁切
    const mem = createInMemoryLayoutAdapter();
    const store = createLayoutStore({
      adapter: mem.adapter,
      initialViewportWidth: MIN_WINDOW_WIDTH,
    });
    store.dragVerticalSplitter('left-center', 300, MIN_WINDOW_WIDTH);
    const cols = store.columnWidths;
    expect(cols.sidebarWidth).toBeGreaterThanOrEqual(MIN_SIDEBAR_WIDTH);
    expect(cols.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(cols.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(
      cols.sidebarWidth + cols.middleWidth + cols.rightWidth + cols.splitterWidth,
    ).toBe(MIN_WINDOW_WIDTH);
  });

  it('拖动过程平滑更新不刷盘，拖动结束 commitLayout 与 resetColumnRatios 精确落盘', async () => {
    const mem = createInMemoryLayoutAdapter();
    const store = createLayoutStore({ adapter: mem.adapter });
    await store.loadForRepo('repo-drag');

    store.dragVerticalSplitter('left-center', 15, 1280);
    store.dragVerticalSplitter('left-center', 15, 1280);
    store.dragVerticalSplitter('center-right', -20, 1280);
    expect(store.isDirty).toBe(true);
    expect(mem.savedLayouts).toHaveLength(0);

    await store.commitLayout();
    expect(store.isDirty).toBe(false);
    expect(mem.savedLayouts).toHaveLength(1);
    expect(mem.savedLayouts[0]?.sidebarWidth).toBe(store.layout.sidebarWidth);
    expect(mem.savedLayouts[0]?.rightPanelWidth).toBe(store.layout.rightPanelWidth);

    store.resetColumnRatios({ commit: true });
    await store.flush();
    expect(mem.savedLayouts).toHaveLength(2);
    expect(store.layout.sidebarRatio).toBeCloseTo(DEFAULT_MAIN_LAYOUT.sidebarRatio, 6);
    expect(store.layout.middleRatio).toBeCloseTo(DEFAULT_MAIN_LAYOUT.middleRatio, 6);
    expect(store.layout.rightRatio).toBeCloseTo(DEFAULT_MAIN_LAYOUT.rightRatio, 6);
  });
});

describe('10F.1 WorkingCopySplit SSR 渲染、比例钳位、上下拖动、键盘微调与双击重置', () => {
  it('模块导出常量与 clampComposerRatio 满足默认 0.28、区间 [0.15, 0.75] 与最小像素高度约束', () => {
    expect(DEFAULT_COMPOSER_RATIO_EXPORT).toBe(DEFAULT_WORKING_COPY_COMPOSER_RATIO);
    expect(MIN_COMPOSER_RATIO_EXPORT).toBe(WORKING_COPY_COMPOSER_MIN_RATIO);
    expect(MAX_COMPOSER_RATIO_EXPORT).toBe(WORKING_COPY_COMPOSER_MAX_RATIO);

    // 基础范围与非有限回退
    expect(clampComposerRatio(0.42)).toBeCloseTo(0.42, 6);
    expect(clampComposerRatio(0.05)).toBe(0.15);
    expect(clampComposerRatio(-0.5)).toBe(0.15);
    expect(clampComposerRatio(0.95)).toBe(0.75);
    expect(clampComposerRatio(Number.NaN)).toBe(0.28);
    expect(clampComposerRatio(Number.POSITIVE_INFINITY)).toBe(0.28);

    // 容器高度 600px、minComposerHeight 130px（>= 0.2167）、minFilesHeight 120px（<= 0.80 -> 0.75）
    const clampedMin = clampComposerRatio(0.16, 600, 130, 120);
    expect(clampedMin).toBeCloseTo(130 / 600, 6);
    expect(clampComposerRatio(0.72, 600, 130, 120)).toBeCloseTo(0.72, 6);
    expect(clampComposerRatio(0.85, 600, 130, 120)).toBe(0.75);

    // 容器高度 400px、minComposerHeight 130px（0.325）、minFilesHeight 160px（max = 0.60）
    expect(clampComposerRatio(0.2, 400, 130, 160)).toBeCloseTo(130 / 400, 6);
    expect(clampComposerRatio(0.7, 400, 130, 160)).toBeCloseTo(0.6, 6);

    // 极矮容器（200px < 130 + 120）：按权重安全折中且不出 [0.15, 0.75]
    const cramped = clampComposerRatio(0.28, 200, 130, 120);
    expect(cramped).toBeCloseTo(130 / 250, 6);
    expect(cramped).toBeGreaterThanOrEqual(0.15);
    expect(cramped).toBeLessThanOrEqual(0.75);
  });

  it('SSR 完整渲染 banner / composer / files / splitterGrip 与水平分隔条标准 ARIA 属性', () => {
    const rendered = render(WorkingCopySplit, {
      props: {
        banner: createSsrTestSnippet('<div data-testid="mock-banner">Banner Ready</div>'),
        composer: createSsrTestSnippet(
          '<div data-testid="mock-composer">Composer Panel</div>',
        ),
        files: createSsrTestSnippet('<div data-testid="mock-files">Changed Files</div>'),
        splitterGrip: createSsrTestSnippet('<span data-testid="mock-grip">grip</span>'),
        ratio: 0.36,
      },
    });

    expect(rendered.body).toContain('Banner Ready');
    expect(rendered.body).toContain('Composer Panel');
    expect(rendered.body).toContain('Changed Files');
    expect(rendered.body).toContain('data-testid="mock-grip"');
    expect(rendered.body).toContain('--working-copy-composer-ratio: 0.36;');

    const splitterTag = extractTagByTestId(rendered.body, 'working-copy-splitter');
    expect(splitterTag).toContain('role="separator"');
    expect(splitterTag).toContain('aria-orientation="horizontal"');
    expect(splitterTag).toContain('aria-valuenow="36"');
    expect(splitterTag).toContain('aria-valuemin="15"');
    expect(splitterTag).toContain('aria-valuemax="75"');
    expect(splitterTag).toContain('tabindex="0"');

    // 默认省略可选 banner / splitterGrip / ratio 时使用默认 0.28，且越界 ratio 自动钳位
    const defaultRendered = render(WorkingCopySplit, {
      props: {
        composer: createSsrTestSnippet('<div>Composer Only</div>'),
        files: createSsrTestSnippet('<div>Files Only</div>'),
      },
    });
    expect(defaultRendered.body).not.toContain('data-testid="working-copy-banner-slot"');
    const defaultSplitterTag = extractTagByTestId(
      defaultRendered.body,
      'working-copy-splitter',
    );
    expect(defaultSplitterTag).toContain('aria-valuenow="28"');

    const clampedHigh = render(WorkingCopySplit, {
      props: {
        composer: createSsrTestSnippet('<div>C</div>'),
        files: createSsrTestSnippet('<div>F</div>'),
        ratio: 0.99,
      },
    });
    expect(extractTagByTestId(clampedHigh.body, 'working-copy-splitter')).toContain(
      'aria-valuenow="75"',
    );
  });

  it('上下拖动控制器支持平滑更新、pointerId 隔离、合法释放全部监听与 layoutStore 落盘联动', async () => {
    const mem = createInMemoryLayoutAdapter();
    const store = createLayoutStore({ adapter: mem.adapter });
    await store.loadForRepo('repo-split');

    const mockWindow = createMockWindowEventTarget();
    const capturedIds: number[] = [];
    const releasedIds: number[] = [];
    const ratioChanges: number[] = [];
    const ratioCommits: number[] = [];
    const dragStates: boolean[] = [];

    const controller = createWorkingCopySplitDragController({
      getCurrentRatio: () => store.layout.workingCopyComposerRatio,
      getContainerHeight: () => 500,
      getMinComposerHeight: () => 130,
      getMinFilesHeight: () => 120,
      getWindowTarget: () => mockWindow.target,
      getCaptureElement: () => ({
        setPointerCapture(id) {
          capturedIds.push(id);
        },
        releasePointerCapture(id) {
          releasedIds.push(id);
        },
      }),
      onDraggingChange: (dragging) => dragStates.push(dragging),
      onRatioChange: (next) => {
        ratioChanges.push(next);
        store.setWorkingCopyComposerRatio(next);
      },
      onCommitRatio: (finalRatio) => {
        ratioCommits.push(finalRatio);
        store.setWorkingCopyComposerRatio(finalRatio, { commit: true });
      },
    });

    // 非左键点击被忽略且不注册全局监听
    expect(controller.start({ pointerId: 1, clientY: 100, button: 2 })).toBe(false);
    expect(mockWindow.listenerCount()).toBe(0);

    // 开始主按键拖拽（初始 0.28，容器高 500px，向下拖 +110px -> +0.22 -> 0.50）
    let prevented = false;
    expect(
      controller.start({
        pointerId: 7,
        clientY: 100,
        button: 0,
        preventDefault: () => {
          prevented = true;
        },
      }),
    ).toBe(true);
    expect(prevented).toBe(true);
    expect(controller.isDragging).toBe(true);
    expect(capturedIds).toEqual([7]);
    expect(mockWindow.listenerCount()).toBe(4);

    // 其他 pointerId 的移动事件必须忽略
    mockWindow.dispatch('pointermove', { pointerId: 99, clientY: 400 });
    expect(ratioChanges).toHaveLength(0);

    // 匹配 pointerId 平滑拖动过程中仅更新内存不刷盘
    mockWindow.dispatch('pointermove', { pointerId: 7, clientY: 150 });
    mockWindow.dispatch('pointermove', { pointerId: 7, clientY: 210 });
    expect(ratioChanges).toHaveLength(2);
    expect(ratioChanges[0]).toBeCloseTo(0.38, 6);
    expect(ratioChanges[1]).toBeCloseTo(0.5, 6);
    expect(mem.savedLayouts).toHaveLength(0);

    // 松开后提交最终值、释放 pointerCapture 且全局监听清零
    mockWindow.dispatch('pointerup', { pointerId: 7, clientY: 210 });
    await store.flush();
    expect(controller.isDragging).toBe(false);
    expect(releasedIds).toEqual([7]);
    expect(mockWindow.listenerCount()).toBe(0);
    expect(ratioCommits).toHaveLength(1);
    expect(ratioCommits[0]).toBeCloseTo(0.5, 6);
    expect(mem.savedLayouts).toHaveLength(1);
    expect(mem.savedLayouts[0]?.workingCopyComposerRatio).toBeCloseTo(0.5, 6);
    expect(dragStates).toEqual([true, false]);

    // 无位移的单击（pointerdown 后原位 pointerup）不误触保存（避免双击重置前产生冗余写）
    controller.start({ pointerId: 8, clientY: 210, button: 0 });
    mockWindow.dispatch('pointerup', { pointerId: 8, clientY: 210 });
    expect(ratioCommits).toHaveLength(1);
    expect(mockWindow.listenerCount()).toBe(0);

    // 拖拽途中触发 pointercancel / blur / dispose 时取消会话、解绑全部监听且绝不触发 onCommitRatio（P0-04）
    const cancelReasons: WorkingCopyDragCancelReason[] = [];
    const guardedController = createWorkingCopySplitDragController({
      getCurrentRatio: () => store.layout.workingCopyComposerRatio,
      getContainerHeight: () => 500,
      getMinComposerHeight: () => 130,
      getMinFilesHeight: () => 120,
      getScope: () => ({ repoId: 'repo-split', selectionGeneration: 1 }),
      getWindowTarget: () => mockWindow.target,
      onCommitRatio: (finalRatio) => {
        ratioCommits.push(finalRatio);
      },
      onCancelDrag: (reason) => {
        cancelReasons.push(reason);
      },
    });

    guardedController.start({ pointerId: 9, clientY: 210, button: 0 });
    mockWindow.dispatch('pointermove', { pointerId: 9, clientY: 160 });
    mockWindow.dispatch('pointercancel', { pointerId: 9, clientY: 160 });
    expect(guardedController.isDragging).toBe(false);
    expect(mockWindow.listenerCount()).toBe(0);
    expect(ratioCommits).toHaveLength(1);
    expect(cancelReasons).toEqual(['pointercancel']);

    guardedController.start({ pointerId: 10, clientY: 160, button: 0 });
    mockWindow.dispatch('pointermove', { pointerId: 10, clientY: 220 });
    mockWindow.dispatch('blur', {});
    expect(guardedController.isDragging).toBe(false);
    expect(mockWindow.listenerCount()).toBe(0);
    expect(ratioCommits).toHaveLength(1);
    expect(cancelReasons).toEqual(['pointercancel', 'blur']);

    guardedController.start({ pointerId: 11, clientY: 160, button: 0 });
    expect(mockWindow.listenerCount()).toBe(4);
    guardedController.dispose();
    expect(guardedController.isDragging).toBe(false);
    expect(mockWindow.listenerCount()).toBe(0);
    expect(cancelReasons).toEqual(['pointercancel', 'blur', 'dispose']);

    // 指针位移辅助函数与扣除分隔条高度钳位校验（P1-06）
    expect(computeComposerRatioFromPointerDelta(0.28, -999, 500, 130, 120)).toBeCloseTo(
      130 / 500,
      6,
    );
    expect(computeComposerRatioFromPointerDelta(0.28, 999, 500, 130, 120)).toBe(0.75);

    const bounds300 = resolveComposerRatioBounds(300, 130, 120, 6);
    expect(bounds300.availableHeight).toBe(294);
    expect(bounds300.isInsufficientHeight).toBe(false);
    expect(clampComposerRatio(0.75, 300, 130, 120, 6)).toBeCloseTo((294 - 120) / 294, 6);

    const boundsCramped = resolveComposerRatioBounds(200, 130, 120, 6);
    expect(boundsCramped.isInsufficientHeight).toBe(true);
  });

  it('跨仓拖动与失焦取消拦截（P0-04）：水平与垂直分隔线拖动期间切仓绝不污染新仓库', async () => {
    const mem = createInMemoryLayoutAdapter();
    mem.seed({
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-a',
      workingCopyComposerRatio: 0.32,
      sidebarRatio: 0.2,
      middleRatio: 0.45,
      rightRatio: 0.35,
    });
    mem.seed({
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-b',
      workingCopyComposerRatio: 0.52,
      sidebarRatio: 0.26,
      middleRatio: 0.44,
      rightRatio: 0.3,
    });

    const store = createLayoutStore({ adapter: mem.adapter });
    await store.loadForRepo('repo-a');
    let activeRepoScope: WorkingCopyDragScope = { repoId: 'repo-a', selectionGeneration: 1 };

    const mockWindow = createMockWindowEventTarget();
    const horizontalCancelReasons: WorkingCopyDragCancelReason[] = [];
    const horizontalCommits: Array<{ repoId: string | null; ratio: number }> = [];

    const hController = createWorkingCopySplitDragController({
      getCurrentRatio: () => store.layout.workingCopyComposerRatio,
      getContainerHeight: () => 600,
      getMinComposerHeight: () => 130,
      getMinFilesHeight: () => 120,
      getScope: () => activeRepoScope,
      getWindowTarget: () => mockWindow.target,
      onRatioChange: (next, session) => {
        if (session && session.repoId === store.activeRepoId) {
          store.setWorkingCopyComposerRatio(next);
        }
      },
      onCommitRatio: (finalRatio, session) => {
        horizontalCommits.push({ repoId: session?.repoId ?? null, ratio: finalRatio });
        if (session && session.repoId === store.activeRepoId) {
          store.setWorkingCopyComposerRatio(finalRatio, { commit: true });
        }
      },
      onCancelDrag: (reason) => {
        horizontalCancelReasons.push(reason);
      },
    });

    // 1. 在 Repo A (ratio=0.32) 启动拖动，未松手时切换到 Repo B (ratio=0.52)
    expect(hController.start({ pointerId: 21, clientY: 100, button: 0 })).toBe(true);
    await store.loadForRepo('repo-b');
    activeRepoScope = { repoId: 'repo-b', selectionGeneration: 2 };

    // 2. 继续触发旧 pointerId=21 的移动与松手：必须立即以 repo_switch 取消，绝不污染 Repo B
    mockWindow.dispatch('pointermove', { pointerId: 21, clientY: 160 });
    mockWindow.dispatch('pointerup', { pointerId: 21, clientY: 160 });
    await store.flush();

    expect(hController.isDragging).toBe(false);
    expect(mockWindow.listenerCount()).toBe(0);
    expect(horizontalCancelReasons).toEqual(['repo_switch']);
    expect(horizontalCommits).toHaveLength(0);
    expect(store.activeRepoId).toBe('repo-b');
    expect(store.layout.workingCopyComposerRatio).toBeCloseTo(0.52, 6);
    expect(mem.storage.get('main::repo-b')?.workingCopyComposerRatio).toBeCloseTo(0.52, 6);

    // 3. 垂直三栏分隔线同样验证跨仓取消与 blur 取消
    const verticalCancels: WorkingCopyDragCancelReason[] = [];
    const verticalCommits: VerticalDragSessionMeta[] = [];
    const vController = createVerticalSplitterDragController({
      getScope: () => activeRepoScope,
      getViewportWidth: () => 1280,
      getWindowTarget: () => mockWindow.target,
      onDragDelta: (splitter, deltaX, viewportW) => {
        store.dragVerticalSplitter(splitter, deltaX, viewportW);
      },
      onCommit: (session) => {
        verticalCommits.push(session);
        void store.commitLayout({ expectedRepoId: session.repoId });
      },
      onCancel: (reason) => {
        verticalCancels.push(reason);
      },
    });

    expect(vController.start('left-center', { pointerId: 31, clientX: 300, button: 0 })).toBe(true);
    await store.loadForRepo('repo-a');
    activeRepoScope = { repoId: 'repo-a', selectionGeneration: 3 };
    mockWindow.dispatch('pointermove', { pointerId: 31, clientX: 380 });
    mockWindow.dispatch('pointerup', { pointerId: 31, clientX: 380 });
    await store.flush();

    expect(vController.activeSplitter).toBeNull();
    expect(mockWindow.listenerCount()).toBe(0);
    expect(verticalCancels).toEqual(['repo_switch']);
    expect(verticalCommits).toHaveLength(0);
    expect(store.layout.sidebarRatio).toBeCloseTo(0.2, 6);

    // blur 取消垂直拖动且不提交
    expect(vController.start('center-right', { pointerId: 32, clientX: 800, button: 0 })).toBe(true);
    mockWindow.dispatch('blur', {});
    expect(vController.activeSplitter).toBeNull();
    expect(mockWindow.listenerCount()).toBe(0);
    expect(verticalCancels).toEqual(['repo_switch', 'blur']);
    expect(verticalCommits).toHaveLength(0);
  });

  it('实时 viewportWidth 保存与恢复无 80px 失真（误差 <= 1px）且宽屏 ARIA 约束合法（P0-02 / P2-01）', async () => {
    const mem = createInMemoryLayoutAdapter();
    // 原始持久化快照宽度为 1280px
    mem.seed({
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-viewport',
      width: 1280,
    });

    const store1 = createLayoutStore({ adapter: mem.adapter });
    await store1.loadForRepo('repo-viewport');

    // 窗口放大至实时 1920px 宽屏后，将左栏向左拖到最小列宽 160px
    store1.setViewportWidth(1920);
    store1.dragVerticalSplitter('left-center', -500, 1920);
    expect(store1.columnWidths.sidebarWidth).toBe(MIN_SIDEBAR_WIDTH);
    expect(store1.layout.width).toBe(1920);

    // P2-01：宽屏下左栏 160 / 1918 ≈ 8%，ARIA valueMin 必须 <= valueNow <= valueMax
    const leftAria = computeVerticalSplitterAriaBounds(store1.layout, 'left-center', 1920);
    expect(leftAria.valueMin).toBeLessThanOrEqual(leftAria.valueNow);
    expect(leftAria.valueNow).toBeLessThanOrEqual(leftAria.valueMax);

    await store1.commitLayout();
    await store1.flush();

    // 重新从持久化存储加载到全新 Store 实例，验证恢复后的左栏宽度误差严格 <= 1px（绝不失真为 240px）
    const store2 = createLayoutStore({
      adapter: mem.adapter,
      initialViewportWidth: 1920,
    });
    await store2.loadForRepo('repo-viewport');
    expect(Math.abs(store2.columnWidths.sidebarWidth - MIN_SIDEBAR_WIDTH)).toBeLessThanOrEqual(1);
    expect(store2.layout.width).toBe(1920);
    expect(
      store2.columnWidths.sidebarWidth +
        store2.columnWidths.middleWidth +
        store2.columnWidths.rightWidth +
        store2.columnWidths.splitterWidth,
    ).toBe(1920);
  });

  it('键盘 ArrowUp/ArrowDown/Home/End 步进钳位、忽略修饰键，且双击重置为 0.28 并提交', async () => {
    const keyOpts = {
      step: 0.02,
      containerHeight: 600,
      minComposerHeight: 130,
      minFilesHeight: 120,
    };

    expect(resolveSplitterKeyRatio(0.28, { key: 'ArrowDown' }, keyOpts)).toBeCloseTo(
      0.3,
      6,
    );
    expect(resolveSplitterKeyRatio(0.28, { key: 'ArrowUp' }, keyOpts)).toBeCloseTo(
      0.26,
      6,
    );
    expect(resolveSplitterKeyRatio(0.4, { key: 'Home' }, keyOpts)).toBeCloseTo(
      130 / 600,
      6,
    );
    expect(resolveSplitterKeyRatio(0.4, { key: 'End' }, keyOpts)).toBe(0.75);

    // 带系统修饰键或非导航按键不拦截
    expect(
      resolveSplitterKeyRatio(0.28, { key: 'ArrowDown', metaKey: true }, keyOpts),
    ).toBeNull();
    expect(
      resolveSplitterKeyRatio(0.28, { key: 'ArrowUp', ctrlKey: true }, keyOpts),
    ).toBeNull();
    expect(
      resolveSplitterKeyRatio(0.28, { key: 'ArrowDown', altKey: true }, keyOpts),
    ).toBeNull();
    expect(resolveSplitterKeyRatio(0.28, { key: 'Enter' }, keyOpts)).toBeNull();

    // 验证组件双击重置逻辑源码契约（重置为 0.28 且同时调用 onRatioChange 与 onCommitRatio）
    const splitSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/WorkingCopySplit.svelte'),
      'utf8',
    );
    expect(splitSource).toContain('ondblclick={handleDoubleClick}');
    expect(splitSource).toContain('onRatioChange?.(DEFAULT_COMPOSER_RATIO)');
    expect(splitSource).toContain('onCommitRatio?.(DEFAULT_COMPOSER_RATIO)');

    // 联动 layoutStore.resetWorkingCopyComposerRatio 恢复 0.28 并落盘
    const mem = createInMemoryLayoutAdapter();
    const store = createLayoutStore({ adapter: mem.adapter });
    await store.loadForRepo('repo-dblclick');
    store.setWorkingCopyComposerRatio(0.55, { commit: true });
    await store.flush();
    expect(store.layout.workingCopyComposerRatio).toBeCloseTo(0.55, 6);

    store.resetWorkingCopyComposerRatio({ commit: true });
    await store.flush();
    expect(store.layout.workingCopyComposerRatio).toBe(0.28);
    expect(mem.savedLayouts[mem.savedLayouts.length - 1]?.workingCopyComposerRatio).toBe(
      0.28,
    );
  });
});

describe('10F.1 切仓回切隔离（Repo A ↔ Repo B）、窗口类型隔离与重启恢复 round-trip', () => {
  it('Repo A 与 Repo B 各自独立维护三栏/上下比例与窗口边界，反复切换绝不串值', async () => {
    const mem = createInMemoryLayoutAdapter();
    const store = createLayoutStore({ adapter: mem.adapter });

    // 配置 Repo A
    await store.loadForRepo('repo-a');
    store.setWindowBounds({ x: 80, y: 60, width: 1400, height: 860 });
    store.setColumnRatios(0.22, 0.46, 0.32);
    store.setWorkingCopyComposerRatio(0.42, { commit: true });
    await store.flush();

    // 切到 Repo B 并配置截然不同的布局
    await store.loadForRepo('repo-b');
    expect(store.activeRepoId).toBe('repo-b');
    expect(store.layout.sidebarRatio).toBeCloseTo(DEFAULT_MAIN_LAYOUT.sidebarRatio, 6);
    expect(store.layout.workingCopyComposerRatio).toBe(0.28);

    store.setWindowBounds({ x: 240, y: 120, width: 1120, height: 700 });
    store.setColumnRatios(0.3, 0.4, 0.3);
    store.setWorkingCopyComposerRatio(0.2, { commit: true });
    await store.flush();

    // 回切 Repo A：必须精确还原 Repo A，绝不串入 Repo B 的任何字段
    await store.loadForRepo('repo-a');
    expect(store.activeRepoId).toBe('repo-a');
    expect(store.layout.x).toBe(80);
    expect(store.layout.y).toBe(60);
    expect(store.layout.width).toBe(1400);
    expect(store.layout.height).toBe(860);
    expect(store.layout.sidebarRatio).toBeCloseTo(0.22, 6);
    expect(store.layout.middleRatio).toBeCloseTo(0.46, 6);
    expect(store.layout.rightRatio).toBeCloseTo(0.32, 6);
    expect(store.layout.workingCopyComposerRatio).toBeCloseTo(0.42, 6);

    // 再次回切 Repo B 验证对称独立性
    await store.loadForRepo('repo-b');
    expect(store.layout.width).toBe(1120);
    expect(store.layout.sidebarRatio).toBeCloseTo(0.3, 6);
    expect(store.layout.workingCopyComposerRatio).toBeCloseTo(0.2, 6);

    // 同一仓库下 main 与 bookmarks 窗口类型同样严格隔离
    await store.loadForRepo('repo-a', { windowKind: 'bookmarks' });
    expect(store.windowKind).toBe('bookmarks');
    expect(store.layout.width).toBe(DEFAULT_MAIN_LAYOUT.width);
    expect(store.getCachedLayout('repo-a', 'main')?.width).toBe(1400);
    expect(store.getCachedLayout('repo-b', 'main')?.width).toBe(1120);
  });

  it('切仓时旧仓未手动提交的本地拖动更改自动落盘，且不影响新仓布局', async () => {
    const mem = createInMemoryLayoutAdapter();
    const store = createLayoutStore({ adapter: mem.adapter });

    await store.loadForRepo('repo-alpha');
    store.dragVerticalSplitter('left-center', 50, 1280);
    const expectedAlphaSidebar = store.layout.sidebarWidth;
    expect(store.isDirty).toBe(true);
    expect(mem.savedLayouts).toHaveLength(0);

    // 直接切仓到 repo-beta，旧仓应自动落盘且新仓保持干净默认
    await store.loadForRepo('repo-beta');
    await store.flush();
    expect(store.activeRepoId).toBe('repo-beta');
    expect(store.layout.sidebarRatio).toBeCloseTo(DEFAULT_MAIN_LAYOUT.sidebarRatio, 6);
    expect(mem.savedLayouts.some((item) => item.repoId === 'repo-alpha')).toBe(true);

    // 回切 repo-alpha 恢复拖动后的宽度
    await store.loadForRepo('repo-alpha');
    expect(store.layout.sidebarWidth).toBe(expectedAlphaSidebar);
  });

  it('重启恢复 round-trip：跨全新 Store 实例与默认 IPC 适配器精确还原（误差 <= 1px）', async () => {
    const persistedByIpc = new Map<string, LayoutSnapshot>();
    const invokedCommands: string[] = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        invokedCommands.push(command);
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          const layoutArg = args?.layout as LayoutSnapshot;
          persistedByIpc.set(`${layoutArg.windowKind}::${layoutArg.repoId ?? 'null'}`, {
            ...layoutArg,
          });
          const empty: unknown = undefined;
          return empty as T;
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepo = (args?.repoId as string | null | undefined) ?? null;
          const reqKind = (args?.windowKind as WindowKind | undefined) ?? 'main';
          const found = persistedByIpc.get(`${reqKind}::${reqRepo ?? 'null'}`);
          const res: unknown = found
            ? { ...found }
            : { ...DEFAULT_MAIN_LAYOUT, repoId: reqRepo, windowKind: reqKind };
          return res as T;
        }
        throw new Error(`Unexpected IPC command in 10F.1 test: ${command}`);
      },
    });

    const primaryDisplay: DisplayRect = {
      displayId: 'display-main',
      x: 0,
      y: 0,
      width: 1920,
      height: 1080,
      scaleFactor: 2,
      isPrimary: true,
    };

    // 会话 1：调整窗口位置尺寸、三栏与上下分隔比例后落盘
    const session1 = createLayoutStore({
      adapter: createDefaultLayoutPersistenceAdapter(),
    });
    await session1.loadForRepo('repo-restart', { displays: [primaryDisplay] });
    session1.setWindowBounds(
      { displayId: 'display-main', x: 142.4, y: 88.6, width: 1360.2, height: 820.4 },
      { displays: [primaryDisplay] },
    );
    session1.setColumnRatios(0.21, 0.45, 0.34);
    session1.setWorkingCopyComposerRatio(0.39, { commit: true });
    await session1.flush();

    expect(invokedCommands).toContain(IPC_COMMANDS.LAYOUT_LOAD);
    expect(invokedCommands).toContain(IPC_COMMANDS.LAYOUT_SAVE);

    // 会话 2：模拟进程重启，使用全新 Store 从同一 IPC 后端恢复
    const session2 = createLayoutStore({
      adapter: createDefaultLayoutPersistenceAdapter(),
    });
    await session2.loadForRepo('repo-restart', {
      displays: [primaryDisplay],
      sourceScaleFactor: 2,
    });

    expect(Math.abs(session2.layout.x - 142.4)).toBeLessThanOrEqual(1);
    expect(Math.abs(session2.layout.y - 88.6)).toBeLessThanOrEqual(1);
    expect(Math.abs(session2.layout.width - 1360.2)).toBeLessThanOrEqual(1);
    expect(Math.abs(session2.layout.height - 820.4)).toBeLessThanOrEqual(1);
    expect(session2.layout.displayId).toBe('display-main');
    expect(session2.layout.sidebarRatio).toBeCloseTo(0.21, 6);
    expect(session2.layout.middleRatio).toBeCloseTo(0.45, 6);
    expect(session2.layout.rightRatio).toBeCloseTo(0.34, 6);
    expect(session2.layout.workingCopyComposerRatio).toBeCloseTo(0.39, 6);

    // 非 Tauri 浏览器预览模式（无自定义 transport）：默认适配器安全降级内存存储不抛错
    setIpcTransportAdapter(null);
    const previewAdapter = createDefaultLayoutPersistenceAdapter();
    const previewSaved: LayoutSnapshot = {
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-preview',
      workingCopyComposerRatio: 0.44,
    };
    await expect(previewAdapter.save(previewSaved)).resolves.toBeUndefined();
    const previewLoaded = await previewAdapter.load('repo-preview', 'main');
    expect(previewLoaded.workingCopyComposerRatio).toBeCloseTo(0.44, 6);
  });
});

describe('10F.1 多屏缩放、拔屏与离屏回收（a13）', () => {
  const primaryDisplay: DisplayRect = {
    displayId: 'disp-primary',
    x: 0,
    y: 0,
    width: 1920,
    height: 1080,
    scaleFactor: 1,
    isPrimary: true,
  };

  const leftRetinaDisplay: DisplayRect = {
    displayId: 'disp-left-retina',
    x: -1728,
    y: 0,
    width: 1728,
    height: 1117,
    scaleFactor: 2,
    isPrimary: false,
  };

  it('同屏同缩放（含负坐标左副屏）原样保持，逻辑像素取整误差 <= 1px', () => {
    const snap: LayoutSnapshot = {
      ...DEFAULT_MAIN_LAYOUT,
      displayId: 'disp-left-retina',
      x: -1580.4,
      y: 96.3,
      width: 1280.2,
      height: 800.4,
    };
    const clamped = clampWindowToVisibleDisplays(
      snap,
      [primaryDisplay, leftRetinaDisplay],
      { sourceScaleFactor: 2 },
    );

    expect(clamped.displayId).toBe('disp-left-retina');
    expect(Math.abs(clamped.x - snap.x)).toBeLessThanOrEqual(1);
    expect(Math.abs(clamped.y - snap.y)).toBeLessThanOrEqual(1);
    expect(Math.abs(clamped.width - snap.width)).toBeLessThanOrEqual(1);
    expect(Math.abs(clamped.height - snap.height)).toBeLessThanOrEqual(1);
  });

  it('拔屏（原 displayId 消失）自动回收到主可见屏或首个可见屏并保证标题栏可操作', () => {
    const onUnpluggedMonitor: LayoutSnapshot = {
      ...DEFAULT_MAIN_LAYOUT,
      displayId: 'disp-external-4k',
      x: 2400,
      y: 120,
      width: 1280,
      height: 800,
    };

    // 仅剩主屏与另一块副屏 -> 优先回收到 isPrimary: true 的主屏
    const recoveredPrimary = clampWindowToVisibleDisplays(onUnpluggedMonitor, [
      leftRetinaDisplay,
      primaryDisplay,
    ]);
    expect(recoveredPrimary.displayId).toBe('disp-primary');
    expect(recoveredPrimary.x).toBeGreaterThanOrEqual(primaryDisplay.x);
    expect(recoveredPrimary.y).toBeGreaterThanOrEqual(primaryDisplay.y);
    expect(recoveredPrimary.x + recoveredPrimary.width).toBeLessThanOrEqual(
      primaryDisplay.x + primaryDisplay.width,
    );
    expect(recoveredPrimary.y + recoveredPrimary.height).toBeLessThanOrEqual(
      primaryDisplay.y + primaryDisplay.height,
    );

    // 若可见屏均未标注 isPrimary，则回收到首个可见屏
    const noPrimaryDisplays: DisplayRect[] = [
      {
        displayId: 'disp-first',
        x: 100,
        y: 50,
        width: 1440,
        height: 900,
        scaleFactor: 1,
      },
      {
        displayId: 'disp-second',
        x: 1540,
        y: 50,
        width: 1920,
        height: 1080,
        scaleFactor: 1,
      },
    ];
    const recoveredFirst = clampWindowToVisibleDisplays(
      onUnpluggedMonitor,
      noPrimaryDisplays,
    );
    expect(recoveredFirst.displayId).toBe('disp-first');
    expect(recoveredFirst.x).toBeGreaterThanOrEqual(100);
    expect(recoveredFirst.y).toBeGreaterThanOrEqual(50);
  });

  it('离屏坐标与标题栏藏出上边界时自动回收到可见屏且保证标题栏宽 >= 200、高 >= 48 可操作', () => {
    // 1. 彻底离屏坐标
    const offscreen: LayoutSnapshot = {
      ...DEFAULT_MAIN_LAYOUT,
      displayId: 'disp-primary',
      x: 8800,
      y: -4000,
      width: 1280,
      height: 800,
    };
    const recOffscreen = clampWindowToVisibleDisplays(offscreen, [primaryDisplay]);
    expect(recOffscreen.displayId).toBe('disp-primary');
    expect(recOffscreen.x).toBeGreaterThanOrEqual(0);
    expect(recOffscreen.y).toBeGreaterThanOrEqual(0);
    expect(recOffscreen.x + recOffscreen.width).toBeLessThanOrEqual(primaryDisplay.width);
    expect(recOffscreen.y + recOffscreen.height).toBeLessThanOrEqual(
      primaryDisplay.height,
    );

    // 2. 标题栏顶出屏幕上边缘（y = -120）
    const hiddenTitlebar: LayoutSnapshot = {
      ...DEFAULT_MAIN_LAYOUT,
      displayId: 'disp-primary',
      x: 180,
      y: -120,
      width: 1200,
      height: 760,
    };
    const recTitlebar = clampWindowToVisibleDisplays(hiddenTitlebar, [primaryDisplay]);
    expect(recTitlebar.y).toBeGreaterThanOrEqual(primaryDisplay.y);
    const visibleTitlebarWidth =
      Math.min(recTitlebar.x + recTitlebar.width, primaryDisplay.x + primaryDisplay.width) -
      Math.max(recTitlebar.x, primaryDisplay.x);
    const visibleTitlebarHeight =
      Math.min(
        recTitlebar.y + MIN_VISIBLE_TITLEBAR_HEIGHT,
        primaryDisplay.y + primaryDisplay.height,
      ) - Math.max(recTitlebar.y, primaryDisplay.y);
    expect(visibleTitlebarWidth).toBeGreaterThanOrEqual(MIN_VISIBLE_TITLEBAR_WIDTH);
    expect(visibleTitlebarHeight).toBeGreaterThanOrEqual(MIN_VISIBLE_TITLEBAR_HEIGHT);
  });

  it('不同 scaleFactor 下安全换算且守住最小窗口边界与目标屏上限；空 displays 不崩溃', async () => {
    const scaledDown = clampWindowToVisibleDisplays(
      {
        ...DEFAULT_MAIN_LAYOUT,
        displayId: 'disp-hidpi',
        x: 200,
        y: 120,
        width: 1280,
        height: 800,
      },
      [
        {
          displayId: 'disp-hidpi',
          x: 0,
          y: 0,
          width: 1440,
          height: 900,
          scaleFactor: 2,
          isPrimary: true,
        },
      ],
      { sourceScaleFactor: 1 },
    );
    expect(scaledDown.width).toBeGreaterThanOrEqual(MIN_WINDOW_WIDTH);
    expect(scaledDown.height).toBeGreaterThanOrEqual(MIN_WINDOW_HEIGHT);
    expect(scaledDown.width).toBeLessThanOrEqual(1440);
    expect(scaledDown.height).toBeLessThanOrEqual(900);
    expect(scaledDown.x + scaledDown.width).toBeLessThanOrEqual(1440);
    expect(scaledDown.y + scaledDown.height).toBeLessThanOrEqual(900);

    const scaledUp = clampWindowToVisibleDisplays(
      {
        ...DEFAULT_MAIN_LAYOUT,
        displayId: 'disp-125',
        x: 100,
        y: 80,
        width: 1100,
        height: 680,
      },
      [
        {
          displayId: 'disp-125',
          x: 0,
          y: 0,
          width: 1536,
          height: 864,
          scaleFactor: 1.25,
          isPrimary: true,
        },
      ],
      { sourceScaleFactor: 1.5 },
    );
    expect(scaledUp.width).toBe(1320);
    expect(scaledUp.height).toBe(816);
    expect(scaledUp.x + scaledUp.width).toBeLessThanOrEqual(1536);
    expect(scaledUp.y + scaledUp.height).toBeLessThanOrEqual(864);

    // 空 displays 数组不崩溃且返回合法净化快照
    const emptyRes = clampWindowToVisibleDisplays(
      { ...DEFAULT_MAIN_LAYOUT, width: 300, height: 200 },
      [],
      { sourceScaleFactor: Number.NaN },
    );
    expect(emptyRes.width).toBe(MIN_WINDOW_WIDTH);
    expect(emptyRes.height).toBe(MIN_WINDOW_HEIGHT);

    // Store.applyDisplays 响应拔屏并支持可选落盘
    const mem = createInMemoryLayoutAdapter();
    const store = createLayoutStore({ adapter: mem.adapter });
    await store.loadForRepo('repo-displays');
    store.setWindowBounds({
      displayId: 'disp-gone',
      x: 3200,
      y: 200,
      width: 1200,
      height: 760,
    });
    store.applyDisplays([primaryDisplay], { commit: true });
    await store.flush();
    expect(store.layout.displayId).toBe('disp-primary');
    expect(store.layout.x).toBeGreaterThanOrEqual(0);
    expect(store.layout.x + store.layout.width).toBeLessThanOrEqual(primaryDisplay.width);
    expect(mem.savedLayouts).toHaveLength(1);
  });
});

describe('10F.1 坏值净化与安全回退（sanitizeLayoutSnapshot）', () => {
  it('合法默认布局无告警；null/undefined 与各类坏值均安全净化或回退且三栏比例和严格为 1.0', () => {
    const clean = sanitizeLayoutSnapshot(DEFAULT_MAIN_LAYOUT);
    expect(clean.hadInvalidValues).toBe(false);
    expect(clean.reasons).toEqual([]);
    expect(
      Math.abs(
        clean.snapshot.sidebarRatio +
          clean.snapshot.middleRatio +
          clean.snapshot.rightRatio -
          1.0,
      ),
    ).toBeLessThanOrEqual(1e-12);

    const fromNull = sanitizeLayoutSnapshot(null);
    expect(fromNull.hadInvalidValues).toBe(true);
    expect(fromNull.reasons.length).toBeGreaterThan(0);
    expect(fromNull.snapshot.width).toBe(DEFAULT_MAIN_LAYOUT.width);

    const fromUndefined = sanitizeLayoutSnapshot(undefined);
    expect(fromUndefined.hadInvalidValues).toBe(true);

    // 复合坏值：NaN / Infinity / 负尺寸 / 比例非法 / 上下比例越界
    const corrupted = sanitizeLayoutSnapshot({
      version: -1,
      x: Number.NaN,
      y: Number.POSITIVE_INFINITY,
      width: -400,
      height: Number.NEGATIVE_INFINITY,
      sidebarWidth: 40,
      rightPanelWidth: -20,
      sidebarRatio: Number.NaN,
      middleRatio: -0.5,
      rightRatio: Number.POSITIVE_INFINITY,
      workingCopyComposerRatio: Number.NaN,
    });
    expect(corrupted.hadInvalidValues).toBe(true);
    expect(corrupted.reasons.length).toBeGreaterThanOrEqual(6);
    expect(corrupted.snapshot.version).toBe(1);
    expect(Number.isFinite(corrupted.snapshot.x)).toBe(true);
    expect(Number.isFinite(corrupted.snapshot.y)).toBe(true);
    expect(corrupted.snapshot.width).toBeGreaterThanOrEqual(MIN_WINDOW_WIDTH);
    expect(corrupted.snapshot.height).toBeGreaterThanOrEqual(MIN_WINDOW_HEIGHT);
    expect(corrupted.snapshot.sidebarWidth).toBeGreaterThanOrEqual(MIN_SIDEBAR_WIDTH);
    expect(corrupted.snapshot.rightPanelWidth).toBeGreaterThanOrEqual(
      MIN_RIGHT_PANEL_WIDTH,
    );
    expect(corrupted.snapshot.workingCopyComposerRatio).toBe(
      DEFAULT_WORKING_COPY_COMPOSER_RATIO,
    );
    expect(
      Math.abs(
        corrupted.snapshot.sidebarRatio +
          corrupted.snapshot.middleRatio +
          corrupted.snapshot.rightRatio -
          1.0,
      ),
    ).toBeLessThanOrEqual(1e-12);
    expect(() => resolveLayoutColumnWidths(corrupted.snapshot)).not.toThrow();

    // 比例和不为 1.0 且宽度小于最小尺寸 -> 归一化并钳位
    const badSumAndTiny = sanitizeLayoutSnapshot({
      width: 600,
      height: 300,
      sidebarRatio: 0.02,
      middleRatio: 0.9,
      rightRatio: 0.5,
      workingCopyComposerRatio: 0.95,
    });
    expect(badSumAndTiny.hadInvalidValues).toBe(true);
    expect(badSumAndTiny.snapshot.width).toBe(MIN_WINDOW_WIDTH);
    expect(badSumAndTiny.snapshot.height).toBe(MIN_WINDOW_HEIGHT);
    expect(badSumAndTiny.snapshot.workingCopyComposerRatio).toBe(
      WORKING_COPY_COMPOSER_MAX_RATIO,
    );
    const resolved = resolveLayoutColumnWidths(
      badSumAndTiny.snapshot,
      badSumAndTiny.snapshot.width,
    );
    expect(resolved.sidebarWidth).toBeGreaterThanOrEqual(MIN_SIDEBAR_WIDTH);
    expect(resolved.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(resolved.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(
      Math.abs(
        badSumAndTiny.snapshot.sidebarRatio +
          badSumAndTiny.snapshot.middleRatio +
          badSumAndTiny.snapshot.rightRatio -
          1.0,
      ),
    ).toBeLessThanOrEqual(1e-12);

    // 上下比例低于下限钳位到 0.15
    const lowComposer = sanitizeLayoutSnapshot({ workingCopyComposerRatio: 0.04 });
    expect(lowComposer.hadInvalidValues).toBe(true);
    expect(lowComposer.snapshot.workingCopyComposerRatio).toBe(
      WORKING_COPY_COMPOSER_MIN_RATIO,
    );
  });
});

describe('10F.1 末次写入胜出与过期 load/save 回调拦截（a13）', () => {
  it('切仓后旧仓 load 迟到返回或报错绝不覆盖新仓布局与错误状态', async () => {
    const loadA = createDeferred<LayoutSnapshot>();
    const loadB = createDeferred<LayoutSnapshot>();

    const adapter: LayoutPersistenceAdapter = {
      load(repoId, windowKind) {
        if (repoId === 'repo-a') {
          return loadA.promise;
        }
        if (repoId === 'repo-b') {
          return loadB.promise;
        }
        return Promise.resolve({ ...DEFAULT_MAIN_LAYOUT, repoId, windowKind });
      },
      async save() {},
    };

    const store = createLayoutStore({ adapter });
    const pA = store.loadForRepo('repo-a');
    expect(store.loadGeneration).toBe(1);
    const pB = store.loadForRepo('repo-b');
    expect(store.loadGeneration).toBe(2);

    loadB.resolve({
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-b',
      sidebarRatio: 0.27,
      middleRatio: 0.43,
      rightRatio: 0.3,
      workingCopyComposerRatio: 0.48,
    });
    await pB;
    expect(store.activeRepoId).toBe('repo-b');
    expect(store.isLoading).toBe(false);
    expect(store.layout.workingCopyComposerRatio).toBeCloseTo(0.48, 6);

    // repo-a 迟到返回绝不得覆盖 repo-b
    loadA.resolve({
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-a',
      sidebarRatio: 0.18,
      middleRatio: 0.52,
      rightRatio: 0.3,
      workingCopyComposerRatio: 0.2,
    });
    await pA;
    expect(store.activeRepoId).toBe('repo-b');
    expect(store.layout.workingCopyComposerRatio).toBeCloseTo(0.48, 6);
    expect(store.layout.sidebarRatio).toBeCloseTo(0.27, 6);
    expect(store.lastError).toBeNull();

    // 旧仓迟到抛错也绝不覆盖新仓错误状态
    const errOldLoad = createDeferred<LayoutSnapshot>();
    const fastNewLoad = createDeferred<LayoutSnapshot>();
    const store2 = createLayoutStore({
      adapter: {
        load(repoId) {
          return repoId === 'repo-old' ? errOldLoad.promise : fastNewLoad.promise;
        },
        async save() {},
      },
    });
    const pOld = store2.loadForRepo('repo-old');
    const pNew = store2.loadForRepo('repo-new');
    fastNewLoad.resolve({
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-new',
      workingCopyComposerRatio: 0.33,
    });
    await pNew;
    errOldLoad.reject({
      code: 'IoError',
      message: '旧仓磁盘读取超时',
      retryable: true,
      details: null,
    } satisfies CommandError);
    await pOld;
    expect(store2.activeRepoId).toBe('repo-new');
    expect(store2.lastError).toBeNull();
    expect(store2.layout.workingCopyComposerRatio).toBeCloseTo(0.33, 6);
  });

  it('同仓 load 在途期间发生本地较新编辑时，迟到 load 绝不回退用户本地改动', async () => {
    const slowLoad = createDeferred<LayoutSnapshot>();
    const store = createLayoutStore({
      adapter: {
        load() {
          return slowLoad.promise;
        },
        async save() {},
      },
    });

    const loadPromise = store.loadForRepo('repo-local-edit');
    expect(store.isLoading).toBe(true);

    // 在 load 尚未返回前用户已拖动了分隔线
    store.setWorkingCopyComposerRatio(0.61);
    store.setColumnRatios(0.25, 0.45, 0.3);
    expect(store.isDirty).toBe(true);

    // 旧 load 迟到返回旧值，绝不得覆盖本地新编辑
    slowLoad.resolve({
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-local-edit',
      sidebarRatio: 0.1875,
      middleRatio: 0.4375,
      rightRatio: 0.375,
      workingCopyComposerRatio: 0.22,
    });
    await loadPromise;

    expect(store.isLoading).toBe(false);
    expect(store.isDirty).toBe(true);
    expect(store.layout.workingCopyComposerRatio).toBeCloseTo(0.61, 6);
    expect(store.layout.sidebarRatio).toBeCloseTo(0.25, 6);
  });

  it('末次写入胜出与磁盘真值校验（P0-03）：单飞串行合并写、逆序完成保护与持久化重新读取一致', async () => {
    // 场景 1：同仓连续提交（0.35 -> 0.47 -> 0.58）由单飞队列严格按递增 writeSequence 串行合并，磁盘最终真值为 0.58
    const disk = new Map<string, LayoutSnapshot>();
    const save1 = createDeferred<void>();
    const save2 = createDeferred<void>();
    const observedSaves: Array<{ ratio: number; writeSequence: number | undefined }> = [];

    const diskAdapter: LayoutPersistenceAdapter = {
      async load(repoId, windowKind) {
        const stored = disk.get(`${windowKind}::${repoId ?? '__global__'}`);
        return stored
          ? { ...stored }
          : { ...DEFAULT_MAIN_LAYOUT, repoId, windowKind };
      },
      async save(layout) {
        const key = `${layout.windowKind}::${layout.repoId ?? '__global__'}`;
        const existingSeq = disk.get(key)?.writeSequence ?? 0;
        const incomingSeq = layout.writeSequence ?? 0;
        if (existingSeq > 0 && incomingSeq <= existingSeq) {
          const staleErr: CommandError = {
            code: 'StaleState',
            message: 'stale_write_sequence',
            retryable: false,
            details: {
              reason: 'stale_write_sequence',
              existingWriteSequence: existingSeq,
              incomingWriteSequence: incomingSeq,
            },
          };
          throw staleErr;
        }
        observedSaves.push({
          ratio: layout.workingCopyComposerRatio,
          writeSequence: layout.writeSequence,
        });
        const idx = observedSaves.length;
        if (idx === 1) {
          await save1.promise;
        } else if (idx === 2) {
          await save2.promise;
        }
        disk.set(key, { ...layout });
      },
    };

    const store = createLayoutStore({ adapter: diskAdapter });
    await store.loadForRepo('repo-race');

    store.setWorkingCopyComposerRatio(0.35, { commit: true });
    store.setWorkingCopyComposerRatio(0.47, { commit: true });
    store.setWorkingCopyComposerRatio(0.58, { commit: true });

    // 单飞串行：第 1 次尚未完成前，绝不会并发发出第 2 条写入
    expect(observedSaves).toHaveLength(1);
    expect(observedSaves[0]).toEqual({ ratio: 0.35, writeSequence: 1 });
    expect(store.isSaving).toBe(true);

    // 第 1 次完成后自动合并落盘最新值 0.58（跳过中间态 0.47），携带递增 writeSequence=2
    save1.resolve(undefined);
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(observedSaves).toHaveLength(2);
    expect(observedSaves[1]).toEqual({ ratio: 0.58, writeSequence: 2 });

    save2.resolve(undefined);
    await store.flush();

    expect(store.isSaving).toBe(false);
    expect(store.isDirty).toBe(false);
    expect(store.lastError).toBeNull();
    expect(store.layout.workingCopyComposerRatio).toBeCloseTo(0.58, 6);

    // 重新读取持久化存储与全新 Store，确认磁盘真值为最新 0.58（非仅前端内存态）
    expect(disk.get('main::repo-race')?.workingCopyComposerRatio).toBeCloseTo(0.58, 6);
    const reloadedStore = createLayoutStore({ adapter: diskAdapter });
    await reloadedStore.loadForRepo('repo-race');
    expect(reloadedStore.layout.workingCopyComposerRatio).toBeCloseTo(0.58, 6);
    expect(reloadedStore.getWriteSequence('repo-race')).toBe(2);

    // 场景 2：模拟两次成功保存逆序到达持久化层（新写入 seq=2 0.58 先成功落盘，旧写入 seq=1 0.35 晚到）
    // 持久化层强制单调 writeSequence 拦截，重新读取磁盘真值仍严格为 0.58
    const outOfOrderDisk = new Map<string, LayoutSnapshot>();
    const gateOld = createDeferred<void>();
    const gateNew = createDeferred<void>();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          const layoutArg = args?.layout as LayoutSnapshot;
          const key = `${layoutArg.windowKind}::${layoutArg.repoId ?? '__global__'}`;
          if (layoutArg.writeSequence === 1) {
            await gateOld.promise;
          } else if (layoutArg.writeSequence === 2) {
            await gateNew.promise;
          }
          const existingSeq = outOfOrderDisk.get(key)?.writeSequence ?? 0;
          const incomingSeq = layoutArg.writeSequence ?? 0;
          if (existingSeq > 0 && incomingSeq <= existingSeq) {
            throw {
              code: 'StaleState',
              message: `Stale writeSequence ${incomingSeq} <= ${existingSeq}`,
              retryable: false,
              details: {
                reason: 'stale_write_sequence',
                existingWriteSequence: existingSeq,
                incomingWriteSequence: incomingSeq,
              },
            } satisfies CommandError;
          }
          outOfOrderDisk.set(key, { ...layoutArg });
          const empty: unknown = undefined;
          return empty as T;
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepo = (args?.repoId as string | null | undefined) ?? null;
          const reqKind = (args?.windowKind as WindowKind | undefined) ?? 'main';
          const stored = outOfOrderDisk.get(`${reqKind}::${reqRepo ?? '__global__'}`);
          const res: unknown = stored
            ? { ...stored }
            : { ...DEFAULT_MAIN_LAYOUT, repoId: reqRepo, windowKind: reqKind };
          return res as T;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    const ipcAdapter = createDefaultLayoutPersistenceAdapter();
    const olderWritePromise = ipcAdapter.save({
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-ooo',
      workingCopyComposerRatio: 0.35,
      writeSequence: 1,
    });
    const newerWritePromise = ipcAdapter.save({
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-ooo',
      workingCopyComposerRatio: 0.58,
      writeSequence: 2,
    });

    // 较新的 seq=2 先完成，随后较旧的 seq=1 才到达磁盘
    gateNew.resolve(undefined);
    await expect(newerWritePromise).resolves.toBeUndefined();
    gateOld.resolve(undefined);
    await expect(olderWritePromise).rejects.toMatchObject({ code: 'StaleState' });

    const verifiedFromDisk = await ipcAdapter.load('repo-ooo', 'main');
    expect(verifiedFromDisk.workingCopyComposerRatio).toBeCloseTo(0.58, 6);
    expect(verifiedFromDisk.writeSequence).toBe(2);
    setIpcTransportAdapter(null);

    // 场景 3：旧保存失败时若已有新快照排队，自动推进执行新快照并清除错误；最新保存失败则保留 dirty 供 flush 重试
    const firstFail = createDeferred<void>();
    let failStage = 0;
    const disk2 = new Map<string, LayoutSnapshot>();
    const store2 = createLayoutStore({
      adapter: {
        async load(repoId, windowKind) {
          const found = disk2.get(`${windowKind}::${repoId ?? '__global__'}`);
          return found ? { ...found } : { ...DEFAULT_MAIN_LAYOUT, repoId, windowKind };
        },
        async save(layout) {
          failStage += 1;
          if (failStage === 1) {
            await firstFail.promise;
            throw {
              code: 'IoError',
              message: '旧写入临时失败',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          if (failStage === 2) {
            throw {
              code: 'IoError',
              message: '最新写入磁盘满',
              retryable: false,
              details: null,
            } satisfies CommandError;
          }
          disk2.set(`${layout.windowKind}::${layout.repoId ?? '__global__'}`, { ...layout });
        },
      },
    });
    await store2.loadForRepo('repo-race-2');
    store2.setWorkingCopyComposerRatio(0.31, { commit: true });
    store2.setWorkingCopyComposerRatio(0.62, { commit: true });
    firstFail.resolve(undefined);
    await store2.flush();
    expect(failStage).toBe(2);
    expect(store2.lastError?.code).toBe('IoError');
    expect(store2.isDirty).toBe(true);

    // 后续显式 flush() 重试落盘成功后清除脏标记与错误，磁盘真值为 0.62
    await store2.flush();
    expect(failStage).toBe(3);
    expect(store2.lastError).toBeNull();
    expect(store2.isDirty).toBe(false);
    expect(disk2.get('main::repo-race-2')?.workingCopyComposerRatio).toBeCloseTo(0.62, 6);

    // 跨仓场景：旧仓保存迟到失败绝不污染新仓 lastError 与 isDirty
    const slowCrossRepoSave = createDeferred<void>();
    const store3 = createLayoutStore({
      adapter: {
        async load(repoId, windowKind) {
          return { ...DEFAULT_MAIN_LAYOUT, repoId, windowKind };
        },
        save(layout) {
          if (layout.repoId === 'repo-old-save') {
            return slowCrossRepoSave.promise;
          }
          return Promise.resolve();
        },
      },
    });
    await store3.loadForRepo('repo-old-save');
    store3.setWorkingCopyComposerRatio(0.41, { commit: true });
    await store3.loadForRepo('repo-fresh-clean');
    slowCrossRepoSave.reject({
      code: 'IoError',
      message: '旧仓迟到写入失败',
      retryable: true,
      details: null,
    } satisfies CommandError);
    await Promise.resolve();
    await Promise.resolve();
    expect(store3.activeRepoId).toBe('repo-fresh-clean');
    expect(store3.lastError).toBeNull();
    expect(store3.isDirty).toBe(false);
    expect(store3.isScopeDirty('repo-old-save')).toBe(true);
  });

  it('A→B→A 在 A 未落盘时切回绝不丢脏状态、旧磁盘值不覆盖本地修订，且 flush() 覆盖全部脏作用域（P1-01）', async () => {
    const disk = new Map<string, LayoutSnapshot>();
    disk.set('main::repo-a', {
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-a',
      workingCopyComposerRatio: 0.28,
    });
    disk.set('main::repo-b', {
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-b',
      workingCopyComposerRatio: 0.3,
    });

    const slowSaveA = createDeferred<void>();
    let saveACallCount = 0;
    let saveBCallCount = 0;

    const adapter: LayoutPersistenceAdapter = {
      async load(repoId, windowKind) {
        const stored = disk.get(`${windowKind}::${repoId ?? '__global__'}`);
        return stored ? { ...stored } : { ...DEFAULT_MAIN_LAYOUT, repoId, windowKind };
      },
      async save(layout) {
        const key = `${layout.windowKind}::${layout.repoId ?? '__global__'}`;
        if (layout.repoId === 'repo-a') {
          saveACallCount += 1;
          if (saveACallCount === 1) {
            await slowSaveA.promise;
          }
        } else if (layout.repoId === 'repo-b') {
          saveBCallCount += 1;
          if (saveBCallCount === 1) {
            // 首次切仓触发 B 保存模拟临时失败，使 B 在切回 A 后仍保留在 dirtyKeys 中
            throw {
              code: 'IoError',
              message: 'B 临时写入失败',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
        }
        disk.set(key, { ...layout });
      },
    };

    const store = createLayoutStore({ adapter });

    // 1. 打开 Repo A 并修改至 0.61（尚未落盘）
    await store.loadForRepo('repo-a');
    store.setWorkingCopyComposerRatio(0.61);
    expect(store.isDirty).toBe(true);
    expect(store.isScopeDirty('repo-a')).toBe(true);

    // 2. 切到 Repo B（自动触发 A 的在途保存，但 slowSaveA 尚未完成；磁盘上 A 仍是旧值 0.28）
    await store.loadForRepo('repo-b');
    expect(saveACallCount).toBe(1);
    expect(store.isScopeDirty('repo-a')).toBe(true);
    // 同时在 B 上制造未落盘修改 0.44
    store.setWorkingCopyComposerRatio(0.44);
    expect(store.isScopeDirty('repo-b')).toBe(true);

    // 3. 在 A 仍未落盘完成前切回 Repo A：adapter.load('repo-a') 返回磁盘旧值 0.28，同时 B 的后台写失败保持 dirty
    await store.loadForRepo('repo-a');
    await Promise.resolve();
    await Promise.resolve();
    // 绝不能被旧磁盘值 0.28 覆盖，且 A 与非活跃作用域 B 的脏状态均完整保留
    expect(store.layout.workingCopyComposerRatio).toBeCloseTo(0.61, 6);
    expect(store.isDirty).toBe(true);
    expect(store.isScopeDirty('repo-a')).toBe(true);
    expect(store.isScopeDirty('repo-b')).toBe(true);

    // 4. 在活跃为 A 时对 A 再做未提交修改 0.64；单次 flush() 必须同时覆盖全部脏作用域（A 与非活跃的 B）
    store.setWorkingCopyComposerRatio(0.64);
    slowSaveA.resolve(undefined);
    await store.flush();

    expect(store.isScopeDirty('repo-a')).toBe(false);
    expect(store.isScopeDirty('repo-b')).toBe(false);
    expect(store.isDirty).toBe(false);
    expect(saveBCallCount).toBe(2);
    // 重新读取磁盘确认全部脏作用域（A 与 B）均已落盘最新值
    expect(disk.get('main::repo-a')?.workingCopyComposerRatio).toBeCloseTo(0.64, 6);
    expect(disk.get('main::repo-b')?.workingCopyComposerRatio).toBeCloseTo(0.44, 6);
  });

  it('跨仓归属错配故障注入（P1-02）：序列化存储中 B 的键混入 A 的快照时加载路径拒绝采用且仅回退当前条目', async () => {
    // 1. 直接验证归属校验函数
    const repoASnapshot: LayoutSnapshot = {
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-a',
      windowKind: 'main',
      sidebarRatio: 0.27,
      middleRatio: 0.43,
      rightRatio: 0.3,
      workingCopyComposerRatio: 0.63,
    };
    expect(validateLayoutOwnership(repoASnapshot, 'repo-b', 'main').valid).toBe(false);
    expect(validateLayoutOwnership(repoASnapshot, 'repo-a', 'bookmarks').valid).toBe(false);
    expect(validateLayoutOwnership(repoASnapshot, 'repo-a', 'main').valid).toBe(true);

    // 2. 向真实序列化 IPC 布局存储的 repo-b 键注入归属为 repo-a 的非法快照，repo-a 本身保持合法
    const serializedStore = new Map<string, string>();
    serializedStore.set('main::repo-a', JSON.stringify(repoASnapshot));
    serializedStore.set('main::repo-b', JSON.stringify(repoASnapshot)); // 故障注入：键为 repo-b，体内 repoId 仍是 repo-a

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepo = (args?.repoId as string | null | undefined) ?? null;
          const reqKind = (args?.windowKind as WindowKind | undefined) ?? 'main';
          const raw = serializedStore.get(`${reqKind}::${reqRepo ?? '__global__'}`);
          const parsed: unknown = raw
            ? JSON.parse(raw)
            : { ...DEFAULT_MAIN_LAYOUT, repoId: reqRepo, windowKind: reqKind };
          return parsed as T;
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          const layoutArg = args?.layout as LayoutSnapshot;
          serializedStore.set(
            `${layoutArg.windowKind}::${layoutArg.repoId ?? '__global__'}`,
            JSON.stringify(layoutArg),
          );
          const empty: unknown = undefined;
          return empty as T;
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    const store = createLayoutStore({
      adapter: createDefaultLayoutPersistenceAdapter(),
    });

    // 加载 repo-b：必须拒绝采用 repo-a 的比例，仅回退 repo-b 为干净默认布局
    await store.loadForRepo('repo-b');
    expect(store.layout.repoId).toBe('repo-b');
    expect(store.layout.sidebarRatio).toBeCloseTo(DEFAULT_MAIN_LAYOUT.sidebarRatio, 6);
    expect(store.layout.workingCopyComposerRatio).toBe(DEFAULT_WORKING_COPY_COMPOSER_RATIO);

    // 正常条目 repo-a 不受影响，仍精确恢复自身布局
    await store.loadForRepo('repo-a');
    expect(store.layout.repoId).toBe('repo-a');
    expect(store.layout.sidebarRatio).toBeCloseTo(0.27, 6);
    expect(store.layout.workingCopyComposerRatio).toBeCloseTo(0.63, 6);
  });

  it('debounceMs 防抖合并、commit: true 后 flush 不双写，以及 reset() 隔离所有在途回调', async () => {
    vi.useFakeTimers();
    const mem = createInMemoryLayoutAdapter();
    const store = createLayoutStore({ adapter: mem.adapter, debounceMs: 50 });
    await store.loadForRepo('repo-debounce');

    store.setWorkingCopyComposerRatio(0.32);
    store.setWorkingCopyComposerRatio(0.38);
    store.setWorkingCopyComposerRatio(0.45);
    expect(mem.savedLayouts).toHaveLength(0);

    await vi.advanceTimersByTimeAsync(60);
    expect(mem.savedLayouts).toHaveLength(1);
    expect(mem.savedLayouts[0]?.workingCopyComposerRatio).toBeCloseTo(0.45, 6);

    // commit: true 紧接 flush() 仅写入一次不重复写
    store.setWorkingCopyComposerRatio(0.52, { commit: true });
    await store.flush();
    expect(mem.savedLayouts).toHaveLength(2);
    expect(mem.savedLayouts[1]?.workingCopyComposerRatio).toBeCloseTo(0.52, 6);

    // reset() 后旧在途 load / save 均被丢弃
    vi.useRealTimers();
    const staleLoad = createDeferred<LayoutSnapshot>();
    const staleSave = createDeferred<void>();
    const resetStore = createLayoutStore({
      adapter: {
        load() {
          return staleLoad.promise;
        },
        save() {
          return staleSave.promise;
        },
      },
    });
    const pendingLoad = resetStore.loadForRepo('repo-before-reset');
    resetStore.setWorkingCopyComposerRatio(0.66, { commit: true });
    resetStore.reset();
    expect(resetStore.activeRepoId).toBeNull();
    expect(resetStore.layout.workingCopyComposerRatio).toBe(0.28);

    staleLoad.resolve({
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-before-reset',
      workingCopyComposerRatio: 0.7,
    });
    staleSave.reject({
      code: 'IoError',
      message: 'reset 前过期写错误',
      retryable: false,
      details: null,
    } satisfies CommandError);
    await pendingLoad;
    await resetStore.flush();

    expect(resetStore.activeRepoId).toBeNull();
    expect(resetStore.layout.workingCopyComposerRatio).toBe(0.28);
    expect(resetStore.lastError).toBeNull();
    expect(resetStore.isDirty).toBe(false);
  });
});

describe('10F.1 静态纪律校验：Svelte 5 Runes、Design Token 与 lint 规范', () => {
  it('layout.svelte.ts、WorkingCopySplit.svelte 与 10F.1.test.ts 严格遵守全项规范', () => {
    const ownedFiles = [
      'src/stores/layout.svelte.ts',
      'src/components/working-copy/WorkingCopySplit.svelte',
      'tests/unit/10F.1.test.ts',
    ];

    for (const relPath of ownedFiles) {
      const source = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
      expect(source).not.toMatch(/\bas\s+unknown\s+as\b/);
    }

    const srcFiles = [
      'src/stores/layout.svelte.ts',
      'src/components/working-copy/WorkingCopySplit.svelte',
    ];
    for (const relPath of srcFiles) {
      const source = fs.readFileSync(path.join(REPO_ROOT, relPath), 'utf8');
      expect(source).not.toMatch(/\bconsole\.(?:log|debug)\s*\(/);
      expect(source).not.toMatch(/@ts-(?:ignore|nocheck)\b/);
      expect(source).not.toContain('@tauri-apps/api');
    }

    const splitSource = fs.readFileSync(
      path.join(REPO_ROOT, 'src/components/working-copy/WorkingCopySplit.svelte'),
      'utf8',
    );
    expect(splitSource).toContain('<script module lang="ts">');
    expect(splitSource).toContain('$props()');
    expect(splitSource).not.toMatch(/\bexport\s+let\b/);
    expect(splitSource).not.toMatch(/^\s*\$:\s+/m);
    expect(splitSource).not.toContain('createEventDispatcher');
    expect(splitSource).not.toContain('{@const');

    const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/i.exec(splitSource);
    expect(styleMatch).not.toBeNull();
    const styleBody = (styleMatch?.[1] ?? '').replace(/\/\*[\s\S]*?\*\//g, '');
    expect(styleBody).not.toMatch(/\b\d+(?:\.\d+)?(?:px|em)\b/);
    expect(styleBody).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
    expect(styleBody).not.toMatch(/\brgba?\s*\(/i);
  });
});
