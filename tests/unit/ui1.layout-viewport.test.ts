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
});
