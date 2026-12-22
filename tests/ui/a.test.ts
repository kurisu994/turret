// M1.0（a01–a16 独立文件注册完整性校验）、3 项故障注入反向证明、P10 预检联动与 Q0/Q10 前端静态契约验收套件

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ACTION_CATALOG, type ActionDefinition } from '$lib/actions';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type LayoutSnapshot,
  type WindowKind,
} from '$lib/ipc';
import {
  DEFAULT_WORKING_COPY_COMPOSER_RATIO,
  createDefaultLayoutPersistenceAdapter,
  createLayoutStore,
  validateLayoutOwnership,
} from '$stores/layout.svelte';
import { shouldAllowContextMenu } from '../../src/main';
import * as WorkingCopySplitModule from '../../src/components/working-copy/WorkingCopySplit.svelte';
import * as ImageDiffModule from '../../src/components/diff-viewer/ImageDiff.svelte';
import {
  REQUIRED_P10_METRICS,
  evaluateInitialBaseline,
  evaluateRegressionGate,
  runLocalP10PreflightChecks,
  verifyRegressionGateCatchesDegradation,
} from '../perf/a';
import {
  REPO_ROOT,
  assertImageBasisBytesAndLeaseIntegrity,
  assertIsolatedRepoLayout,
  auditProductionActionObservableBehavior,
  buildRealSixFormatSamples,
  collectSourceFiles,
  createObservableProductionActionHarness,
  makeImageDiffResponse,
  readModuleExport,
  validateActionCatalogAndBindings,
  type ImagePreviewRequestContext,
  type ImagePreviewSessionManager,
  type ImagePreviewSessionState,
  type ResolvePreviewResult,
} from './a-shared';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);

const createWorkingCopySplitDragController = readModuleExport<
  (options: {
    getCurrentRatio: () => number;
    getContainerHeight: () => number;
    getMinComposerHeight: () => number;
    getMinFilesHeight: () => number;
    getScope?: () => { repoId: string | null; selectionGeneration: number };
    getWindowTarget?: () => {
      addEventListener(type: string, listener: (event: unknown) => void): void;
      removeEventListener(type: string, listener: (event: unknown) => void): void;
    } | null;
    onCommitRatio?: (finalRatio: number) => void;
    onCancelDrag?: (reason: string) => void;
  }) => {
    readonly isDragging: boolean;
    start(event: { pointerId: number; clientY: number; button?: number }): boolean;
    dispose(): void;
  }
>(WorkingCopySplitModule, 'createWorkingCopySplitDragController');

const createImagePreviewSessionManager = readModuleExport<
  (options?: {
    resolvePreview?: (ctx: ImagePreviewRequestContext) => Promise<ResolvePreviewResult | null>;
    releasePreview?: (previewHandle: string, ctx?: { repoId?: string }) => void | Promise<void>;
    createObjectUrl?: (blob: Blob) => string;
    revokeObjectUrl?: (url: string) => void;
  }) => ImagePreviewSessionManager
>(ImageDiffModule, 'createImagePreviewSessionManager');

describe('M1.0 (a01–a16 Registry) & Q0/Q10 UI Acceptance Audit Suite', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    vi.unstubAllGlobals();
  });

  // ==========================================================================
  // 0. 10F P0-08 独立文件拆分完整性注册校验（确保 pnpm run test:ui aXX 精准单命中、全量执行零重复）
  // ==========================================================================
  it('manifest: verifies standalone tests/ui/a01.test.ts..a16.test.ts files exist with distinct prefixes and zero duplication in a.test.ts', () => {
    const expectedIds = Array.from({ length: 16 }, (_, idx) =>
      `a${String(idx + 1).padStart(2, '0')}`,
    );

    // 校验 package.json 冻结脚本保持原样
    const pkgJson = JSON.parse(
      fs.readFileSync(path.join(REPO_ROOT, 'package.json'), 'utf8'),
    ) as { scripts?: Record<string, string> };
    expect(pkgJson.scripts?.['test:ui']).toBe('vitest run --dir tests/ui');

    // 共用辅助模块必须非 .test.ts 后缀
    const sharedPath = path.join(__dirname, 'a-shared.ts');
    expect(fs.existsSync(sharedPath)).toBe(true);
    expect(sharedPath.endsWith('.test.ts')).toBe(false);

    // 16 个独立测试文件全部存在且各自精确注册对应 aXX 前缀用例
    for (const id of expectedIds) {
      const filePath = path.join(__dirname, `${id}.test.ts`);
      expect(fs.existsSync(filePath), `Missing standalone UI acceptance file ${id}.test.ts`).toBe(
        true,
      );
      const source = fs.readFileSync(filePath, 'utf8');
      const matchedIds = Array.from(source.matchAll(/\bit\(\s*'(a\d{2}):/g), (m) => m[1]);
      expect(
        matchedIds,
        `${id}.test.ts must contain at least one test starting with "${id}:" and no other aXX prefix`,
      ).toContain(id);
      expect(new Set(matchedIds)).toEqual(new Set([id]));
    }

    // a.test.ts 自身绝不重复定义或执行 a01–a16 测试体
    const selfSource = fs.readFileSync(__filename, 'utf8');
    const selfFoundIds = Array.from(selfSource.matchAll(/\bit\(\s*'(a\d{2}):/g), (m) => m[1]);
    expect(selfFoundIds).toEqual([]);
  });

  // ==========================================================================
  // 故障注入反向证明（证明断言真实有效而非空通过）
  // ==========================================================================
  describe('Fault Injection Counter-Proofs (assertions MUST catch injected defects)', () => {
    it('Fault Injection #1 (P0-09): catches menu misbinding including legal ID swap, empty no-op handler, duplicate shortcut, missing handler, and unknown actionId', async () => {
      const baseRequired = ['view.working_copy', 'app.about'] as const;
      const healthyHandlers = new Set<string>(['view.working_copy', 'app.about']);
      expect(
        validateActionCatalogAndBindings(ACTION_CATALOG, baseRequired, healthyHandlers).valid,
      ).toBe(true);

      const mutatedCatalog: ActionDefinition[] = ACTION_CATALOG.map((item) =>
        item.id === 'app.about' ? { ...item, macosShortcut: 'Cmd+1' } : item,
      );
      const dupReport = validateActionCatalogAndBindings(
        mutatedCatalog,
        baseRequired,
        healthyHandlers,
      );
      expect(dupReport.valid).toBe(false);
      expect(dupReport.errors.some((e) => e.includes('macOS shortcut conflict'))).toBe(true);

      expect(
        validateActionCatalogAndBindings(ACTION_CATALOG, baseRequired, new Set(['app.about']))
          .valid,
      ).toBe(false);
      expect(
        validateActionCatalogAndBindings(
          ACTION_CATALOG,
          baseRequired,
          new Set(['view.working_copy', 'app.about', 'bogus.misbound_action']),
        ).valid,
      ).toBe(false);

      const swappedHarness = createObservableProductionActionHarness();
      const origSettings = swappedHarness.actions.getHandler('app.settings')!;
      const origToggleSidebar = swappedHarness.actions.getHandler('view.toggle_sidebar')!;
      swappedHarness.actions.registerHandler('app.settings', origToggleSidebar);
      swappedHarness.actions.registerHandler('view.toggle_sidebar', origSettings);

      const swapReport = await auditProductionActionObservableBehavior(
        swappedHarness.actions,
        swappedHarness.shellState,
        swappedHarness.effectCounts,
        swappedHarness.fullContext,
      );
      expect(swapReport.valid).toBe(false);
      expect(
        swapReport.errors.some((e) => e.includes('app.settings') && e.includes('mismatch')),
      ).toBe(true);
      expect(
        swapReport.errors.some((e) => e.includes('view.toggle_sidebar') && e.includes('mismatch')),
      ).toBe(true);
      swappedHarness.registration.dispose();

      const noopHarness = createObservableProductionActionHarness();
      noopHarness.actions.registerHandler('view.diff_unified', () => {});
      const noopReport = await auditProductionActionObservableBehavior(
        noopHarness.actions,
        noopHarness.shellState,
        noopHarness.effectCounts,
        noopHarness.fullContext,
      );
      expect(noopReport.valid).toBe(false);
      expect(
        noopReport.errors.some(
          (e) => e.includes('No-op empty handler') && e.includes('view.diff_unified'),
        ),
      ).toBe(true);
      noopHarness.registration.dispose();
    });

    it('Fault Injection #2 (P1-02 + P0-04): catches cross-repo ownership mismatch in serialized layout storage and cross-repo drag contamination', async () => {
      const repoASnapshot: LayoutSnapshot = {
        ...DEFAULT_MAIN_LAYOUT,
        repoId: 'repo-A',
        sidebarRatio: 0.28,
        middleRatio: 0.37,
        rightRatio: 0.35,
        workingCopyComposerRatio: 0.55,
      };
      expect(validateLayoutOwnership(repoASnapshot, 'repo-B', 'main').valid).toBe(false);

      const serialized = new Map<string, string>([
        ['main::repo-A', JSON.stringify(repoASnapshot)],
        ['main::repo-B', JSON.stringify(repoASnapshot)],
      ]);
      setIpcTransportAdapter({
        async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
          if (command === IPC_COMMANDS.LAYOUT_LOAD) {
            const reqRepo = (args?.repoId as string | null | undefined) ?? null;
            const reqKind = (args?.windowKind as WindowKind | undefined) ?? 'main';
            const raw = serialized.get(`${reqKind}::${reqRepo ?? '__global__'}`);
            const parsed: unknown = raw
              ? JSON.parse(raw)
              : { ...DEFAULT_MAIN_LAYOUT, repoId: reqRepo, windowKind: reqKind };
            return parsed as T;
          }
          const empty: unknown = undefined;
          return empty as T;
        },
      });

      const store = createLayoutStore({
        adapter: createDefaultLayoutPersistenceAdapter(),
      });
      await store.loadForRepo('repo-B');
      assertIsolatedRepoLayout(
        'repo-B',
        DEFAULT_MAIN_LAYOUT.sidebarRatio,
        DEFAULT_WORKING_COPY_COMPOSER_RATIO,
        store.layout,
      );

      const listeners = new Map<string, Set<(e: unknown) => void>>();
      const mockWin = {
        addEventListener(type: string, l: (e: unknown) => void) {
          let s = listeners.get(type);
          if (!s) {
            s = new Set();
            listeners.set(type, s);
          }
          s.add(l);
        },
        removeEventListener(type: string, l: (e: unknown) => void) {
          listeners.get(type)?.delete(l);
        },
      };
      let scope = { repoId: 'repo-A' as string | null, selectionGeneration: 1 };
      const commits: number[] = [];
      const cancels: string[] = [];
      const dragCtrl = createWorkingCopySplitDragController({
        getCurrentRatio: () => 0.32,
        getContainerHeight: () => 600,
        getMinComposerHeight: () => 130,
        getMinFilesHeight: () => 120,
        getScope: () => scope,
        getWindowTarget: () => mockWin,
        onCommitRatio: (r) => commits.push(r),
        onCancelDrag: (reason) => cancels.push(reason),
      });
      expect(dragCtrl.start({ pointerId: 1, clientY: 100, button: 0 })).toBe(true);
      scope = { repoId: 'repo-B', selectionGeneration: 2 };
      for (const fn of [...(listeners.get('pointermove') ?? [])]) {
        fn({ pointerId: 1, clientY: 180 });
      }
      for (const fn of [...(listeners.get('pointerup') ?? [])]) {
        fn({ pointerId: 1, clientY: 180 });
      }
      expect(commits).toEqual([]);
      expect(cancels).toEqual(['repo_switch']);

      expect(() => assertIsolatedRepoLayout('repo-B', 0.17, 0.22, repoASnapshot)).toThrow(
        /Layout cross-repo leak/,
      );
      expect(() =>
        assertIsolatedRepoLayout('repo-B', 0.17, 0.22, { ...repoASnapshot, repoId: 'repo-B' }),
      ).toThrow(/sidebarRatio contamination/);
    });

    it('Fault Injection #3 (P0-10): catches wrong image bytes/swapped handle even when DTO metadata (dims/fingerprint) is 100% identical, plus leaked preview handle', async () => {
      const pngSample = buildRealSixFormatSamples().find((s) => s.format === 'png')!;
      const stagedDiff = makeImageDiffResponse({
        basis: 'Staged',
        imageDiff: {
          oldSide: {
            fingerprint: pngSample.head.fingerprint,
            previewHandle: 'preview://head-ver',
            width: pngSample.head.width,
            height: pngSample.head.height,
            byteSize: pngSample.head.bytes.byteLength,
            format: 'png',
          },
          newSide: {
            fingerprint: pngSample.index.fingerprint,
            previewHandle: 'preview://index-ver',
            width: pngSample.index.width,
            height: pngSample.index.height,
            byteSize: pngSample.index.bytes.byteLength,
            format: 'png',
          },
        },
      });

      const released: string[] = [];
      const blobsByUrl = new Map<string, Blob>();
      let seq = 0;
      const mgr = createImagePreviewSessionManager({
        resolvePreview: async (ctx) => ({
          bytes: ctx.side === 'old' ? pngSample.head.bytes : pngSample.index.bytes,
          mimeType: 'image/png',
        }),
        releasePreview: (h) => {
          released.push(h);
        },
        createObjectUrl: (blob) => {
          seq += 1;
          const url = `blob:fi3/${seq}`;
          blobsByUrl.set(url, blob);
          return url;
        },
        revokeObjectUrl: () => undefined,
      });

      await mgr.sync(
        makeImageDiffResponse({
          repoPath: 'assets/prev.png',
          imageDiff: {
            oldSide: {
              fingerprint: 'sha256:prev-old',
              previewHandle: 'preview://prev-old',
              width: 4,
              height: 3,
              byteSize: pngSample.head.bytes.byteLength,
              format: 'png',
            },
            newSide: null,
          },
        }),
      );
      await mgr.sync(stagedDiff);
      expect(released).toContain('preview://prev-old');

      const healthyState = mgr.getState();
      const healthyOldBlob = blobsByUrl.get(healthyState.oldSide.src!)!;
      const healthyNewBlob = blobsByUrl.get(healthyState.newSide.src!)!;

      await expect(
        assertImageBasisBytesAndLeaseIntegrity({
          expectedBasis: 'Staged',
          expectedFormat: 'png',
          expectedOldSample: pngSample.head,
          expectedNewSample: pngSample.index,
          actualDiff: stagedDiff,
          renderedOldBlob: healthyOldBlob,
          renderedNewBlob: healthyNewBlob,
          previousHandlesMustBeReleased: ['preview://prev-old'],
          sessionState: healthyState,
        }),
      ).resolves.toBeUndefined();

      const wtCopy = new Uint8Array(pngSample.worktree.bytes.byteLength);
      wtCopy.set(pngSample.worktree.bytes);
      const forgedWorktreeBlob = new Blob([wtCopy.buffer], { type: 'image/png' });

      await expect(
        assertImageBasisBytesAndLeaseIntegrity({
          expectedBasis: 'Staged',
          expectedFormat: 'png',
          expectedOldSample: pngSample.head,
          expectedNewSample: pngSample.index,
          actualDiff: stagedDiff,
          renderedOldBlob: healthyOldBlob,
          renderedNewBlob: forgedWorktreeBlob,
          previousHandlesMustBeReleased: ['preview://prev-old'],
          sessionState: healthyState,
        }),
      ).rejects.toThrow(/Decoded newSide dimensions mismatch/);

      const leakedSessionState: ImagePreviewSessionState = {
        ...healthyState,
        activeHandles: [...healthyState.activeHandles, 'preview://prev-old'],
        releasedHandles: [],
      };
      await expect(
        assertImageBasisBytesAndLeaseIntegrity({
          expectedBasis: 'Staged',
          expectedFormat: 'png',
          expectedOldSample: pngSample.head,
          expectedNewSample: pngSample.index,
          actualDiff: stagedDiff,
          renderedOldBlob: healthyOldBlob,
          renderedNewBlob: healthyNewBlob,
          previousHandlesMustBeReleased: ['preview://prev-old'],
          sessionState: leakedSessionState,
        }),
      ).rejects.toThrow(/Leaked active image preview handle/);

      await mgr.dispose();
    });
  });

  // ==========================================================================
  // P10 性能基线预检与完整必测清单门禁联动验证（P1-10）
  // ==========================================================================
  it('P10: enforces full mandatory P10 metrics, rejects 1-metric fake green, distinguishes initial baseline vs history regression, and flags release-host-only metrics', () => {
    expect(REQUIRED_P10_METRICS).toContain('coldStartP95Ms');
    expect(REQUIRED_P10_METRICS).toContain('externalRefreshP95Ms');
    expect(REQUIRED_P10_METRICS).toContain('aiLocalPreprocessP95Ms');
    expect(REQUIRED_P10_METRICS).toContain('aiFirstVisibleTextFrameMs');
    expect(REQUIRED_P10_METRICS).toContain('idleMemoryP95Mb');
    expect(REQUIRED_P10_METRICS).toContain('frameBudget60HzP95Ms');
    expect(REQUIRED_P10_METRICS).toContain('frameMinFps60Hz');

    const singleMetricGate = evaluateRegressionGate(
      { coldStartP95Ms: 300 },
      { coldStartP95Ms: 280 },
    );
    expect(singleMetricGate.passed).toBe(false);
    expect(singleMetricGate.status).toBe('FAILED_MISSING_REQUIRED_METRICS');

    const singleMetricInitial = evaluateInitialBaseline({ coldStartP95Ms: 280 });
    expect(singleMetricInitial.passed).toBe(false);
    expect(singleMetricInitial.status).toBe('FAILED_MISSING_REQUIRED_METRICS');

    const faultSelfCheck = verifyRegressionGateCatchesDegradation();
    expect(faultSelfCheck.passed).toBe(true);
    expect(faultSelfCheck.healthyControlPassed).toBe(true);
    expect(faultSelfCheck.degradedRejected).toBe(true);
    expect(faultSelfCheck.budgetViolationRejected).toBe(true);
    expect(faultSelfCheck.partialMetricFakeGreenRejected).toBe(true);
    expect(faultSelfCheck.missingBaselineHonestlyFlagged).toBe(true);
    expect(faultSelfCheck.initialBaselineModeVerified).toBe(true);

    const report = runLocalP10PreflightChecks({
      seed: 20261010,
      repoFileCount: 32,
      aiPreprocessWarmup: 2,
      aiPreprocessSamples: 10,
    });
    expect(report.localChecksPassed).toBe(true);
    expect(report.overallStatus).toBe('LOCAL_PREFLIGHT_PASSED_HOST_PENDING');
    expect(report.diffBudgetCheck.status).toBe('PASSED');
    expect(report.aiPreprocessCheck.status).toBe('PASSED');
    expect(report.releaseHostRequiredMetrics.length).toBeGreaterThanOrEqual(6);
    for (const metric of report.releaseHostRequiredMetrics) {
      expect(metric.status).toBe('REQUIRES_RELEASE_HOST');
    }
  });

  // ==========================================================================
  // Q0 / Q10 前端静态契约审计
  // ==========================================================================
  it('Q0/Q10: enforces zero cross-layer @tauri-apps/api imports, zero unsafe double assertions, real production action wiring, and strict contextmenu whitelist', () => {
    const srcFiles = collectSourceFiles(path.join(REPO_ROOT, 'src'), ['.ts', '.js', '.svelte']);
    const testFiles = collectSourceFiles(path.join(REPO_ROOT, 'tests'), ['.ts', '.js']);
    const forbiddenDoubleCastRe = new RegExp(`\\b${['as', 'unknown', 'as'].join('\\s+')}\\b`);

    for (const file of srcFiles) {
      const rel = path.relative(REPO_ROOT, file).split(path.sep).join('/');
      const content = fs.readFileSync(file, 'utf8');
      if (rel !== 'src/lib/ipc.ts') {
        expect(
          content,
          `Cross-layer @tauri-apps/api import forbidden in ${rel}`,
        ).not.toMatch(/@tauri-apps\/api/);
      }
      expect(
        content,
        `Forbidden unsafe double assertion found in ${rel}`,
      ).not.toMatch(forbiddenDoubleCastRe);
    }

    for (const file of testFiles) {
      const rel = path.relative(REPO_ROOT, file).split(path.sep).join('/');
      const content = fs.readFileSync(file, 'utf8');
      expect(
        content,
        `Forbidden unsafe double assertion found in ${rel}`,
      ).not.toMatch(forbiddenDoubleCastRe);
    }

    const appSvelte = fs.readFileSync(path.join(REPO_ROOT, 'src/App.svelte'), 'utf8');
    expect(appSvelte).toContain('registerProductionShellActions');
    expect(appSvelte).toContain('createProductionImagePreviewResolver');
    expect(appSvelte).not.toContain('data-allow-contextmenu');
    expect(appSvelte).not.toContain('selectable-text');

    const makeEl = (tokens: readonly string[]) => ({
      closest: (selector: string) =>
        selector
          .split(',')
          .map((s) => s.trim())
          .some((s) => tokens.includes(s))
          ? { ok: true }
          : null,
    });
    expect(shouldAllowContextMenu(makeEl(['.sidebar-column']))).toBe(false);
    expect(shouldAllowContextMenu(makeEl(['.toolbar-root']))).toBe(false);
    expect(shouldAllowContextMenu(makeEl(['.diff-content']))).toBe(true);
    expect(shouldAllowContextMenu(makeEl(['textarea']))).toBe(true);
  });
});
