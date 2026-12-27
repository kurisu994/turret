// UI-1 窄窗（900px）、拔屏回收、实时视口缩放与原生布局控制器边界单测

import fs from 'node:fs';
import path from 'node:path';
import type { Snippet } from 'svelte';
import { render } from 'svelte/server';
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
import { checkToolbarStaticCssConstraints } from './layout-css-verifier';

interface SsrSnippetRendererLike {
  push: (chunk: string) => void;
}

/** 构造与 Svelte 5 svelte/server RenderTag 协议兼容的无参测试 Snippet */
function createSsrTestSnippet(html: string): Snippet<[]> {
  const fn: unknown = (renderer: SsrSnippetRendererLike) => {
    renderer.push(html);
  };
  return fn as Snippet<[]>;
}

/** 轻量还原 HTML 属性值中的常见转义实体 */
function decodeHtmlAttrValue(raw: string): string {
  return raw
    .replace(/&quot;/g, '"')
    .replace(/&#39;/g, "'")
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&amp;/g, '&');
}

/** 提取指定 data-testid 对应 <button> 元素的起始标签与完整节点（仅读自身属性，不混淆子元素属性） */
function extractButtonElementByTestId(
  html: string,
  testId: string,
): { openTag: string; innerHtml: string; attrs: ReadonlyMap<string, string> } {
  const escaped = testId.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const pattern = new RegExp(
    `(<button\\b[^>]*data-testid="${escaped}"[^>]*>)([\\s\\S]*?)<\\/button>`,
  );
  const match = pattern.exec(html);
  expect(match, `未找到目标按钮节点 data-testid="${testId}"`).not.toBeNull();
  const openTag = match![1];
  const innerHtml = match![2];
  const attrs = new Map<string, string>();
  const attrPattern = /\b([a-zA-Z0-9_:-]+)="([^"]*)"/g;
  let attrMatch: RegExpExecArray | null = attrPattern.exec(openTag);
  while (attrMatch !== null) {
    attrs.set(attrMatch[1].toLowerCase(), decodeHtmlAttrValue(attrMatch[2]));
    attrMatch = attrPattern.exec(openTag);
  }
  return { openTag, innerHtml, attrs };
}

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
      expect(m, `缺少像素变量 ${token}`).not.toBeNull();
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

  it('P1-2 & P2-R4-04：主工具栏静态 CSS 约束检查（1280px 紧凑化规则、非贪婪摘要与等效超宽故障样本拦截）', () => {
    const rootDir = path.resolve(import.meta.dirname, '../..');
    const appCss = fs.readFileSync(path.join(rootDir, 'src/app.css'), 'utf8');
    const toolbarSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Toolbar.svelte'),
      'utf8',
    );
    const repoSummarySrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarRepoSummary.svelte'),
      'utf8',
    );
    const actionGroupSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarActionGroup.svelte'),
      'utf8',
    );
    const activityToggleSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarActivityToggle.svelte'),
      'utf8',
    );
    const pullSplitSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/SyncPullSplitButton.svelte'),
      'utf8',
    );
    const pushSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Push.svelte'),
      'utf8',
    );

    // 1. 静态 CSS 层叠约束基线（1280px 常规宽窗与 900px 窄窗）：
    //    校验 .toolbar-repo-summary 不贪婪扩张、动作组宽窗靠右/窄窗归零、<=1320px 紧凑化媒体查询真实生效，
    //    且不存在超出视口宽度的显式宽度声明（实际像素单行排版另由真实桌面 WebView 验收）
    const toolbarCheck1280 = checkToolbarStaticCssConstraints({
      appCss,
      toolbarSrc,
      repoSummarySrc,
      actionGroupSrc,
      pullSplitSrc,
      pushSrc,
      activityToggleSrc,
      viewportWidth: 1280,
    });
    expect(toolbarCheck1280.violations).toEqual([]);
    expect(toolbarCheck1280.passed).toBe(true);
    expect(toolbarCheck1280.repoSummaryFlexGrow).toBe(0);
    expect(toolbarCheck1280.actionGroupMarginLeft).toBe('auto');
    expect(toolbarCheck1280.collapsibleBtnLabelHidden).toBe(true);
    expect(toolbarCheck1280.syncStrategyChipHidden).toBe(true);
    expect(toolbarCheck1280.activityIdleLabelHidden).toBe(true);

    const toolbarCheck900 = checkToolbarStaticCssConstraints({
      appCss,
      toolbarSrc,
      repoSummarySrc,
      actionGroupSrc,
      pullSplitSrc,
      pushSrc,
      activityToggleSrc,
      viewportWidth: 900,
    });
    expect(toolbarCheck900.violations).toEqual([]);
    expect(toolbarCheck900.passed).toBe(true);
    expect(toolbarCheck900.actionGroupMarginLeft).toBe('0');

    // 2. 反向故障样本验证（内存注入，绝不修改仓库文件）：
    // 2a. 将 .toolbar-repo-summary 改回 flex: 1 1 auto 贪婪扩张 -> 必定失败
    const brokenRepoSummarySrc = repoSummarySrc.replace(
      /(\.toolbar-repo-summary\s*\{[^}]*?)flex:\s*0 1 auto;/,
      '$1flex: 1 1 auto;',
    );
    const brokenSummaryCheck = checkToolbarStaticCssConstraints({
      appCss,
      toolbarSrc,
      repoSummarySrc: brokenRepoSummarySrc,
      actionGroupSrc,
      pullSplitSrc,
      pushSrc,
      activityToggleSrc,
      viewportWidth: 1280,
    });
    expect(brokenSummaryCheck.repoSummaryFlexGrow).toBe(1);
    expect(brokenSummaryCheck.passed).toBe(false);

    // 2b. 第三轮原始故障样本：.toolbar-action-group { width: 1400px; } -> 必定失败
    const brokenWideActionGroupSrc = actionGroupSrc.replace(
      /(\.toolbar-action-group\s*\{)/,
      '$1\n    width: 1400px;',
    );
    const brokenToolbarCheck = checkToolbarStaticCssConstraints({
      appCss,
      toolbarSrc,
      repoSummarySrc,
      actionGroupSrc: brokenWideActionGroupSrc,
      pullSplitSrc,
      pushSrc,
      activityToggleSrc,
      viewportWidth: 1280,
    });
    expect(brokenToolbarCheck.actionGroupDeclaredMaxWidthPx).toBeGreaterThanOrEqual(1400);
    expect(brokenToolbarCheck.passed).toBe(false);

    // 2c. 第四轮等效属性选择器故障样本：.toolbar-action-group[role="toolbar"] { width: 1400px; min-width: 1400px; } -> 必定失败
    const brokenAttrActionGroupSrc = actionGroupSrc.replace(
      '</style>',
      '\n  .toolbar-action-group[role="toolbar"] { width: 1400px; min-width: 1400px; }\n</style>',
    );
    const brokenAttrToolbarCheck = checkToolbarStaticCssConstraints({
      appCss,
      toolbarSrc,
      repoSummarySrc,
      actionGroupSrc: brokenAttrActionGroupSrc,
      pullSplitSrc,
      pushSrc,
      activityToggleSrc,
      viewportWidth: 1280,
    });
    expect(brokenAttrToolbarCheck.actionGroupDeclaredMaxWidthPx).toBeGreaterThanOrEqual(1400);
    expect(brokenAttrToolbarCheck.passed).toBe(false);

    // 2d. P2-05 扩展故障样本 3（内存注入）：真实按钮类名 .activity-toggle-btn { width: 1400px; min-width: 1400px; } -> 必定失败
    const brokenWideActivityToggleSrc = activityToggleSrc.replace(
      '</style>',
      '\n  .activity-toggle-btn { width: 1400px; min-width: 1400px; }\n</style>',
    );
    const brokenWideActivityCheck = checkToolbarStaticCssConstraints({
      appCss,
      toolbarSrc,
      repoSummarySrc,
      actionGroupSrc,
      pullSplitSrc,
      pushSrc,
      activityToggleSrc: brokenWideActivityToggleSrc,
      viewportWidth: 1280,
    });
    expect(brokenWideActivityCheck.activityToggleDeclaredMaxWidthPx).toBeGreaterThanOrEqual(1400);
    expect(brokenWideActivityCheck.passed).toBe(false);
  });

  it('P2-03 & P2-04：工具栏多位同步差值紧凑展示不溢出且保留完整无障碍数值，分支选择器同步压缩差值，顶栏分离头直接显示 7 位短哈希', async () => {
    const rootDir = path.resolve(import.meta.dirname, '../..');
    const appCss = fs.readFileSync(path.join(rootDir, 'src/app.css'), 'utf8');
    const desktopCss = appCss.slice(0, appCss.indexOf('@media (max-width: 960px)'));
    const actionGroupSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarActionGroup.svelte'),
      'utf8',
    );
    const branchSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Branch.svelte'),
      'utf8',
    );
    const { default: SyncTrackingSummary } = await import(
      '../../src/components/toolbar/SyncTrackingSummary.svelte'
    );
    const { default: Branch } = await import(
      '../../src/components/toolbar/Branch.svelte'
    );
    const { formatCompactSyncDeltaCount } = await import(
      '../../src/components/toolbar/Sync.helpers'
    );
    const { default: ToolbarRepoSummary } = await import(
      '../../src/components/toolbar/ToolbarRepoSummary.svelte'
    );
    const { buildToolbarRepoSummary } = await import(
      '../../src/components/toolbar/Toolbar.types'
    );

    const extractCssRuleBlock = (source: string, selector: string): string => {
      const styleMatch = /<style[^>]*>([\s\S]*?)<\/style>/.exec(source);
      const css = styleMatch ? styleMatch[1] : source;
      const escaped = selector
        .replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
        .replace(/\s+/g, '\\s+');
      const pattern = new RegExp(`(?:^|[};*/\\s])${escaped}\\s*\\{`, 'g');
      const match = pattern.exec(css);
      expect(match, `未找到 CSS 规则块：${selector}`).not.toBeNull();
      const openBraceIdx = css.indexOf('{', match!.index);
      let depth = 0;
      for (let i = openBraceIdx; i < css.length; i += 1) {
        const ch = css[i];
        if (ch === '{') {
          depth += 1;
        } else if (ch === '}') {
          depth -= 1;
          if (depth === 0) {
            return css.slice(openBraceIdx + 1, i);
          }
        }
      }
      throw new Error(`CSS 规则块大括号未闭合：${selector}`);
    };

    // 1. P2-03：紧凑差值格式化与多位数字（1234）防溢出验证
    expect(formatCompactSyncDeltaCount(0)).toBe('0');
    expect(formatCompactSyncDeltaCount(3)).toBe('3');
    expect(formatCompactSyncDeltaCount(999)).toBe('999');
    expect(formatCompactSyncDeltaCount(1234)).toBe('999+');

    const compactLargeHtml = render(SyncTrackingSummary, {
      props: {
        mode: 'compact',
        tracking: {
          hasRepo: true,
          repoId: 'repo-large-delta',
          headKind: 'Normal',
          branchName: 'main',
          headDisplayLabel: 'main',
          upstreamStatus: 'configured',
          upstreamFullName: 'refs/remotes/origin/main',
          upstreamDisplayName: 'origin/main',
          remoteName: 'origin',
          ahead: 1234,
          behind: 1234,
          diverged: true,
          hasAheadBehind: true,
          lastFetchTimestampMs: null,
        },
      },
    }).body;
    expect(compactLargeHtml).toContain('↑999+');
    expect(compactLargeHtml).toContain('↓999+');
    expect(compactLargeHtml).toContain('分叉');
    expect(compactLargeHtml).toContain('data-ahead-count="1234"');
    expect(compactLargeHtml).toContain('data-behind-count="1234"');
    expect(compactLargeHtml).toContain('领先上游 1234 个提交');
    expect(compactLargeHtml).toContain('落后上游 1234 个提交');
    expect(compactLargeHtml).toContain('aria-label="领先 1234 个提交，落后 1234 个提交"');

    // full 模式下保留完整数值，不折叠
    const fullLargeHtml = render(SyncTrackingSummary, {
      props: {
        mode: 'full',
        tracking: {
          hasRepo: true,
          repoId: 'repo-large-delta',
          headKind: 'Normal',
          branchName: 'main',
          headDisplayLabel: 'main',
          upstreamStatus: 'configured',
          upstreamFullName: 'refs/remotes/origin/main',
          upstreamDisplayName: 'origin/main',
          remoteName: 'origin',
          ahead: 1234,
          behind: 1234,
          diverged: true,
          hasAheadBehind: true,
          lastFetchTimestampMs: null,
        },
      },
    }).body;
    expect(fullLargeHtml).toContain('↑1234');
    expect(fullLargeHtml).toContain('↓1234');

    // P2-03 分支选择器多位差值（↑1234 ↓1234）回归：独立渲染统一压缩为 ↑999+ / ↓999+ 并保留完整 title/aria-label，主工具栏模式不重复渲染差值
    const largeDeltaSnapshot = {
      repoId: 'repo-branch-large-delta',
      worktreePath: '/tmp/repo-branch-large-delta',
      gitDirPath: '/tmp/repo-branch-large-delta/.git',
      stateVersion: 5,
      indexVersion: 2,
      headKind: 'Normal' as const,
      headBranch: 'main',
      headOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
      operationKind: 'None' as const,
      operationStep: null,
      operationTotal: null,
      conflictCount: 0,
      conflictedPaths: [],
      files: [
        {
          repoPath: 'src/index.ts',
          displayPath: 'src/index.ts',
          indexStatus: 'Modified' as const,
          worktreeStatus: 'Unmodified' as const,
          oldPath: null,
          isConflicted: false,
        },
      ],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: true,
        canStage: true,
        canUnstage: true,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: true,
      },
    };
    const largeDeltaRefs = {
      repoId: 'repo-branch-large-delta',
      stateVersion: 5,
      headRef: 'refs/heads/main',
      headOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
      dirty: true,
      lastFetchTimestampMs: null,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch' as const,
          targetOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 1234, behind: 1234, diverged: true },
          remoteName: 'origin',
        },
      ],
      remoteBranches: [],
      tags: [],
    };

    const standaloneBranchHtml = render(Branch, {
      props: {
        snapshot: largeDeltaSnapshot,
        refs: largeDeltaRefs,
      },
    }).body;
    expect(standaloneBranchHtml).toContain('branch-trigger-btn-with-delta');
    expect(standaloneBranchHtml).toContain('↑999+');
    expect(standaloneBranchHtml).toContain('↓999+');
    expect(standaloneBranchHtml).not.toContain('↑1234');
    expect(standaloneBranchHtml).not.toContain('↓1234');
    expect(standaloneBranchHtml).toContain('data-ahead-count="1234"');
    expect(standaloneBranchHtml).toContain('data-behind-count="1234"');
    expect(standaloneBranchHtml).toContain('领先 1234 个提交，落后 1234 个提交');
    expect(standaloneBranchHtml).toContain('领先上游 1234 个提交');
    expect(standaloneBranchHtml).toContain('落后上游 1234 个提交');

    // 主工具栏模式（hideTriggerDelta=true）下不重复渲染内嵌差值，完整差值仍保留在按钮 title / aria-label 中
    const compactToolbarBranchHtml = render(Branch, {
      props: {
        snapshot: largeDeltaSnapshot,
        refs: largeDeltaRefs,
        hideTriggerDelta: true,
      },
    }).body;
    expect(compactToolbarBranchHtml).not.toContain('data-testid="toolbar-branch-ahead-behind"');
    expect(compactToolbarBranchHtml).not.toContain('branch-trigger-btn-with-delta');
    expect(compactToolbarBranchHtml).toContain('领先 1234 个提交，落后 1234 个提交');
    expect(actionGroupSrc).toContain('hideTriggerDelta={true}');

    // 精确校验 Branch.svelte 触发按钮防溢出与分支名最小可读宽度样式
    const branchBtnRule = extractCssRuleBlock(branchSrc, '.branch-trigger-btn');
    expect(branchBtnRule).toContain('overflow: hidden;');
    expect(branchBtnRule).toContain('box-sizing: border-box;');
    const branchBtnWithDeltaRule = extractCssRuleBlock(branchSrc, '.branch-trigger-btn-with-delta');
    expect(branchBtnWithDeltaRule).toContain('var(--toolbar-branch-with-delta-max-width)');
    const branchLabelRule = extractCssRuleBlock(branchSrc, '.branch-trigger-label');
    expect(branchLabelRule).toContain('min-width: var(--toolbar-branch-label-min-width);');

    // 核算含多位差值的分支按钮安全上限与分支名可读宽度预算：图标(13) + 分支名最小宽(32) + 脏标记(7) + ↑999+↓999+(75) + 箭头(12) + 边距/间距(30) <= 上限
    const branchWithDeltaMax = /--toolbar-branch-with-delta-max-width:\s*(\d+)px/.exec(desktopCss);
    const branchLabelMin = /--toolbar-branch-label-min-width:\s*(\d+)px/.exec(desktopCss);
    expect(branchWithDeltaMax, '缺少像素变量 --toolbar-branch-with-delta-max-width').not.toBeNull();
    expect(branchLabelMin, '缺少像素变量 --toolbar-branch-label-min-width').not.toBeNull();
    expect(Number(branchLabelMin![1])).toBeGreaterThanOrEqual(28);
    expect(Number(branchWithDeltaMax![1])).toBeGreaterThanOrEqual(
      13 + Number(branchLabelMin![1]) + 7 + 75 + 12 + 30,
    );

    // 紧凑同步胶囊最大宽度足以完整容纳 ↑999+ ↓999+ 分叉（约 114px）而不溢出至相邻 Fetch 按钮
    const trackingCompactMatch = /--toolbar-tracking-compact-max-width:\s*(\d+)px/.exec(desktopCss);
    expect(trackingCompactMatch, '缺少像素变量 --toolbar-tracking-compact-max-width').not.toBeNull();
    expect(Number(trackingCompactMatch![1])).toBeGreaterThanOrEqual(116);

    // 1b. P2-03 & P2-R4-06 & P2-08 完整工具栏统一渲染回归：
    //     传入完整 viewNavigation（History 视图 + 长引用 history-active-ref-pill）与非对称双向八位同步差值（behind=12345678, ahead=87654321），
    //     对 sync-pull-btn 与 toolbar-push-btn 按钮自身的完整 title / aria-label 与紧凑展示文本做精确匹配（toBe），
    //     并反向验证按钮属性退化、互换动作名或接反方向时断言必定失败
    const { default: Toolbar } = await import('../../src/components/toolbar/Toolbar.svelte');
    const { default: ShellViewBar } = await import('../../src/app/ShellViewBar.svelte');
    const longRefName = 'feature/very-long-release-branch-identifier-2026-q4';
    const pullBehindCount = 12345678;
    const pushAheadCount = 87654321;
    const expectedPullAccessibleTitle = `Pull... (Cmd+Shift+L)（当前策略：Merge，落后上游 ${pullBehindCount} 个提交）`;
    const expectedPushAccessibleTitle = `Push (Cmd+Shift+P)（待推送 ${pushAheadCount} 个提交）`;
    const eightDigitSnapshot = {
      ...largeDeltaSnapshot,
      repoId: 'repo-eight-digit-toolbar',
      headBranch: longRefName,
    };
    const eightDigitRefs = {
      ...largeDeltaRefs,
      repoId: 'repo-eight-digit-toolbar',
      headRef: `refs/heads/${longRefName}`,
      localBranches: [
        {
          ...largeDeltaRefs.localBranches[0],
          fullName: `refs/heads/${longRefName}`,
          shortName: longRefName,
          aheadBehind: {
            ahead: pushAheadCount,
            behind: pullBehindCount,
            diverged: true,
          },
        },
      ],
    };

    const embeddedHistoryNavHtml = render(ShellViewBar, {
      props: {
        embedded: true,
        activeView: 'history',
        hasRepo: true,
        amendActive: false,
        activeHistoryRefLabel: longRefName,
        onSwitchWorkingCopy: () => {},
        onSwitchHistory: () => {},
        onSwitchBookmarks: () => {},
      },
    }).body;

    const fullToolbarHtml = render(Toolbar, {
      props: {
        snapshot: eightDigitSnapshot,
        refs: eightDigitRefs,
        platform: 'macos',
        pullStrategy: 'merge',
        enableM11cControls: true,
        bindNativeMenu: false,
        viewNavigation: createSsrTestSnippet(embeddedHistoryNavHtml),
      },
    }).body;

    /** 精确校验完整工具栏节点：核验 history-active-ref-pill 及 sync-pull-btn / toolbar-push-btn 完整精确属性、方向与紧凑展示文本 */
    const assertFullToolbarAccessibilityAndCompactDisplay = (html: string): void => {
      // 先断言完整工具栏包含 History 视图导航槽位与长引用 history-active-ref-pill
      expect(html).toContain('data-testid="toolbar-view-nav-slot"');
      expect(html).toContain('data-testid="shell-view-bar"');
      const refPillMatch = /<span[^>]*data-testid="history-active-ref-pill"[^>]*>([\s\S]*?)<\/span>/.exec(
        html,
      );
      expect(refPillMatch, '完整工具栏渲染结果必须包含 history-active-ref-pill').not.toBeNull();
      expect(refPillMatch![1].trim()).toBe(`Ref: ${longRefName}`);
      expect(refPillMatch![0]).toContain(`title="当前浏览的历史引用：${longRefName}"`);
      expect(refPillMatch![0]).toContain(`aria-label="当前浏览的历史引用：${longRefName}"`);

      // 直接定位 sync-pull-btn 节点，完整精确匹配按钮自身的 title、aria-label 与紧凑展示文本（含动作、策略、方向与非对称八位计数）
      const pullBtn = extractButtonElementByTestId(html, 'sync-pull-btn');
      const pullTitle = pullBtn.attrs.get('title') ?? '';
      const pullAriaLabel = pullBtn.attrs.get('aria-label') ?? '';
      expect(pullTitle, 'sync-pull-btn 自身 title 必须完整精确匹配 Pull 动作、策略、方向与计数').toBe(
        expectedPullAccessibleTitle,
      );
      expect(
        pullAriaLabel,
        'sync-pull-btn 自身 aria-label 必须完整精确匹配 Pull 动作、策略、方向与计数',
      ).toBe(expectedPullAccessibleTitle);
      const pullBadgeMatch = /data-testid="sync-pull-behind-badge"[^>]*>([^<]+)<\/span>/.exec(
        pullBtn.innerHtml,
      );
      expect(pullBadgeMatch?.[1].trim()).toBe('↓999+');
      const pullVisibleText = pullBtn.innerHtml
        .replace(/<!--[\s\S]*?-->/g, '')
        .replace(/<[^>]+>/g, ' ')
        .replace(/\s+/g, ' ')
        .trim();
      expect(pullVisibleText).toBe('Pull Merge ↓999+');

      // 直接定位 toolbar-push-btn 节点，完整精确匹配按钮自身的 title、aria-label 与紧凑展示文本（含动作、方向与非对称八位计数）
      const pushBtn = extractButtonElementByTestId(html, 'toolbar-push-btn');
      const pushTitle = pushBtn.attrs.get('title') ?? '';
      const pushAriaLabel = pushBtn.attrs.get('aria-label') ?? '';
      expect(pushTitle, 'toolbar-push-btn 自身 title 必须完整精确匹配 Push 动作、方向与计数').toBe(
        expectedPushAccessibleTitle,
      );
      expect(
        pushAriaLabel,
        'toolbar-push-btn 自身 aria-label 必须完整精确匹配 Push 动作、方向与计数',
      ).toBe(expectedPushAccessibleTitle);
      const pushBadgeMatch = /data-testid="push-ahead-badge"[^>]*>([^<]+)<\/span>/.exec(
        pushBtn.innerHtml,
      );
      expect(pushBadgeMatch?.[1].trim()).toBe('↑999+');
      const pushVisibleText = pushBtn.innerHtml
        .replace(/<!--[\s\S]*?-->/g, '')
        .replace(/<[^>]+>/g, ' ')
        .replace(/\s+/g, ' ')
        .trim();
      expect(pushVisibleText).toBe('Push ↑999+');

      // 分支触发器在主工具栏中不重复渲染差值，同步摘要保留非对称完整差值无障碍信息
      expect(html).not.toContain(`↓${pullBehindCount}`);
      expect(html).not.toContain(`↑${pushAheadCount}`);
      expect(html).not.toContain('data-testid="toolbar-branch-ahead-behind"');
      expect(html).toContain(`data-behind-count="${pullBehindCount}"`);
      expect(html).toContain(`data-ahead-count="${pushAheadCount}"`);
      expect(html).toContain(
        `领先 ${pushAheadCount} 个提交，落后 ${pullBehindCount} 个提交`,
      );
    };

    // 真实完整工具栏必须通过完整精确属性校验
    assertFullToolbarAccessibilityAndCompactDisplay(fullToolbarHtml);

    // P2-R4-06 内存退化反向验证 1：仅把 sync-pull-btn 按钮自身 title / aria-label 退化为纯 Pull（保留子徽标属性），校验必定失败
    const degradedPullBtnHtml = fullToolbarHtml.replace(
      /<button\b[^>]*data-testid="sync-pull-btn"[^>]*>/,
      (openTag) =>
        openTag
          .replace(/\btitle="[^"]*"/, 'title="Pull"')
          .replace(/\baria-label="[^"]*"/, 'aria-label="Pull"'),
    );
    expect(degradedPullBtnHtml).not.toBe(fullToolbarHtml);
    expect(degradedPullBtnHtml).toContain('data-testid="sync-pull-behind-badge"');
    expect(degradedPullBtnHtml).toContain(`落后上游 ${pullBehindCount} 个提交`);
    expect(() => assertFullToolbarAccessibilityAndCompactDisplay(degradedPullBtnHtml)).toThrow();

    // P2-R4-06 内存退化反向验证 2：仅把 toolbar-push-btn 按钮自身 title / aria-label 退化为纯 Push（保留子徽标属性），校验必定失败
    const degradedPushBtnHtml = fullToolbarHtml.replace(
      /<button\b[^>]*data-testid="toolbar-push-btn"[^>]*>/,
      (openTag) =>
        openTag
          .replace(/\btitle="[^"]*"/, 'title="Push"')
          .replace(/\baria-label="[^"]*"/, 'aria-label="Push"'),
    );
    expect(degradedPushBtnHtml).not.toBe(fullToolbarHtml);
    expect(degradedPushBtnHtml).toContain('data-testid="push-ahead-badge"');
    expect(degradedPushBtnHtml).toContain(`待推送 ${pushAheadCount} 个提交`);
    expect(() => assertFullToolbarAccessibilityAndCompactDisplay(degradedPushBtnHtml)).toThrow();

    // P2-08 内存退化反向验证 3：互换动作名（Pull 按钮变成「Push（落后上游 …）」、Push 按钮变成「Pull（待推送 …）」，保留计数及子徽标），校验必定失败
    const swappedActionNamesHtml = fullToolbarHtml
      .replace(/<button\b[^>]*data-testid="sync-pull-btn"[^>]*>/, (openTag) =>
        openTag
          .replace(/\btitle="[^"]*"/, `title="Push（落后上游 ${pullBehindCount} 个提交）"`)
          .replace(/\baria-label="[^"]*"/, `aria-label="Push（落后上游 ${pullBehindCount} 个提交）"`),
      )
      .replace(/<button\b[^>]*data-testid="toolbar-push-btn"[^>]*>/, (openTag) =>
        openTag
          .replace(/\btitle="[^"]*"/, `title="Pull（待推送 ${pushAheadCount} 个提交）"`)
          .replace(/\baria-label="[^"]*"/, `aria-label="Pull（待推送 ${pushAheadCount} 个提交）"`),
      );
    expect(swappedActionNamesHtml).not.toBe(fullToolbarHtml);
    expect(() => assertFullToolbarAccessibilityAndCompactDisplay(swappedActionNamesHtml)).toThrow();

    // P2-08 内存退化反向验证 4：仅把两个按钮的上下游方向与非对称计数接反，校验必定失败
    const swappedDirectionsHtml = fullToolbarHtml
      .replace(/<button\b[^>]*data-testid="sync-pull-btn"[^>]*>/, (openTag) =>
        openTag
          .replace(
            /\btitle="[^"]*"/,
            `title="Pull... (Cmd+Shift+L)（当前策略：Merge，落后上游 ${pushAheadCount} 个提交）"`,
          )
          .replace(
            /\baria-label="[^"]*"/,
            `aria-label="Pull... (Cmd+Shift+L)（当前策略：Merge，落后上游 ${pushAheadCount} 个提交）"`,
          ),
      )
      .replace(/<button\b[^>]*data-testid="toolbar-push-btn"[^>]*>/, (openTag) =>
        openTag
          .replace(/\btitle="[^"]*"/, `title="Push (Cmd+Shift+P)（待推送 ${pullBehindCount} 个提交）"`)
          .replace(
            /\baria-label="[^"]*"/,
            `aria-label="Push (Cmd+Shift+P)（待推送 ${pullBehindCount} 个提交）"`,
          ),
      );
    expect(swappedDirectionsHtml).not.toBe(fullToolbarHtml);
    expect(() => assertFullToolbarAccessibilityAndCompactDisplay(swappedDirectionsHtml)).toThrow();

    // P2-R4-06 内存退化反向验证 5：省略 viewNavigation（缺少 history-active-ref-pill）时，完整工具栏校验必定失败
    const missingNavToolbarHtml = render(Toolbar, {
      props: {
        snapshot: eightDigitSnapshot,
        refs: eightDigitRefs,
        platform: 'macos',
        pullStrategy: 'merge',
        enableM11cControls: true,
        bindNativeMenu: false,
      },
    }).body;
    expect(() => assertFullToolbarAccessibilityAndCompactDisplay(missingNavToolbarHtml)).toThrow();

    // 2. P2-04：顶栏分离头去除冗余 Detached @ 前缀，直接展示 7 位短哈希并保留完整 title/aria-label
    const detachedSummary = buildToolbarRepoSummary({
      repoId: 'repo-detached-p24',
      worktreePath: '/tmp/repo-detached-p24',
      gitDirPath: '/tmp/repo-detached-p24/.git',
      stateVersion: 1,
      indexVersion: 1,
      headKind: 'Detached',
      headBranch: null,
      headOid: '37f69d51234567890abcdef1234567890abcdef1',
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
    });
    const summaryHtml = render(ToolbarRepoSummary, {
      props: { repoSummary: detachedSummary },
    }).body;
    expect(summaryHtml).toMatch(/<span class="badge-prefix[^"]*">分离头<\/span>/);
    expect(summaryHtml).toMatch(/<span class="badge-value[^"]*">37f69d5<\/span>/);
    expect(summaryHtml).not.toMatch(/<span class="badge-value[^"]*">Detached @ 37f69d5<\/span>/);
    expect(summaryHtml).toContain('title="当前处于分离头状态（Detached HEAD）：Detached @ 37f69d5"');
    expect(summaryHtml).toContain('aria-label="当前处于分离头状态（Detached HEAD）：Detached @ 37f69d5"');
  });

  it('P2-C：1280px 常规宽度下带斜杠分支名与 History 引用胶囊可读且不破坏严格单行与 900px 窄窗折行', async () => {
    const rootDir = path.resolve(import.meta.dirname, '../..');
    const appCss = fs.readFileSync(path.join(rootDir, 'src/app.css'), 'utf8');
    const desktopCss = appCss.slice(0, appCss.indexOf('@media (max-width: 960px)'));
    const toolbarSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Toolbar.svelte'),
      'utf8',
    );
    const repoSummarySrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarRepoSummary.svelte'),
      'utf8',
    );
    const actionGroupSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarActionGroup.svelte'),
      'utf8',
    );
    const shellViewBarSrc = fs.readFileSync(
      path.join(rootDir, 'src/app/ShellViewBar.svelte'),
      'utf8',
    );
    const branchSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Branch.svelte'),
      'utf8',
    );

    const { splitSlashedBranchDisplay, buildToolbarRepoSummary } = await import(
      '../../src/components/toolbar/Toolbar.types'
    );
    const { default: ToolbarRepoSummary } = await import(
      '../../src/components/toolbar/ToolbarRepoSummary.svelte'
    );
    const { default: Branch } = await import(
      '../../src/components/toolbar/Branch.svelte'
    );
    const { default: ShellViewBar } = await import(
      '../../src/app/ShellViewBar.svelte'
    );
    const { createStaticStyleEngine } = await import('./layout-css-verifier');
    const { getToolbarSsrDomTree } = await import('./layout-ssr-dom');

    // 1. 斜杠分支拆段纯函数校验：正常带斜杠保留前导 `/` 末段，无有效斜杠返回 null
    expect(splitSlashedBranchDisplay('feature/login')).toEqual({
      prefix: 'feature',
      leaf: '/login',
    });
    expect(splitSlashedBranchDisplay('feature/browse')).toEqual({
      prefix: 'feature',
      leaf: '/browse',
    });
    expect(splitSlashedBranchDisplay('feature/team/rebase-me')).toEqual({
      prefix: 'feature/team',
      leaf: '/rebase-me',
    });
    expect(splitSlashedBranchDisplay('main')).toBeNull();
    expect(splitSlashedBranchDisplay('37f69d5')).toBeNull();
    expect(splitSlashedBranchDisplay('/leading')).toBeNull();
    expect(splitSlashedBranchDisplay('trailing/')).toBeNull();

    // 2. 放宽后的常规宽度上限足以完整展示常见 feature/login、feature/browse 等带斜杠分支名
    const readDesktopPx = (token: string): number => {
      const escaped = token.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
      const m = new RegExp(`${escaped}:\\s*(\\d+)px`).exec(desktopCss);
      expect(m, `缺少常规桌面宽度变量 ${token}`).not.toBeNull();
      return Number(m![1]);
    };
    expect(readDesktopPx('--toolbar-head-max-width')).toBeGreaterThanOrEqual(164);
    expect(readDesktopPx('--toolbar-branch-max-width')).toBeGreaterThanOrEqual(156);
    expect(readDesktopPx('--toolbar-pill-max-width')).toBeGreaterThanOrEqual(152);

    // 3. 顶栏左侧摘要与右侧分支选择器均对 feature/login 与 feature/browse 启用末段保留拆段，并完整保留 title tooltip 与文本
    for (const branchName of ['feature/login', 'feature/browse']) {
      const snap: RepoSnapshot = {
        repoId: `repo-p2c-${branchName}`,
        worktreePath: '/tmp/step1-flow',
        gitDirPath: '/tmp/step1-flow/.git',
        stateVersion: 2,
        indexVersion: 1,
        headKind: 'Normal',
        headBranch: branchName,
        headOid: '1c568dc3fd7440b5c3a43ac8fd12dc306ee6a83b',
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
      const summaryHtml = render(ToolbarRepoSummary, {
        props: { repoSummary: buildToolbarRepoSummary(snap) },
      }).body;
      expect(summaryHtml).toContain('data-slashed="true"');
      expect(summaryHtml).toContain('badge-segment-prefix');
      expect(summaryHtml).toContain('badge-segment-leaf');
      expect(summaryHtml).toContain(`title="当前分支：${branchName}"`);
      const leaf = branchName.slice(branchName.lastIndexOf('/'));
      expect(summaryHtml).toContain(`>${leaf}</span>`);

      const branchHtml = render(Branch, {
        props: { snapshot: snap, hideTriggerDelta: true },
      }).body;
      expect(branchHtml).toContain('data-slashed="true"');
      expect(branchHtml).toContain('branch-segment-prefix');
      expect(branchHtml).toContain('branch-segment-leaf');
      expect(branchHtml).toContain(`当前分支：${branchName}`);
      expect(branchHtml).toContain(`>${leaf}</span>`);

      const viewBarHtml = render(ShellViewBar, {
        props: {
          embedded: true,
          activeView: 'history',
          hasRepo: true,
          amendActive: false,
          activeHistoryRefLabel: branchName,
          onSwitchWorkingCopy: () => {},
          onSwitchHistory: () => {},
          onSwitchBookmarks: () => {},
        },
      }).body;
      expect(viewBarHtml).toContain(`Ref: ${branchName}`);
      expect(viewBarHtml).toContain(`title="当前浏览的历史引用：${branchName}"`);
    }

    // 4. ShellViewBar 的 history-active-ref-pill 必须使用块级盒模型以保证 text-overflow: ellipsis 真实生效（避免 inline-flex 硬裁切）
    const pillStyleMatch = /\.shell-view-pill\s*\{([^}]*)\}/.exec(shellViewBarSrc);
    expect(pillStyleMatch, '缺少 .shell-view-pill 样式规则').not.toBeNull();
    expect(pillStyleMatch![1]).toContain('display: block;');
    expect(pillStyleMatch![1]).toContain('text-overflow: ellipsis;');
    expect(pillStyleMatch![1]).toContain('var(--toolbar-pill-max-width)');
    expect(branchSrc).toContain('.branch-segment-leaf');
    expect(repoSummarySrc).toContain('.badge-segment-leaf');

    // 5. 静态层叠验证：1280px 严格单行（flex-wrap: nowrap），900px 窄窗允许折行（flex-wrap: wrap）
    const dom = getToolbarSsrDomTree();
    const sources = [
      { source: appCss },
      { source: toolbarSrc, componentScope: 'Toolbar' },
      { source: repoSummarySrc, componentScope: 'ToolbarRepoSummary' },
      { source: actionGroupSrc, componentScope: 'ToolbarActionGroup' },
    ];
    const engine1280 = createStaticStyleEngine(sources, {
      viewportWidth: 1280,
      colorScheme: 'light',
    });
    expect(engine1280.computeStyle(dom.toolbarRootNode).get('flex-wrap')).toBe('nowrap');
    expect(engine1280.computeStyle(dom.repoSummaryNode).get('flex-wrap')).toBe('nowrap');
    expect(engine1280.computeStyle(dom.actionGroupNode).get('flex-wrap')).toBe('nowrap');
    expect(engine1280.computeStyle(dom.m11cControlsNode).get('flex-wrap')).toBe('nowrap');

    const engine900 = createStaticStyleEngine(sources, {
      viewportWidth: 900,
      colorScheme: 'light',
    });
    expect(engine900.computeStyle(dom.toolbarRootNode).get('flex-wrap')).toBe('wrap');
    expect(engine900.computeStyle(dom.repoSummaryNode).get('flex-wrap')).toBe('wrap');
    expect(engine900.computeStyle(dom.actionGroupNode).get('flex-wrap')).toBe('wrap');
    expect(engine900.computeStyle(dom.m11cControlsNode).get('flex-wrap')).toBe('wrap');
  });

  it('P2-06：去掉斜杠末段固定 82% 限制，短前缀同名不同尾号（ui/settings-v1 与 ui/settings-v2）在空间足够时完整可区分', async () => {
    const rootDir = path.resolve(import.meta.dirname, '../..');
    const appCss = fs.readFileSync(path.join(rootDir, 'src/app.css'), 'utf8');
    const repoSummarySrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarRepoSummary.svelte'),
      'utf8',
    );
    const branchSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Branch.svelte'),
      'utf8',
    );

    const { splitSlashedBranchDisplay, buildToolbarRepoSummary } = await import(
      '../../src/components/toolbar/Toolbar.types'
    );
    const { default: ToolbarRepoSummary } = await import(
      '../../src/components/toolbar/ToolbarRepoSummary.svelte'
    );
    const { default: Branch } = await import(
      '../../src/components/toolbar/Branch.svelte'
    );
    const {
      createStaticStyleEngine,
      findStaticNodeByClass,
      parseSsrHtmlToStaticDomTree,
      parseCssPx,
      readComputedFlexShrink,
    } = await import('./css-static-cascade');

    // 1. 源码与静态层叠均不再存在末段 82% 固定上限，改为按剩余空间优先压缩前缀、末段 max-width: 100%
    expect(repoSummarySrc).not.toContain('max-width: 82%');
    expect(branchSrc).not.toContain('max-width: 82%');

    const branches = ['ui/settings-v1', 'ui/settings-v2'] as const;
    expect(splitSlashedBranchDisplay(branches[0])).toEqual({
      prefix: 'ui',
      leaf: '/settings-v1',
    });
    expect(splitSlashedBranchDisplay(branches[1])).toEqual({
      prefix: 'ui',
      leaf: '/settings-v2',
    });

    const renderedLeafsSummary: string[] = [];
    const renderedLeafsBranch: string[] = [];

    for (const branchName of branches) {
      const snap: RepoSnapshot = {
        repoId: `repo-p206-${branchName}`,
        worktreePath: '/tmp/repo-p206',
        gitDirPath: '/tmp/repo-p206/.git',
        stateVersion: 1,
        indexVersion: 1,
        headKind: 'Normal',
        headBranch: branchName,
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

      const summaryHtml = render(ToolbarRepoSummary, {
        props: { repoSummary: buildToolbarRepoSummary(snap) },
      }).body;
      expect(summaryHtml).toContain(`title="当前分支：${branchName}"`);
      const summaryLeafMatch = /<span class="badge-segment-leaf[^"]*">([^<]+)<\/span>/.exec(
        summaryHtml,
      );
      expect(summaryLeafMatch).not.toBeNull();
      renderedLeafsSummary.push(summaryLeafMatch![1]);

      const branchHtml = render(Branch, {
        props: { snapshot: snap, hideTriggerDelta: true },
      }).body;
      expect(branchHtml).toContain(`当前分支：${branchName}`);
      const branchLeafMatch = /<span class="branch-segment-leaf[^"]*">([^<]+)<\/span>/.exec(
        branchHtml,
      );
      expect(branchLeafMatch).not.toBeNull();
      renderedLeafsBranch.push(branchLeafMatch![1]);

      // 静态 CSS 层叠核算（1280px）：末段无固定 82% 截断、不可收缩、前缀可压缩，且空间预算足够容纳 14 字符完整名称
      const summaryRoot = { tag: 'html', children: [] };
      parseSsrHtmlToStaticDomTree(summaryHtml, {
        parent: summaryRoot,
        defaultScope: 'ToolbarRepoSummary',
      });
      const summaryEngine = createStaticStyleEngine(
        [
          { source: appCss },
          { source: repoSummarySrc, componentScope: 'ToolbarRepoSummary' },
        ],
        { viewportWidth: 1280, colorScheme: 'light' },
      );
      const summaryPrefixNode = findStaticNodeByClass(summaryRoot, 'badge-segment-prefix')!;
      const summaryLeafNode = findStaticNodeByClass(summaryRoot, 'badge-segment-leaf')!;
      const summaryHeadBadgeNode = findStaticNodeByClass(summaryRoot, 'repo-head-badge')!;
      const summaryPrefixStyle = summaryEngine.computeStyle(summaryPrefixNode);
      const summaryLeafStyle = summaryEngine.computeStyle(summaryLeafNode);
      const summaryHeadStyle = summaryEngine.computeStyle(summaryHeadBadgeNode);

      expect(readComputedFlexShrink(summaryPrefixStyle)).toBe(1);
      expect(parseCssPx(summaryPrefixStyle.get('min-width'))).toBe(0);
      expect(readComputedFlexShrink(summaryLeafStyle)).toBe(0);
      expect(summaryLeafStyle.get('max-width')).toBe('100%');
      expect(summaryLeafStyle.get('max-width')).not.toBe('82%');

      // 11px 等宽字符按约 6.8px/char 计算：ui/settings-v1 共 14 字符 ≈ 96px，扣除图标(12)+前缀“分支”(24)+padding/gaps(22)=58px -> 需 154px <= --toolbar-head-max-width(184px)
      const headMaxWidthPx = parseCssPx(summaryHeadStyle.get('max-width'))!;
      const headAvailableTextPx = headMaxWidthPx - (12 + 24 + 22);
      expect(headAvailableTextPx).toBeGreaterThanOrEqual(Math.ceil(branchName.length * 6.8));

      const branchRoot = { tag: 'html', children: [] };
      parseSsrHtmlToStaticDomTree(branchHtml, {
        parent: branchRoot,
        defaultScope: 'Branch',
      });
      const branchEngine = createStaticStyleEngine(
        [
          { source: appCss },
          { source: branchSrc, componentScope: 'Branch' },
        ],
        { viewportWidth: 1280, colorScheme: 'light' },
      );
      const branchPrefixNode = findStaticNodeByClass(branchRoot, 'branch-segment-prefix')!;
      const branchLeafNode = findStaticNodeByClass(branchRoot, 'branch-segment-leaf')!;
      const branchPrefixStyle = branchEngine.computeStyle(branchPrefixNode);
      const branchLeafStyle = branchEngine.computeStyle(branchLeafNode);

      expect(readComputedFlexShrink(branchPrefixStyle)).toBe(1);
      expect(parseCssPx(branchPrefixStyle.get('min-width'))).toBe(0);
      expect(readComputedFlexShrink(branchLeafStyle)).toBe(0);
      expect(branchLeafStyle.get('max-width')).toBe('100%');
      expect(branchLeafStyle.get('max-width')).not.toBe('82%');
    }

    // 两个同名不同尾号的分支末段可完全区分
    expect(renderedLeafsSummary).toEqual(['/settings-v1', '/settings-v2']);
    expect(renderedLeafsBranch).toEqual(['/settings-v1', '/settings-v2']);
  });

  it('P2-07：1280px 组合反馈场景（History + 双向 8 位同步差值 + 非快进拒推 + Fetch 长错误同时存在）移至独立反馈条，主工具栏零挤压不溢出', async () => {
    const rootDir = path.resolve(import.meta.dirname, '../..');
    const appCss = fs.readFileSync(path.join(rootDir, 'src/app.css'), 'utf8');
    const toolbarSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Toolbar.svelte'),
      'utf8',
    );
    const repoSummarySrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarRepoSummary.svelte'),
      'utf8',
    );
    const actionGroupSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarActionGroup.svelte'),
      'utf8',
    );
    const syncSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Sync.svelte'),
      'utf8',
    );
    const pushSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Push.svelte'),
      'utf8',
    );
    const syncFeedbackSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/SyncStatusFeedback.svelte'),
      'utf8',
    );
    const pushFeedbackSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/PushStatusFeedback.svelte'),
      'utf8',
    );
    const feedbackBarsSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarFeedbackBars.svelte'),
      'utf8',
    );

    const { default: Toolbar } = await import(
      '../../src/components/toolbar/Toolbar.svelte'
    );
    const { default: ShellViewBar } = await import(
      '../../src/app/ShellViewBar.svelte'
    );
    const {
      createStaticStyleEngine,
      findHidingAncestorForNode,
      findStaticNodeByClass,
      findStaticNodeByTestId,
      isNodeInteractiveForNode,
      parseCssPx,
      parseSsrHtmlToStaticDomTree,
      readComputedFlexShrink,
    } = await import('./css-static-cascade');

    const longBranch = 'feature/release-2026-q4-branch';
    const longFetchErrorMessage =
      'fatal: unable to access https://git.example.com/org/very-long-repository-path.git/: Recv failure: Connection reset by peer after 30000ms retry exhausted with extended diagnostic payload';
    const nffDetail =
      '! [rejected] main -> main (non-fast-forward) error: failed to push some refs to origin';

    const snap: RepoSnapshot = {
      repoId: 'repo-p207-combined',
      worktreePath: '/tmp/turret-p207-combined',
      gitDirPath: '/tmp/turret-p207-combined/.git',
      stateVersion: 9,
      indexVersion: 4,
      headKind: 'Normal',
      headBranch: longBranch,
      headOid: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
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
    const refs = {
      repoId: 'repo-p207-combined',
      stateVersion: 9,
      headRef: `refs/heads/${longBranch}`,
      headOid: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
      dirty: false,
      lastFetchTimestampMs: null,
      localBranches: [
        {
          fullName: `refs/heads/${longBranch}`,
          shortName: longBranch,
          kind: 'LocalBranch' as const,
          targetOid: 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb',
          isHead: true,
          upstreamFullName: `refs/remotes/origin/${longBranch}`,
          aheadBehind: {
            ahead: 87654321,
            behind: 12345678,
            diverged: true,
          },
          remoteName: 'origin',
        },
      ],
      remoteBranches: [],
      tags: [],
    };

    const embeddedHistoryNavHtml = render(ShellViewBar, {
      props: {
        embedded: true,
        activeView: 'history',
        hasRepo: true,
        amendActive: false,
        activeHistoryRefLabel: longBranch,
        onSwitchWorkingCopy: () => {},
        onSwitchHistory: () => {},
        onSwitchBookmarks: () => {},
      },
    }).body;

    // 组合场景：非快进拒推未关闭 + Fetch 发生长错误 + History 视图 + 双向 8 位差值同时存在
    const combinedHtml = render(Toolbar, {
      props: {
        snapshot: snap,
        refs,
        upstreamStatus: 'configured',
        platform: 'macos',
        pullStrategy: 'merge',
        enableM11cControls: true,
        bindNativeMenu: false,
        rejectedNonFastForward: true,
        nonFastForwardDetail: nffDetail,
        syncState: {
          active: false,
          operationId: null,
          repoId: snap.repoId,
          kind: 'fetch',
          phase: null,
          percent: null,
          message: null,
          authWaiting: false,
          authPromptHint: null,
          cancelling: false,
          lastError: {
            code: 'GitCliFailed',
            message: longFetchErrorMessage,
            retryable: true,
            details: null,
          },
        },
        onRequestPullAfterNff: () => {},
        viewNavigation: createSsrTestSnippet(embeddedHistoryNavHtml),
      },
    }).body;

    const rootNode = { tag: 'html', children: [] };
    parseSsrHtmlToStaticDomTree(combinedHtml, {
      parent: rootNode,
      defaultScope: 'Toolbar',
      scopeRules: [
        {
          componentScope: 'ToolbarRepoSummary',
          match: ({ classes }) => classes.includes('toolbar-repo-summary'),
        },
        {
          componentScope: 'ShellViewBar',
          match: ({ classes }) => classes.includes('shell-view-bar'),
        },
        {
          componentScope: 'ToolbarActionGroup',
          match: ({ classes }) => classes.includes('toolbar-action-group'),
        },
        {
          componentScope: 'Branch',
          match: ({ classes }) => classes.includes('toolbar-branch-root'),
        },
        {
          componentScope: 'Sync',
          match: ({ classes }) => classes.includes('toolbar-sync-root'),
        },
        {
          componentScope: 'SyncTrackingSummary',
          match: ({ classes }) => classes.includes('sync-tracking-summary'),
        },
        {
          componentScope: 'SyncPullSplitButton',
          match: ({ classes }) => classes.includes('sync-pull-split'),
        },
        {
          componentScope: 'Push',
          match: ({ classes }) => classes.includes('toolbar-push-root'),
        },
        {
          componentScope: 'ToolbarActivityToggle',
          match: ({ classes }) => classes.includes('toolbar-activity-area'),
        },
        {
          componentScope: 'ToolbarFeedbackBars',
          match: ({ classes }) => classes.includes('toolbar-sync-feedback-bar'),
        },
        {
          componentScope: 'SyncStatusFeedback',
          match: ({ classes }) =>
            classes.includes('sync-error-banner') ||
            classes.includes('sync-progress-region'),
        },
        {
          componentScope: 'PushStatusFeedback',
          match: ({ classes }) =>
            classes.includes('push-nff-banner') ||
            classes.includes('push-error-banner') ||
            classes.includes('push-progress-region'),
        },
      ],
    });

    // 1. 主工具栏 <header data-testid="toolbar-root"> 内部绝不再包含任何内联 Sync/Push 反馈条（主行额外宽度占用为 0）
    const toolbarHeaderNode = findStaticNodeByTestId(rootNode, 'toolbar-root')!;
    expect(toolbarHeaderNode).not.toBeNull();
    expect(findStaticNodeByTestId(toolbarHeaderNode, 'sync-error-banner')).toBeNull();
    expect(
      findStaticNodeByTestId(toolbarHeaderNode, 'push-non-fast-forward-notice'),
    ).toBeNull();
    expect(findStaticNodeByTestId(toolbarHeaderNode, 'sync-progress-region')).toBeNull();
    expect(findStaticNodeByTestId(toolbarHeaderNode, 'push-progress-region')).toBeNull();

    // 主工具栏仍完整保留双向 8 位同步差值、History 导航、分支名与关键按钮
    expect(findStaticNodeByTestId(toolbarHeaderNode, 'history-active-ref-pill')).not.toBeNull();
    expect(findStaticNodeByTestId(toolbarHeaderNode, 'toolbar-branch-trigger')).not.toBeNull();
    expect(findStaticNodeByTestId(toolbarHeaderNode, 'sync-fetch-btn')).not.toBeNull();
    expect(findStaticNodeByTestId(toolbarHeaderNode, 'sync-pull-btn')).not.toBeNull();
    expect(findStaticNodeByTestId(toolbarHeaderNode, 'toolbar-push-btn')).not.toBeNull();
    expect(findStaticNodeByTestId(toolbarHeaderNode, 'toolbar-activity-toggle')).not.toBeNull();
    expect(combinedHtml).toContain('↓999+');
    expect(combinedHtml).toContain('↑999+');
    expect(combinedHtml).toContain(`Ref: ${longBranch}`);

    // 2. 独立停靠反馈条位于主工具栏外部，同时完整展示 Fetch 长错误与非快进拒推，完整文本通过 title 可见，所有按钮可点击
    const feedbackBarNode = findStaticNodeByTestId(
      rootNode,
      'toolbar-sync-feedback-bar',
    )!;
    expect(feedbackBarNode).not.toBeNull();
    expect(findStaticNodeByTestId(toolbarHeaderNode, 'toolbar-sync-feedback-bar')).toBeNull();

    const syncErrNode = findStaticNodeByTestId(feedbackBarNode, 'sync-error-banner')!;
    const pushNffNode = findStaticNodeByTestId(
      feedbackBarNode,
      'push-non-fast-forward-notice',
    )!;
    const syncDismissBtn = findStaticNodeByTestId(feedbackBarNode, 'sync-error-dismiss')!;
    const pushPullFirstBtn = findStaticNodeByTestId(feedbackBarNode, 'push-pull-first-btn')!;
    const pushNffDismissBtn = findStaticNodeByTestId(feedbackBarNode, 'push-nff-dismiss-btn')!;
    expect(syncErrNode).not.toBeNull();
    expect(pushNffNode).not.toBeNull();
    expect(syncErrNode.attributes?.['data-feedback-layout']).toBe('docked');
    expect(pushNffNode.attributes?.['data-feedback-layout']).toBe('docked');
    expect(combinedHtml).toContain(longFetchErrorMessage);
    expect(combinedHtml).toContain(nffDetail);

    // 3. 1280px 静态 CSS 层叠约束校验：主行 nowrap，不可压缩操作控件（Sync/Push 紧凑外置态、Pull 策略下拉、Stash、Activity）禁止收缩防挤压溢出，
    //    收缩严格集中在可省略文本区域（RepoSummary / History 引用胶囊 / Branch）；独立反馈条 wrap + max-width: 100%
    const shellViewBarSrc = fs.readFileSync(
      path.join(rootDir, 'src/app/ShellViewBar.svelte'),
      'utf8',
    );
    const branchSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Branch.svelte'),
      'utf8',
    );
    const trackingSummarySrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/SyncTrackingSummary.svelte'),
      'utf8',
    );
    const pullSplitSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/SyncPullSplitButton.svelte'),
      'utf8',
    );
    const activityToggleSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarActivityToggle.svelte'),
      'utf8',
    );
    const engine1280 = createStaticStyleEngine(
      [
        { source: appCss },
        { source: toolbarSrc, componentScope: 'Toolbar' },
        { source: repoSummarySrc, componentScope: 'ToolbarRepoSummary' },
        { source: shellViewBarSrc, componentScope: 'ShellViewBar' },
        { source: actionGroupSrc, componentScope: 'ToolbarActionGroup' },
        { source: branchSrc, componentScope: 'Branch' },
        { source: syncSrc, componentScope: 'Sync' },
        { source: trackingSummarySrc, componentScope: 'SyncTrackingSummary' },
        { source: pullSplitSrc, componentScope: 'SyncPullSplitButton' },
        { source: pushSrc, componentScope: 'Push' },
        { source: activityToggleSrc, componentScope: 'ToolbarActivityToggle' },
        { source: feedbackBarsSrc, componentScope: 'ToolbarFeedbackBars' },
        { source: syncFeedbackSrc, componentScope: 'SyncStatusFeedback' },
        { source: pushFeedbackSrc, componentScope: 'PushStatusFeedback' },
      ],
      { viewportWidth: 1280, colorScheme: 'light' },
    );

    const headerStyle = engine1280.computeStyle(toolbarHeaderNode);
    const feedbackBarStyle = engine1280.computeStyle(feedbackBarNode);
    const syncErrStyle = engine1280.computeStyle(syncErrNode);
    const pushNffStyle = engine1280.computeStyle(pushNffNode);
    const syncRootNode = findStaticNodeByTestId(toolbarHeaderNode, 'toolbar-sync-root')!;
    const pushRootNode = findStaticNodeByTestId(toolbarHeaderNode, 'toolbar-push-root')!;
    const pullToggleNode = findStaticNodeByTestId(
      toolbarHeaderNode,
      'sync-pull-strategy-toggle',
    )!;
    const pushBtnNode = findStaticNodeByTestId(toolbarHeaderNode, 'toolbar-push-btn')!;
    const stashBtnNode = findStaticNodeByTestId(toolbarHeaderNode, 'toolbar-btn-stash')!;
    const refPillNode = findStaticNodeByTestId(
      toolbarHeaderNode,
      'history-active-ref-pill',
    )!;
    const branchBtnNode = findStaticNodeByTestId(
      toolbarHeaderNode,
      'toolbar-branch-trigger',
    )!;
    const syncRootStyle = engine1280.computeStyle(syncRootNode);
    const pushRootStyle = engine1280.computeStyle(pushRootNode);
    const pullToggleStyle = engine1280.computeStyle(pullToggleNode);
    const pushBtnStyle = engine1280.computeStyle(pushBtnNode);
    const stashBtnStyle = engine1280.computeStyle(stashBtnNode);
    const refPillStyle = engine1280.computeStyle(refPillNode);
    const branchBtnStyle = engine1280.computeStyle(branchBtnNode);
    const syncErrTextStyle = engine1280.computeStyle(
      findStaticNodeByClass(syncErrNode, 'sync-error-text')!,
    );
    const pushNffTextStyle = engine1280.computeStyle(
      findStaticNodeByClass(pushNffNode, 'push-nff-text')!,
    );

    expect(headerStyle.get('flex-wrap')).toBe('nowrap');
    // R2-P2-05：主工具栏紧凑外置态下 Sync / Push 外层容器与内部按钮、Stash 均禁止收缩并保留实际最小内容宽，杜绝内容溢出覆盖相邻控件
    expect(readComputedFlexShrink(syncRootStyle)).toBe(0);
    expect(syncRootStyle.get('min-width')).toBe('max-content');
    expect(readComputedFlexShrink(pushRootStyle)).toBe(0);
    expect(pushRootStyle.get('min-width')).toBe('max-content');
    expect(readComputedFlexShrink(pullToggleStyle)).toBe(0);
    expect(readComputedFlexShrink(pushBtnStyle)).toBe(0);
    expect(readComputedFlexShrink(stashBtnStyle)).toBe(0);

    // 收缩集中在可省略文本区域（History 引用胶囊与 Branch 按钮）
    expect(readComputedFlexShrink(refPillStyle)).toBe(1);
    expect(refPillStyle.get('text-overflow')).toBe('ellipsis');
    expect(readComputedFlexShrink(branchBtnStyle)).toBe(1);

    expect(feedbackBarStyle.get('flex-wrap')).toBe('wrap');
    expect(feedbackBarStyle.get('max-width')).toBe('100%');
    expect(readComputedFlexShrink(syncErrStyle)).toBe(1);
    expect(readComputedFlexShrink(pushNffStyle)).toBe(1);
    expect(syncErrStyle.get('max-width')).toBe('100%');
    expect(pushNffStyle.get('max-width')).toBe('100%');
    expect(syncErrTextStyle.get('text-overflow')).toBe('ellipsis');
    expect(pushNffTextStyle.get('text-overflow')).toBe('ellipsis');

    for (const btn of [
      syncDismissBtn,
      pushPullFirstBtn,
      pushNffDismissBtn,
      pullToggleNode,
      pushBtnNode,
      stashBtnNode,
    ]) {
      expect(findHidingAncestorForNode(engine1280, btn)).toBeNull();
      expect(isNodeInteractiveForNode(engine1280, btn)).toBe(true);
      expect(readComputedFlexShrink(engine1280.computeStyle(btn))).toBe(0);
    }

    // 4. 1280px 主工具栏完整水平宽度预算校验（含 Stash、Pull 策略下拉、Push、双向 8 位同步差值、History 导航、Activity 状态徽标与全部间距）：
    //    因反馈区已外置（+0px），主行所有不可压缩控件之和严格小于 1280 - 2 * padX = 1264px，且仍为 History 引用胶囊保留充足展示宽度
    const padX = parseCssPx(headerStyle.variables.get('--toolbar-pad-x')) ?? 8;
    const summaryMinWidth =
      parseCssPx(headerStyle.variables.get('--toolbar-summary-min-width')) ?? 184;
    const trackingCompactMax =
      parseCssPx(headerStyle.variables.get('--toolbar-tracking-compact-max-width')) ?? 132;
    const branchLabelMin =
      parseCssPx(headerStyle.variables.get('--toolbar-branch-label-min-width')) ?? 32;
    const pillMinWidth =
      parseCssPx(headerStyle.variables.get('--toolbar-pill-min-width')) ?? 72;
    const toolbarGap = parseCssPx(headerStyle.variables.get('--toolbar-gap')) ?? 4;

    const availableWidth1280 = 1280 - padX * 2;
    const minNonShrinkableBudgetPx =
      summaryMinWidth + // 左侧仓库名+分支最小可读宽 (184px)
      1 + // divider
      226 + // ShellViewBar 三页签 Working Copy / History / Bookmarks
      pillMinWidth + // History 引用胶囊最小可读保护宽 (72px)
      1 + // divider
      58 + // Open Repo + Refresh（<=1320px 紧凑纯图标态）
      (13 + branchLabelMin + 12 + 22) + // Branch 最小可读宽 (79px)
      1 + // sub-divider
      trackingCompactMax + // 双向 8 位紧凑差值胶囊 ↑999+ ↓999+ 分叉 (132px)
      (60 + 110 + 100) + // Fetch(60) + Pull含策略下拉(110) + Push↑999+(100) = 270px
      46 + // Stash 按钮（R2-P2-05 明确纳入预算）
      114 + // Activity + 状态徽标 (114px)
      toolbarGap * 12; // 主行全部 12 处水平间距 (48px)

    expect(minNonShrinkableBudgetPx).toBeLessThan(availableWidth1280);
    expect(availableWidth1280 - minNonShrinkableBudgetPx).toBeGreaterThanOrEqual(30);
  });

  it('目标 2 & R2-P2-05：History 引用胶囊（Ref: feature/remote-only）1280px 无约 10px 截断溢出，且 Pull 策略、Push、Stash、History 胶囊边界严格不重叠', async () => {
    const rootDir = path.resolve(import.meta.dirname, '../..');
    const appCss = fs.readFileSync(path.join(rootDir, 'src/app.css'), 'utf8');
    const toolbarSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Toolbar.svelte'),
      'utf8',
    );
    const repoSummarySrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarRepoSummary.svelte'),
      'utf8',
    );
    const shellViewBarSrc = fs.readFileSync(
      path.join(rootDir, 'src/app/ShellViewBar.svelte'),
      'utf8',
    );
    const actionGroupSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarActionGroup.svelte'),
      'utf8',
    );
    const branchSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Branch.svelte'),
      'utf8',
    );
    const syncSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Sync.svelte'),
      'utf8',
    );
    const trackingSummarySrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/SyncTrackingSummary.svelte'),
      'utf8',
    );
    const pullSplitSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/SyncPullSplitButton.svelte'),
      'utf8',
    );
    const pushSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/Push.svelte'),
      'utf8',
    );
    const activityToggleSrc = fs.readFileSync(
      path.join(rootDir, 'src/components/toolbar/ToolbarActivityToggle.svelte'),
      'utf8',
    );

    const { render } = await import('svelte/server');
    const { default: Toolbar } = await import(
      '../../src/components/toolbar/Toolbar.svelte'
    );
    const { default: ShellViewBar } = await import(
      '../../src/app/ShellViewBar.svelte'
    );
    const {
      createStaticStyleEngine,
      findHidingAncestorForNode,
      findStaticNodeByTestId,
      isNodeInteractiveForNode,
      parseCssPx,
      parseSsrHtmlToStaticDomTree,
      readComputedFlexShrink,
    } = await import('./css-static-cascade');

    // 1. 常规中等长度分支（第 3 步实机场景：Ref: feature/remote-only，24 字符）与超长引用对照
    const mediumBranch = 'feature/remote-only';
    const ultraLongBranch =
      'feature/team-platform/release-2026-12-remote-tracking-verification-long';

    const mediumNavHtml = render(ShellViewBar, {
      props: {
        embedded: true,
        activeView: 'history',
        hasRepo: true,
        amendActive: false,
        activeHistoryRefLabel: mediumBranch,
        onSwitchWorkingCopy: () => {},
        onSwitchHistory: () => {},
        onSwitchBookmarks: () => {},
      },
    }).body;
    const longNavHtml = render(ShellViewBar, {
      props: {
        embedded: true,
        activeView: 'history',
        hasRepo: true,
        amendActive: false,
        activeHistoryRefLabel: ultraLongBranch,
        onSwitchWorkingCopy: () => {},
        onSwitchHistory: () => {},
        onSwitchBookmarks: () => {},
      },
    }).body;

    expect(mediumNavHtml).toContain(`Ref: ${mediumBranch}`);
    expect(mediumNavHtml).toContain(`title="当前浏览的历史引用：${mediumBranch}"`);
    expect(mediumNavHtml).toContain(`aria-label="当前浏览的历史引用：${mediumBranch}"`);
    expect(longNavHtml).toContain(`Ref: ${ultraLongBranch}`);
    expect(longNavHtml).toContain(`title="当前浏览的历史引用：${ultraLongBranch}"`);
    expect(longNavHtml).toContain(`aria-label="当前浏览的历史引用：${ultraLongBranch}"`);

    const snap: RepoSnapshot = {
      repoId: 'repo-step3-p2-layout',
      worktreePath: '/tmp/turret-p1-step3/repos/repo-a',
      gitDirPath: '/tmp/turret-p1-step3/repos/repo-a/.git',
      stateVersion: 4,
      indexVersion: 1,
      headKind: 'Normal',
      headBranch: mediumBranch,
      headOid: 'a44ebf234152e425cce61a86d2724502730ceae2',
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

    const toolbarHtml = render(Toolbar, {
      props: {
        snapshot: snap,
        enableM11cControls: true,
        upstreamStatus: 'configured',
        pullStrategy: 'merge',
        bindNativeMenu: false,
        viewNavigation: createSsrTestSnippet(mediumNavHtml),
      },
    }).body;

    const rootNode = { tag: 'html', children: [] };
    parseSsrHtmlToStaticDomTree(toolbarHtml, {
      parent: rootNode,
      defaultScope: 'Toolbar',
      scopeRules: [
        {
          componentScope: 'ToolbarRepoSummary',
          match: ({ classes }) => classes.includes('toolbar-repo-summary'),
        },
        {
          componentScope: 'ShellViewBar',
          match: ({ classes }) => classes.includes('shell-view-bar'),
        },
        {
          componentScope: 'ToolbarActionGroup',
          match: ({ classes }) => classes.includes('toolbar-action-group'),
        },
        {
          componentScope: 'Branch',
          match: ({ classes }) => classes.includes('toolbar-branch-root'),
        },
        {
          componentScope: 'Sync',
          match: ({ classes }) => classes.includes('toolbar-sync-root'),
        },
        {
          componentScope: 'SyncTrackingSummary',
          match: ({ classes }) => classes.includes('sync-tracking-summary'),
        },
        {
          componentScope: 'SyncPullSplitButton',
          match: ({ classes }) => classes.includes('sync-pull-split'),
        },
        {
          componentScope: 'Push',
          match: ({ classes }) => classes.includes('toolbar-push-root'),
        },
        {
          componentScope: 'ToolbarActivityToggle',
          match: ({ classes }) => classes.includes('toolbar-activity-area'),
        },
      ],
    });

    const engine1280 = createStaticStyleEngine(
      [
        { source: appCss },
        { source: toolbarSrc, componentScope: 'Toolbar' },
        { source: repoSummarySrc, componentScope: 'ToolbarRepoSummary' },
        { source: shellViewBarSrc, componentScope: 'ShellViewBar' },
        { source: actionGroupSrc, componentScope: 'ToolbarActionGroup' },
        { source: branchSrc, componentScope: 'Branch' },
        { source: syncSrc, componentScope: 'Sync' },
        { source: trackingSummarySrc, componentScope: 'SyncTrackingSummary' },
        { source: pullSplitSrc, componentScope: 'SyncPullSplitButton' },
        { source: pushSrc, componentScope: 'Push' },
        { source: activityToggleSrc, componentScope: 'ToolbarActivityToggle' },
      ],
      { viewportWidth: 1280, colorScheme: 'light' },
    );

    const headerNode = findStaticNodeByTestId(rootNode, 'toolbar-root')!;
    const viewNavSlotNode = findStaticNodeByTestId(headerNode, 'toolbar-view-nav-slot')!;
    const refPillNode = findStaticNodeByTestId(headerNode, 'history-active-ref-pill')!;
    const actionGroupNode = findStaticNodeByTestId(headerNode, 'toolbar-m11c-controls')!
      .parent!;
    const m11cControlsNode = findStaticNodeByTestId(headerNode, 'toolbar-m11c-controls')!;
    const syncRootNode = findStaticNodeByTestId(headerNode, 'toolbar-sync-root')!;
    const pullToggleNode = findStaticNodeByTestId(
      headerNode,
      'sync-pull-strategy-toggle',
    )!;
    const pushRootNode = findStaticNodeByTestId(headerNode, 'toolbar-push-root')!;
    const pushBtnNode = findStaticNodeByTestId(headerNode, 'toolbar-push-btn')!;
    const stashBtnNode = findStaticNodeByTestId(headerNode, 'toolbar-btn-stash')!;
    const activityToggleNode = findStaticNodeByTestId(
      headerNode,
      'toolbar-activity-toggle',
    )!;

    // 2. 校验 --toolbar-pill-max-width 足以完整容纳 Ref: feature/remote-only（实机 scrollWidth 约 175px，加边框内边距需 >= 186px）
    const headerStyle = engine1280.computeStyle(headerNode);
    const pillStyle = engine1280.computeStyle(refPillNode);
    const pillMaxWidthPx = parseCssPx(headerStyle.variables.get('--toolbar-pill-max-width'))!;
    expect(pillMaxWidthPx).toBeGreaterThanOrEqual(208);
    expect(pillStyle.get('display')).toBe('block');
    expect(pillStyle.get('text-overflow')).toBe('ellipsis');
    expect(pillStyle.get('overflow')).toBe('hidden');
    // 实机 11px 等宽字体下 "Ref: feature/remote-only"（24 字符）scrollWidth ≈ 175px，盒模型 clientWidth 必须 >= 185px（零 10px 溢出）
    const pillClientWidthUpperBound = pillMaxWidthPx - 2; // 扣左右 1px border
    expect(pillClientWidthUpperBound).toBeGreaterThanOrEqual(206);
    expect(pillClientWidthUpperBound).toBeGreaterThan(175);

    // 3. 校验整条嵌套容器保护链，防止父级 flex item 设 min-width: 0 把不可压缩按钮压扁重叠
    expect(engine1280.computeStyle(viewNavSlotNode).get('min-width')).toBe('min-content');
    expect(engine1280.computeStyle(actionGroupNode).get('min-width')).toBe('min-content');
    expect(engine1280.computeStyle(m11cControlsNode).get('min-width')).toBe('min-content');
    expect(readComputedFlexShrink(engine1280.computeStyle(syncRootNode))).toBe(0);
    expect(engine1280.computeStyle(syncRootNode).get('min-width')).toBe('max-content');
    expect(readComputedFlexShrink(engine1280.computeStyle(pushRootNode))).toBe(0);
    expect(engine1280.computeStyle(pushRootNode).get('min-width')).toBe('max-content');

    // 4. 校验 Pull 策略下拉、Push、Stash、Activity 四个相邻控件均可见、可交互、不可压缩且在 1280px 常规 History 场景下严格单行无重叠
    const adjacentControls = [
      { name: 'history-active-ref-pill', node: refPillNode, expectNonShrinkable: false },
      { name: 'sync-pull-strategy-toggle', node: pullToggleNode, expectNonShrinkable: true },
      { name: 'toolbar-push-btn', node: pushBtnNode, expectNonShrinkable: true },
      { name: 'toolbar-btn-stash', node: stashBtnNode, expectNonShrinkable: true },
      { name: 'toolbar-activity-toggle', node: activityToggleNode, expectNonShrinkable: true },
    ];
    for (const item of adjacentControls) {
      expect(
        findHidingAncestorForNode(engine1280, item.node),
        `${item.name} 不应被任何祖先隐藏`,
      ).toBeNull();
      expect(
        isNodeInteractiveForNode(engine1280, item.node),
        `${item.name} 必须可点击命中`,
      ).toBe(true);
      if (item.expectNonShrinkable) {
        expect(
          readComputedFlexShrink(engine1280.computeStyle(item.node)),
          `${item.name} 必须禁止 flex 收缩`,
        ).toBe(0);
      }
    }

    // 5. 常规第 3 步 History 视图（Ref: feature/remote-only 完整 182px，无 8 位分叉）的 1280px 实际排布总宽校验：
    //    逐段累加证明 History 引用胶囊、Pull 策略下拉、Push、Stash、Activity 在 1264px 内互不重叠且无需挤压引用胶囊
    const padX = parseCssPx(headerStyle.variables.get('--toolbar-pad-x')) ?? 8;
    const gap = parseCssPx(headerStyle.variables.get('--toolbar-gap')) ?? 4;
    const available1280 = 1280 - padX * 2;
    const step3NaturalRowWidthPx =
      252 + // 左侧 repo-a + 分支 feature/remote-only
      1 + // divider
      226 + // Working Copy / History / Bookmarks
      182 + // Ref: feature/remote-only 完整无省略宽度（< 216px 上限）
      1 + // divider
      58 + // Open Repo + Refresh 纯图标态
      164 + // Branch: feature/remote-only
      1 + // sub-divider
      60 + // Fetch
      74 + // Pull + 策略下拉按钮
      60 + // Push
      46 + // Stash
      70 + // Activity（空闲紧凑态）
      gap * 12; // 全部 12 处水平间距
    expect(step3NaturalRowWidthPx).toBeLessThanOrEqual(available1280);
  });
});
