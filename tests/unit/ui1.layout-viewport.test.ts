// UI-1 窄窗（900px）、拔屏回收、实时视口缩放与原生布局控制器边界单测

import fs from 'node:fs';
import path from 'node:path';
import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  MIN_MIDDLE_WIDTH,
  MIN_RIGHT_PANEL_WIDTH,
  MIN_SIDEBAR_WIDTH,
  MIN_WINDOW_WIDTH,
  SPLITTER_TOTAL_WIDTH,
  resolveLayoutColumnWidths,
  type LayoutSnapshot,
  type NativeMonitorInfo,
  type NativeWindowBridge,
  type NativeWindowGeometry,
  type RepoSnapshot,
  type WindowKind,
} from '$lib/ipc';
import {
  clampWindowToVisibleDisplays,
  createLayoutStore,
  layoutStore,
  sanitizeLayoutSnapshot,
  type DisplayRect,
  type LayoutPersistenceAdapter,
} from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import { createNativeLayoutController } from '../../src/app/native-layout-controller';
import { computeShellLayoutStyle } from '../../src/app/shell-capabilities';
import {
  deriveBootstrapHealthText,
  deriveStatusBarSummary,
} from '../../src/app/shell-projections';

function makeInMemoryLayoutAdapter(
  initial: ReadonlyArray<LayoutSnapshot> = [],
): {
  adapter: LayoutPersistenceAdapter;
  saved: LayoutSnapshot[];
} {
  const byKey = new Map<string, LayoutSnapshot>();
  for (const item of initial) {
    byKey.set(`${item.windowKind}:${item.repoId ?? '__global__'}`, { ...item });
  }
  const saved: LayoutSnapshot[] = [];
  return {
    saved,
    adapter: {
      async load(repoId: string | null, windowKind: WindowKind): Promise<LayoutSnapshot> {
        const key = `${windowKind}:${repoId ?? '__global__'}`;
        const hit = byKey.get(key);
        return hit ? { ...hit } : { ...DEFAULT_MAIN_LAYOUT, repoId, windowKind };
      },
      async save(layout: LayoutSnapshot): Promise<void> {
        const key = `${layout.windowKind}:${layout.repoId ?? '__global__'}`;
        byKey.set(key, { ...layout });
        saved.push({ ...layout });
      },
    },
  };
}

function parseStyleVar(style: string, name: string): number {
  const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const match = new RegExp(`${escaped}:\\s*(-?\\d+(?:\\.\\d+)?)`).exec(style);
  expect(match, `Missing CSS var ${name}`).not.toBeNull();
  return Number(match![1]);
}

afterEach(() => {
  layoutStore.reset();
  repoStore.reset();
});

describe('UI-1 900px 窄窗、拔屏回收与调栏健壮性单测', () => {
  it('拔屏从 1920px 宽屏回收到 900px 窄屏时同步钳位窗口宽度、像素列宽与三栏比例三元组', () => {
    const wideSaved: LayoutSnapshot = {
      ...DEFAULT_MAIN_LAYOUT,
      repoId: 'repo-unplug-narrow',
      displayId: 'ext-4k',
      x: 2200,
      y: 80,
      width: 1920,
      height: 1080,
      sidebarWidth: 192,
      rightPanelWidth: 346,
      sidebarRatio: 0.1,
      middleRatio: 0.72,
      rightRatio: 0.18,
    };

    const narrowPrimary: DisplayRect = {
      displayId: 'builtin-narrow',
      x: 0,
      y: 0,
      width: 900,
      height: 700,
      scaleFactor: 1,
      isPrimary: true,
    };

    const recovered = clampWindowToVisibleDisplays(wideSaved, [narrowPrimary]);
    expect(recovered.displayId).toBe('builtin-narrow');
    expect(recovered.width).toBe(MIN_WINDOW_WIDTH);
    expect(recovered.x).toBeGreaterThanOrEqual(0);
    expect(recovered.x + recovered.width).toBeLessThanOrEqual(900);

    // 三栏比例与像素宽严格自洽且不低于 160 / 280 / 260
    const available = MIN_WINDOW_WIDTH - SPLITTER_TOTAL_WIDTH;
    expect(recovered.sidebarRatio + recovered.middleRatio + recovered.rightRatio).toBeCloseTo(
      1.0,
      6,
    );
    expect(recovered.sidebarRatio * available).toBeGreaterThanOrEqual(MIN_SIDEBAR_WIDTH - 0.5);
    expect(recovered.middleRatio * available).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH - 0.5);
    expect(recovered.rightRatio * available).toBeGreaterThanOrEqual(
      MIN_RIGHT_PANEL_WIDTH - 0.5,
    );

    const resolved = resolveLayoutColumnWidths(recovered, recovered.width);
    expect(recovered.sidebarWidth).toBe(resolved.sidebarWidth);
    expect(recovered.rightPanelWidth).toBe(resolved.rightWidth);
    expect(
      resolved.sidebarWidth + resolved.middleWidth + resolved.rightWidth + resolved.splitterWidth,
    ).toBe(MIN_WINDOW_WIDTH);

    // 再次经 sanitizeLayoutSnapshot 校验应完全干净（无自相矛盾回退）
    const rechecked = sanitizeLayoutSnapshot(recovered);
    expect(rechecked.hadInvalidValues).toBe(false);
  });

  it('layoutStore.applyDisplays 响应拔屏至窄屏并保持三栏总宽不超 900px', async () => {
    const { adapter } = makeInMemoryLayoutAdapter([
      {
        ...DEFAULT_MAIN_LAYOUT,
        repoId: 'repo-store-unplug',
        displayId: 'ext-ultrawide',
        x: 2600,
        y: 100,
        width: 1920,
        height: 1000,
        sidebarWidth: 192,
        rightPanelWidth: 346,
        sidebarRatio: 0.1,
        middleRatio: 0.72,
        rightRatio: 0.18,
      },
    ]);
    const store = createLayoutStore({ adapter, debounceMs: 0 });
    await store.loadForRepo('repo-store-unplug');

    const narrowDisplay: DisplayRect = {
      displayId: 'laptop-900',
      x: 0,
      y: 0,
      width: 900,
      height: 680,
      scaleFactor: 1,
      isPrimary: true,
    };

    const next = store.applyDisplays([narrowDisplay], { commit: true });
    await store.flush();

    expect(next.displayId).toBe('laptop-900');
    expect(next.width).toBe(900);
    expect(store.viewportWidth).toBe(900);
    expect(
      store.columnWidths.sidebarWidth +
        store.columnWidths.middleWidth +
        store.columnWidths.rightWidth +
        store.columnWidths.splitterWidth,
    ).toBe(900);
    expect(store.layout.sidebarRatio * 898).toBeGreaterThanOrEqual(MIN_SIDEBAR_WIDTH - 0.5);
    expect(store.layout.rightRatio * 898).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH - 0.5);
  });

  it('computeShellLayoutStyle 在 1440px -> 900px 临时缩窗时自动输出钳位比例且保留原宽屏持久化偏好', () => {
    const wideLayout: LayoutSnapshot = {
      ...DEFAULT_MAIN_LAYOUT,
      width: 1440,
      sidebarWidth: 173,
      rightPanelWidth: 288,
      sidebarRatio: 0.12,
      middleRatio: 0.68,
      rightRatio: 0.2,
    };

    // 缩至 900px 视口：0.12 * 898 = 107.7 < 160，0.20 * 898 = 179.6 < 260
    const narrowCols = resolveLayoutColumnWidths(wideLayout, 900);
    const narrowStyle = computeShellLayoutStyle(wideLayout, narrowCols);
    const sRatio = parseStyleVar(narrowStyle, '--sidebar-ratio');
    const mRatio = parseStyleVar(narrowStyle, '--middle-ratio');
    const rRatio = parseStyleVar(narrowStyle, '--right-ratio');
    expect(sRatio + mRatio + rRatio).toBeCloseTo(1.0, 6);
    expect(sRatio * 898).toBeCloseTo(narrowCols.sidebarWidth, 3);
    expect(rRatio * 898).toBeCloseTo(narrowCols.rightWidth, 3);
    expect(narrowCols.sidebarWidth).toBe(MIN_SIDEBAR_WIDTH);
    expect(narrowCols.rightWidth).toBe(MIN_RIGHT_PANEL_WIDTH);

    // 回到 1440px 视口：原宽屏比例无损复原
    const wideCols = resolveLayoutColumnWidths(wideLayout, 1440);
    const wideStyle = computeShellLayoutStyle(wideLayout, wideCols);
    expect(parseStyleVar(wideStyle, '--sidebar-ratio')).toBeCloseTo(0.12, 6);
    expect(parseStyleVar(wideStyle, '--middle-ratio')).toBeCloseTo(0.68, 6);
    expect(parseStyleVar(wideStyle, '--right-ratio')).toBeCloseTo(0.2, 6);
  });

  it('native-layout-controller 在 900px 窄窗与拔屏重开场景下恢复比例并守住键盘调栏边界', async () => {
    const appliedGeoms: Array<{ x: number; y: number; width: number; height: number }> = [];
    const narrowMonitor: NativeMonitorInfo = {
      displayId: 'primary-900',
      x: 0,
      y: 0,
      width: 900,
      height: 700,
      scaleFactor: 1,
      isPrimary: true,
    };
    const actualGeom: NativeWindowGeometry = {
      displayId: 'primary-900',
      x: 0,
      y: 0,
      width: 900,
      height: 700,
      scaleFactor: 1,
    };

    const bridge: NativeWindowBridge = {
      listMonitors: async () => [narrowMonitor],
      readGeometry: async () => actualGeom,
      applyGeometry: async (geom) => {
        appliedGeoms.push({ ...geom });
      },
      onResized: async () => () => {},
      onMoved: async () => () => {},
      onScaleChanged: async () => () => {},
      onCloseRequested: async () => () => {},
      minimize: async () => {},
      close: async () => {},
      destroy: async () => {},
    };

    const controller = createNativeLayoutController({
      getWindowBridge: () => bridge,
      isShellMounted: () => true,
      getWorkspaceColumnsEl: () => null,
      setActiveVerticalSplitter: () => {},
    });

    await controller.loadAndRestoreRepoLayout(null, repoStore.selectionGeneration);
    expect(appliedGeoms).toHaveLength(1);
    expect(appliedGeoms[0].width).toBe(900);
    expect(layoutStore.viewportWidth).toBe(900);
    expect(
      layoutStore.columnWidths.sidebarWidth +
        layoutStore.columnWidths.middleWidth +
        layoutStore.columnWidths.rightWidth +
        layoutStore.columnWidths.splitterWidth,
    ).toBe(900);

    // 通过键盘极端调栏（left-center End / center-right Home）并双击重置，全程守住 900px 与最小列宽
    const makeKeyEvent = (key: string): KeyboardEvent =>
      ({
        key,
        shiftKey: false,
        preventDefault: () => {},
      }) as KeyboardEvent;

    controller.handleVerticalSplitterKeyDown('left-center', makeKeyEvent('End'));
    expect(layoutStore.columnWidths.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(layoutStore.columnWidths.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(
      layoutStore.columnWidths.sidebarWidth +
        layoutStore.columnWidths.middleWidth +
        layoutStore.columnWidths.rightWidth +
        2,
    ).toBe(900);

    controller.handleVerticalSplitterKeyDown('center-right', makeKeyEvent('Home'));
    expect(layoutStore.columnWidths.rightWidth).toBeGreaterThanOrEqual(MIN_RIGHT_PANEL_WIDTH);
    expect(layoutStore.columnWidths.middleWidth).toBeGreaterThanOrEqual(MIN_MIDDLE_WIDTH);
    expect(
      layoutStore.columnWidths.sidebarWidth +
        layoutStore.columnWidths.middleWidth +
        layoutStore.columnWidths.rightWidth +
        2,
    ).toBe(900);

    controller.handleVerticalSplitterDoubleClick();
    expect(layoutStore.layout.sidebarRatio).toBeCloseTo(DEFAULT_MAIN_LAYOUT.sidebarRatio, 5);
    expect(layoutStore.layout.middleRatio).toBeCloseTo(DEFAULT_MAIN_LAYOUT.middleRatio, 5);
    expect(layoutStore.layout.rightRatio).toBeCloseTo(DEFAULT_MAIN_LAYOUT.rightRatio, 5);
  });

  it('deriveStatusBarSummary 在运行态优先展示实时进度而不被历史 lastError 遮蔽，且统一脱敏凭据', () => {
    const cleanSnapshot: RepoSnapshot = {
      repoId: 'repo-status-unit',
      worktreePath: '/tmp/status-unit',
      gitDirPath: '/tmp/status-unit/.git',
      stateVersion: 4,
      indexVersion: 4,
      headKind: 'Normal',
      headBranch: 'main',
      headOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
      operationKind: 'None',
      operationStep: null,
      operationTotal: null,
      conflictCount: 0,
      conflictedPaths: [],
      files: [],
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: false,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: true,
      },
    };

    const staleError = {
      code: 'IoError',
      message: 'https://bob:secret_pass_42@github.com/acme/repo.git token=ghp_1234567890abcdef123456',
    };

    // 1. 同步运行中：忽略历史 lastError，优先展示实时进度
    const whileSyncing = deriveStatusBarSummary({
      snapshot: cleanSnapshot,
      repoLabel: 'status-unit',
      lastError: staleError,
      inFlightSyncError: null,
      bootstrapHealthText: '环境已就绪',
      syncRunning: true,
      syncOperationLabel: '正在执行 Fetch（45%）',
      activityRunningCount: 1,
      activityFailedCount: 1,
    });
    expect(whileSyncing.tone).toBe('running');
    expect(whileSyncing.prefix).toBe('同步中');
    expect(whileSyncing.text).toContain('45%');
    expect(whileSyncing.dismissibleError).toBe(false);

    // 2. 同步运行中若本次同步自身产生取消失败错误，才在运行态提示且允许关闭并脱敏
    const inFlightCancelFail = deriveStatusBarSummary({
      snapshot: cleanSnapshot,
      repoLabel: 'status-unit',
      lastError: null,
      inFlightSyncError: {
        code: 'Internal',
        message: '取消失败：https://bob:cancel_secret@github.com/acme/repo.git',
      },
      bootstrapHealthText: '环境已就绪',
      syncRunning: true,
      syncOperationLabel: '正在执行 Fetch（45%）',
      activityRunningCount: 1,
      activityFailedCount: 0,
    });
    expect(inFlightCancelFail.tone).toBe('error');
    expect(inFlightCancelFail.dismissibleError).toBe(true);
    expect(inFlightCancelFail.text).not.toContain('cancel_secret');
    expect(inFlightCancelFail.tooltip).not.toContain('cancel_secret');

    // 3. 非同步后台任务运行中：同样优先展示运行进度，不被历史 lastError 遮蔽
    const whileActivityRunning = deriveStatusBarSummary({
      snapshot: cleanSnapshot,
      repoLabel: 'status-unit',
      lastError: staleError,
      bootstrapHealthText: '环境已就绪',
      syncRunning: false,
      syncOperationLabel: null,
      activityRunningCount: 2,
      activityFailedCount: 1,
    });
    expect(whileActivityRunning.tone).toBe('running');
    expect(whileActivityRunning.prefix).toBe('运行中');
    expect(whileActivityRunning.text).toContain('2 项后台任务');

    // 4. 空闲态存在 lastError：展示脱敏错误且允许关闭
    const idleWithError = deriveStatusBarSummary({
      snapshot: cleanSnapshot,
      repoLabel: 'status-unit',
      lastError: staleError,
      bootstrapHealthText: '环境已就绪',
      syncRunning: false,
      syncOperationLabel: null,
      activityRunningCount: 0,
      activityFailedCount: 1,
    });
    expect(idleWithError.tone).toBe('error');
    expect(idleWithError.dismissibleError).toBe(true);
    expect(idleWithError.text).not.toContain('secret_pass_42');
    expect(idleWithError.text).not.toContain('ghp_1234567890abcdef123456');
    expect(idleWithError.tooltip).not.toContain('secret_pass_42');

    // 5. 清理错误后即使历史活动列表仍有失败记录，仓库空闲态恢复就绪
    const recoveredReady = deriveStatusBarSummary({
      snapshot: cleanSnapshot,
      repoLabel: 'status-unit',
      lastError: null,
      bootstrapHealthText: '环境已就绪',
      syncRunning: false,
      syncOperationLabel: null,
      activityRunningCount: 0,
      activityFailedCount: 1,
    });
    expect(recoveredReady.tone).toBe('ready');
    expect(recoveredReady.prefix).toBe('就绪');
    expect(recoveredReady.dismissibleError).toBe(false);

    // 6. 空仓引导健康度文案对 lastError 同样脱敏
    const safeBootstrap = deriveBootstrapHealthText(staleError, null, false);
    expect(safeBootstrap).not.toContain('secret_pass_42');
    expect(safeBootstrap).not.toContain('ghp_1234567890abcdef123456');
    expect(safeBootstrap).toContain('***:***@github.com/acme/repo.git');
  });

  it('app.css 与 ToolbarRepoSummary 满足常规与 900px 窄窗下的最小可读宽度与防裁切预算', () => {
    const rootDir = path.resolve(import.meta.dirname, '../..');
    const appCss = fs.readFileSync(path.join(rootDir, 'src/app.css'), 'utf8');
    const mediaSplitIdx = appCss.indexOf('@media (max-width: 960px)');
    expect(mediaSplitIdx).toBeGreaterThan(0);

    const desktopCss = appCss.slice(0, mediaSplitIdx);
    const narrowCss = appCss.slice(mediaSplitIdx, appCss.indexOf('@media (prefers-color-scheme: dark)'));

    const readPxToken = (cssBlock: string, token: string): number => {
      const escaped = token.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
      const m = new RegExp(`${escaped}:\\s*(\\d+)px`).exec(cssBlock);
      expect(m, `Missing pixel token ${token}`).not.toBeNull();
      return Number(m![1]);
    };

    // 常规宽度预算校验：摘要最小宽度足以同时容纳仓库名最小宽度与分支徽标最小宽度
    const desktopSummaryMin = readPxToken(desktopCss, '--toolbar-summary-min-width');
    const desktopRepoMin = readPxToken(desktopCss, '--toolbar-repo-min-width');
    const desktopHeadMin = readPxToken(desktopCss, '--toolbar-head-min-width');
    const desktopGroupGap = readPxToken(desktopCss, '--toolbar-group-gap');
    expect(desktopRepoMin).toBeGreaterThanOrEqual(72);
    expect(desktopHeadMin).toBeGreaterThanOrEqual(104);
    expect(desktopSummaryMin).toBeGreaterThanOrEqual(
      desktopRepoMin + desktopHeadMin + desktopGroupGap,
    );

    // 900px 窄窗预算校验：彻底摒弃旧 110px 极小基准，确保仓库名与分支名永不被压至 0px
    const narrowSummaryMin = readPxToken(narrowCss, '--toolbar-summary-min-width');
    const narrowRepoMin = readPxToken(narrowCss, '--toolbar-repo-min-width');
    const narrowHeadMin = readPxToken(narrowCss, '--toolbar-head-min-width');
    const narrowGroupGap = readPxToken(narrowCss, '--toolbar-group-gap');
    expect(narrowRepoMin).toBeGreaterThanOrEqual(64);
    expect(narrowHeadMin).toBeGreaterThanOrEqual(96);
    expect(narrowSummaryMin).toBeGreaterThanOrEqual(
      narrowRepoMin + narrowHeadMin + narrowGroupGap,
    );
  });
});
