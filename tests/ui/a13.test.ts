// a13: WorkingCopySplit 与 layoutStore（实时视口、跨仓隔离、拔屏/DPI、坏值净化与归属校验）

import { render } from 'svelte/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_SIDEBAR_WIDTH,
  MIN_WINDOW_WIDTH,
  resolveLayoutColumnWidths,
  setIpcTransportAdapter,
  type LayoutSnapshot,
  type WindowKind,
} from '$lib/ipc';
import {
  DEFAULT_WORKING_COPY_COMPOSER_RATIO,
  WORKING_COPY_COMPOSER_MAX_RATIO,
  WORKING_COPY_COMPOSER_MIN_RATIO,
  clampWindowToVisibleDisplays,
  computeThreeColumnRatiosFromDrag,
  createLayoutStore,
  sanitizeLayoutSnapshot,
  type DisplayRect,
  type LayoutPersistenceAdapter,
} from '$stores/layout.svelte';
import WorkingCopySplit from '../../src/components/working-copy/WorkingCopySplit.svelte';
import * as WorkingCopySplitModule from '../../src/components/working-copy/WorkingCopySplit.svelte';
import { assertIsolatedRepoLayout, createSsrSnippet, readModuleExport } from './a-shared';

type ClampComposerRatioFn = (
  ratio: number,
  containerHeight?: number,
  minComposerHeight?: number,
  minFilesHeight?: number,
  splitterHeight?: number,
) => number;

const clampComposerRatio = readModuleExport<ClampComposerRatioFn>(
  WorkingCopySplitModule,
  'clampComposerRatio',
);
const DEFAULT_COMPOSER_RATIO = readModuleExport<number>(
  WorkingCopySplitModule,
  'DEFAULT_COMPOSER_RATIO',
);

describe('a13 UI Acceptance', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  it('a13: verifies WorkingCopySplit clamping/SSR, live viewportWidth fidelity, multi-repo isolation, unplugged display & DPI recovery, and ownership guard', async () => {
    expect(DEFAULT_COMPOSER_RATIO).toBe(DEFAULT_WORKING_COPY_COMPOSER_RATIO);
    expect(clampComposerRatio(Number.NaN)).toBe(DEFAULT_WORKING_COPY_COMPOSER_RATIO);
    expect(clampComposerRatio(0.02)).toBe(WORKING_COPY_COMPOSER_MIN_RATIO);
    expect(clampComposerRatio(0.95)).toBe(WORKING_COPY_COMPOSER_MAX_RATIO);
    expect(clampComposerRatio(0.4, 600, 130, 120)).toBeCloseTo(0.4, 6);

    const splitHtml = render(WorkingCopySplit, {
      props: {
        files: createSsrSnippet('<div data-testid="mock-files">files</div>'),
        composer: createSsrSnippet('<div data-testid="mock-composer">composer</div>'),
        ratio: 0.32,
      },
    }).body;
    expect(splitHtml).toContain('data-testid="working-copy-splitter"');
    expect(splitHtml).toContain('role="separator"');
    expect(splitHtml).toContain('aria-orientation="horizontal"');
    expect(splitHtml).toContain('aria-valuenow="32"');

    const draggedLeft = computeThreeColumnRatiosFromDrag(
      DEFAULT_MAIN_LAYOUT,
      'left-center',
      -500,
      MIN_WINDOW_WIDTH,
    );
    expect(draggedLeft.sidebarWidth).toBe(MIN_SIDEBAR_WIDTH);
    expect(draggedLeft.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(draggedLeft.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(
      draggedLeft.sidebarWidth + draggedLeft.middleWidth + draggedLeft.rightWidth + 2,
    ).toBe(MIN_WINDOW_WIDTH);

    const storage = new Map<string, LayoutSnapshot>();
    const adapter: LayoutPersistenceAdapter = {
      async load(repoId: string | null, windowKind: WindowKind): Promise<LayoutSnapshot> {
        const key = `${windowKind}:${repoId ?? '__global__'}`;
        const saved = storage.get(key);
        return saved ? { ...saved } : { ...DEFAULT_MAIN_LAYOUT, repoId, windowKind };
      },
      async save(layout: LayoutSnapshot): Promise<void> {
        const key = `${layout.windowKind}:${layout.repoId ?? '__global__'}`;
        storage.set(key, { ...layout });
      },
    };

    const layoutStore = createLayoutStore({ adapter, debounceMs: 0 });
    await layoutStore.loadForRepo('repo-A');
    layoutStore.setViewportWidth(1920);
    layoutStore.dragVerticalSplitter('left-center', -600, 1920);
    expect(layoutStore.columnWidths.sidebarWidth).toBe(MIN_SIDEBAR_WIDTH);
    layoutStore.setWorkingCopyComposerRatio(0.42, { commit: true });
    await layoutStore.flush();

    await layoutStore.loadForRepo('repo-B');
    layoutStore.setColumnRatios(0.17, 0.43, 0.4, { commit: true });
    layoutStore.setWorkingCopyComposerRatio(0.2, { commit: true });
    await layoutStore.flush();

    const reloadedA = createLayoutStore({ adapter, initialViewportWidth: 1920 });
    await reloadedA.loadForRepo('repo-A');
    expect(Math.abs(reloadedA.columnWidths.sidebarWidth - MIN_SIDEBAR_WIDTH)).toBeLessThanOrEqual(
      1,
    );
    expect(reloadedA.layout.workingCopyComposerRatio).toBeCloseTo(0.42, 6);

    await layoutStore.loadForRepo('repo-B');
    assertIsolatedRepoLayout('repo-B', 0.17, 0.2, layoutStore.layout);

    const primaryOnly: readonly DisplayRect[] = [
      {
        displayId: 'display-primary',
        x: 0,
        y: 0,
        width: 1920,
        height: 1080,
        scaleFactor: 1,
        isPrimary: true,
      },
    ];
    const recovered = clampWindowToVisibleDisplays(
      {
        ...DEFAULT_MAIN_LAYOUT,
        displayId: 'display-unplugged-2',
        x: 3200,
        y: 200,
        width: 1400,
        height: 900,
      },
      primaryOnly,
      { sourceScaleFactor: 2 },
    );
    expect(recovered.displayId).toBe('display-primary');
    expect(recovered.x + recovered.width).toBeLessThanOrEqual(1920);
    expect(recovered.y + recovered.height).toBeLessThanOrEqual(1080);

    const dirtyResult = sanitizeLayoutSnapshot({
      width: -100,
      height: Number.POSITIVE_INFINITY,
      sidebarRatio: Number.NaN,
      middleRatio: 0.9,
      rightRatio: 0.9,
      workingCopyComposerRatio: 9.9,
    });
    expect(dirtyResult.hadInvalidValues).toBe(true);
    expect(dirtyResult.snapshot.workingCopyComposerRatio).toBe(WORKING_COPY_COMPOSER_MAX_RATIO);
    const resolved900 = resolveLayoutColumnWidths(dirtyResult.snapshot, MIN_WINDOW_WIDTH);
    expect(
      resolved900.sidebarWidth +
        resolved900.middleWidth +
        resolved900.rightWidth +
        resolved900.splitterWidth,
    ).toBe(MIN_WINDOW_WIDTH);
  });
});
