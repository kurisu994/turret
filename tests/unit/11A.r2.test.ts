// Wave 11A R2 前端回归测试：覆盖 P1-04（新窗口绑定仓库初始化与动态窗口最小权限）、P1-06（关闭失败防提前释放）与 P1-24（Open Quickly 真实接线）

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  ACTION_CATALOG,
  PRODUCTION_EXTRA_DELIVERED_ACTION_IDS,
  PRODUCTION_NATIVE_MENU_ACTION_IDS,
  PRODUCTION_REQUIRED_ACTION_IDS,
  TAURI_ACTION_EVENT_NAME,
  buildNativeMenuSyncItems,
  getActionById,
  type ActionRuntimeContext,
} from '$lib/actions';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX,
  buildWindowBoundRepoSnapshotActionId,
  emitLocalIpcEvent,
  getWindowBoundRepoSnapshot,
  parseWindowBoundRepoSnapshotResponse,
  setIpcTransportAdapter,
  type AllowedActions,
  type AppBootstrapResponse,
  type CommandError,
  type DiffRequest,
  type DiffResponse,
  type IpcEventEnvelope,
  type IpcTransportAdapter,
  type LayoutSnapshot,
  type NativeWindowBridge,
  type NativeWindowCloseEvent,
  type RepoSnapshot,
  type WindowFocusRequest,
  type WindowFocusResponse,
  type WindowKind,
} from '$lib/ipc';
import {
  PRODUCTION_DELIVERED_WAVES,
  actionsStore,
  createActionsStore,
  createStandaloneProductionShellState,
  isActionDeliveredInProduction,
  registerProductionShellActions,
  type ActionsStore,
} from '$stores/actions.svelte';
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { createRepoStore, repoStore, type RepoStore } from '$stores/repo.svelte';
import * as AppModule from '../../src/App.svelte';
import * as ToolbarModule from '../../src/components/toolbar/Toolbar.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  createMockKeyboardEvent,
  flushMicrotasks,
  flushSync,
  mount,
  readModuleExport,
  unmount,
} from '../ui/a-shared';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

interface NativeWindowCloseOutcome {
  outcome: 'destroyed' | 'closed_fallback' | 'passthrough' | 'ignored_in_flight' | 'failed';
  layoutFlushed: boolean;
  error: CommandError | null;
}

interface NativeWindowCloseController {
  readonly isClosing: boolean;
  handleCloseRequested(event: NativeWindowCloseEvent): Promise<NativeWindowCloseOutcome>;
  requestProgrammaticClose(forceDestroy: boolean): Promise<NativeWindowCloseOutcome>;
  reset(): void;
}

interface ToolbarDispatchOutcome {
  actionId: string;
  source: 'toolbar_button' | 'keyboard' | 'native_menu' | 'programmatic';
  executed: boolean;
  deduplicated: boolean;
  reason?: string;
  error?: CommandError;
}

interface ToolbarControllerLike {
  evaluateAction(actionId: string): {
    enabled: boolean;
    implemented: boolean;
    reason: string | null;
  };
  handleKeyDown(
    event: {
      key: string;
      code?: string;
      metaKey?: boolean;
      ctrlKey?: boolean;
      altKey?: boolean;
      shiftKey?: boolean;
      repeat?: boolean;
      defaultPrevented?: boolean;
      preventDefault?: () => void;
    },
    options?: {
      platform?: 'macos' | 'windows';
      contextOverride?: Partial<ActionRuntimeContext>;
    },
  ): Promise<ToolbarDispatchOutcome | null>;
  handleNativeMenuEvent(
    envelope: IpcEventEnvelope<unknown>,
    options?: {
      currentWindowLabel?: string | null;
      contextOverride?: Partial<ActionRuntimeContext>;
    },
  ): Promise<ToolbarDispatchOutcome | null>;
  bindNativeMenuEvents(actionIds?: readonly string[]): Promise<() => void>;
  dispose(): void;
}

interface AppMountProps extends Record<string, unknown> {
  windowLabel?: string;
  windowBridge?: NativeWindowBridge | null;
}

const bootstrapWindowRepositoryOnStartup = readModuleExport<
  (params: {
    windowLabel: string;
    isMounted: () => boolean;
    repo: Pick<
      RepoStore,
      'activeRepoId' | 'selectionGeneration' | 'bootstrapApp' | 'loadBoundRepoForWindow'
    >;
    onBoundSnapshotLoaded: (snapshot: RepoSnapshot) => void;
    onFallbackNoRepoLayout: (selectionGeneration: number) => void | Promise<void>;
  }) => Promise<RepoSnapshot | null>
>(AppModule, 'bootstrapWindowRepositoryOnStartup');

const createNativeWindowCloseController = readModuleExport<
  (options: {
    bridge: Pick<NativeWindowBridge, 'destroy' | 'close'>;
    prepareAndFlushLayout: () => Promise<void>;
    onBeforeClose?: () => void;
    onCloseFailed?: (error: CommandError) => void;
    allowCloseFallback?: boolean;
  }) => NativeWindowCloseController
>(AppModule, 'createNativeWindowCloseController');

const TOOLBAR_ACTION_IDS = readModuleExport<Readonly<Record<string, string>>>(
  ToolbarModule,
  'TOOLBAR_ACTION_IDS',
);

const createToolbarController = readModuleExport<
  (options?: {
    actions?: ActionsStore;
    getContext?: () => ActionRuntimeContext;
    getWindowLabel?: () => string | null;
    deliveredWaves?: ReadonlySet<string> | 'current_baseline' | 'all';
    dedupWindowMs?: number;
    now?: () => number;
    platform?: 'macos' | 'windows';
    onOpenQuickly?: (ctx: ActionRuntimeContext) => void | Promise<void>;
  }) => ToolbarControllerLike
>(ToolbarModule, 'createToolbarController');

function asIpcResult<T>(value: unknown): T {
  const widened: unknown = value;
  return widened as T;
}

async function flushAsyncTicks(rounds = 10): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

function sleepMs(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

function makeBootstrapResponse(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-11a-r2-app-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.48.0',
    diffThresholds: {
      maxDiffLines: 3000,
      maxDiffBytes: 524288,
      maxDiffLineChars: 2000,
      diffChunkMaxLines: 500,
      diffChunkMaxBytes: 131072,
    },
  };
}

function makeMockDiffResponse(req: DiffRequest): DiffResponse {
  return {
    repoId: req.repoId,
    repoPath: req.repoPath,
    displayPath: req.repoPath,
    basis: req.basis,
    kind: 'Text',
    stateVersion: req.stateVersion,
    indexVersion: req.indexVersion,
    requestId: req.requestId ?? null,
    ignoreWhitespace: req.ignoreWhitespace,
    sourceFingerprint: `fp-${req.repoId}-${req.repoPath}-v${req.stateVersion}`,
    totalLines: 1,
    totalBytes: 12,
    maxLineChars: 12,
    summaryOnly: false,
    truncatedReasons: [],
    oldMode: '100644',
    newMode: '100644',
    oldPath: req.repoPath,
    newPath: req.repoPath,
    hunkCount: 1,
    chunkIndex: 0,
    totalChunks: 1,
    offsetLines: 0,
    offsetBytes: 0,
    lines: [],
    chunks: [],
    contentText: null,
    imageDiff: null,
  };
}

function makeRepoSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  const defaultAllowed: AllowedActions = {
    hasStagedChanges: false,
    canCommit: false,
    canStage: true,
    canUnstage: false,
    canContinueOperation: false,
    canSkipOperation: false,
    canAbortOperation: false,
    canCreateBranchAtHead: true,
  };
  return {
    repoId: 'repo-11a-r2',
    worktreePath: '/tmp/turret-bound-repo',
    gitDirPath: '/tmp/turret-bound-repo/.git',
    stateVersion: 2,
    indexVersion: 1,
    headKind: 'Normal',
    headBranch: 'feature/bound-window',
    headOid: 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa',
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [
      {
        repoPath: 'src/app.ts',
        displayPath: 'src/app.ts',
        indexStatus: 'Unmodified',
        worktreeStatus: 'Modified',
        oldPath: null,
        isConflicted: false,
      },
    ],
    ...overrides,
    allowedActions: {
      ...defaultAllowed,
      ...(overrides.allowedActions ?? {}),
    },
  };
}

function makeContext(overrides: Partial<ActionRuntimeContext> = {}): ActionRuntimeContext {
  return {
    focusScope: 'working_copy',
    isTextInputFocused: false,
    hasRepo: false,
    hasSelection: false,
    hasStagedChanges: false,
    hasUnstagedChanges: false,
    hasActiveOperation: false,
    hasUpstream: false,
    isBusy: false,
    ...overrides,
  };
}

function createDeferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function readStringArg(args: Record<string, unknown> | undefined, key: string): string {
  const raw: unknown = args ? Reflect.get(args, key) : null;
  return typeof raw === 'string' ? raw : '';
}

function readNullableStringArg(
  args: Record<string, unknown> | undefined,
  key: string,
): string | null {
  const raw: unknown = args ? Reflect.get(args, key) : null;
  return typeof raw === 'string' ? raw : null;
}

/** 构造用于挂载 App.svelte 的可观测原生窗口桥接替身 */
function createMockNativeWindowBridge(options?: {
  onDestroy?: () => Promise<void>;
  onClose?: () => Promise<void>;
}) {
  let closeRequestedHandler: ((event: NativeWindowCloseEvent) => void | Promise<void>) | null =
    null;
  let destroyCalls = 0;
  let closeCalls = 0;

  const bridge: NativeWindowBridge = {
    async readGeometry() {
      return {
        displayId: 'display-main',
        x: 120,
        y: 80,
        width: 1360,
        height: 840,
        scaleFactor: 2,
      };
    },
    async listMonitors() {
      return [
        {
          displayId: 'display-main',
          x: 0,
          y: 0,
          width: 1920,
          height: 1080,
          scaleFactor: 2,
          isPrimary: true,
        },
      ];
    },
    async applyGeometry() {},
    async minimize() {},
    async close() {
      closeCalls += 1;
      if (options?.onClose) {
        await options.onClose();
      }
    },
    async destroy() {
      destroyCalls += 1;
      if (options?.onDestroy) {
        await options.onDestroy();
      }
    },
    async onResized() {
      return () => {};
    },
    async onMoved() {
      return () => {};
    },
    async onScaleChanged() {
      return () => {};
    },
    async onCloseRequested(handler) {
      closeRequestedHandler = handler;
      return () => {
        if (closeRequestedHandler === handler) {
          closeRequestedHandler = null;
        }
      };
    },
  };

  return {
    bridge,
    getDestroyCalls: () => destroyCalls,
    getCloseCalls: () => closeCalls,
    async emitCloseRequested(): Promise<{ prevented: boolean }> {
      if (closeRequestedHandler === null) {
        throw new Error('Expected App.svelte to register onCloseRequested handler');
      }
      let prevented = false;
      await closeRequestedHandler({
        preventDefault() {
          prevented = true;
        },
      });
      return { prevented };
    },
  };
}

afterEach(() => {
  setIpcTransportAdapter(null);
  repoStore.reset();
  layoutStore.reset();
  draftStore.reset();
  actionsStore.setFocusState('working_copy', false);
  vi.unstubAllGlobals();
});

// ============================================================================
// P1-04: 新窗口启动按自身窗口标签加载绑定仓库 + 动态窗口最小权限
// ============================================================================
describe('Wave 11A R2 P1-04: 新窗口绑定仓库冷启动与动态窗口能力权限', () => {
  it('IPC 契约：按调用方窗口标签调用 action_dispatch 获取绑定仓库快照，无绑定返回 null 并拒绝畸形载荷', async () => {
    expect(buildWindowBoundRepoSnapshotActionId()).toBe(
      WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX,
    );
    expect(buildWindowBoundRepoSnapshotActionId('  ')).toBe(
      WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX,
    );
    expect(buildWindowBoundRepoSnapshotActionId('repo-window-3')).toBe(
      'window.bound_repo_snapshot:repo-window-3',
    );
    expect(() => buildWindowBoundRepoSnapshotActionId('repo-window\n1')).toThrow();

    expect(parseWindowBoundRepoSnapshotResponse(null)).toBeNull();
    expect(parseWindowBoundRepoSnapshotResponse(undefined)).toBeNull();
    expect(() =>
      parseWindowBoundRepoSnapshotResponse({
        windowLabel: 'repo-window-3',
        repoId: 'repo-a',
        snapshot: makeRepoSnapshot({ repoId: 'repo-mismatch' }),
      }),
    ).toThrow();

    const boundSnapshot = makeRepoSnapshot({
      repoId: 'repo-win-3',
      worktreePath: '/tmp/turret-win-3',
      stateVersion: 5,
    });
    const dispatchedCalls: Array<{ command: string; actionId: string; repoId: unknown }> = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        const actionId = readStringArg(args, 'actionId');
        dispatchedCalls.push({ command, actionId, repoId: args?.repoId });
        if (actionId === 'window.bound_repo_snapshot:repo-window-3') {
          return asIpcResult<T>({
            windowLabel: 'repo-window-3',
            repoId: 'repo-win-3',
            snapshot: boundSnapshot,
          });
        }
        return asIpcResult<T>(null);
      },
    });

    const bound = await getWindowBoundRepoSnapshot('repo-window-3');
    expect(bound).toEqual({
      windowLabel: 'repo-window-3',
      repoId: 'repo-win-3',
      snapshot: boundSnapshot,
    });

    const unbound = await getWindowBoundRepoSnapshot('main');
    expect(unbound).toBeNull();

    expect(dispatchedCalls).toEqual([
      {
        command: IPC_COMMANDS.ACTION_DISPATCH,
        actionId: 'window.bound_repo_snapshot:repo-window-3',
        repoId: null,
      },
      {
        command: IPC_COMMANDS.ACTION_DISPATCH,
        actionId: 'window.bound_repo_snapshot:main',
        repoId: null,
      },
    ]);
  });

  it('repoStore.loadBoundRepoForWindow 与 bootstrapWindowRepositoryOnStartup：有绑定立即加载，无绑定优雅回退，且不覆盖用户手动切仓', async () => {
    const boundSnap = makeRepoSnapshot({
      repoId: 'repo-bound-dynamic',
      worktreePath: '/tmp/repo-bound-dynamic',
      stateVersion: 3,
    });
    const manualSnap = makeRepoSnapshot({
      repoId: 'repo-manual-opened',
      worktreePath: '/tmp/repo-manual-opened',
      stateVersion: 1,
    });
    const gate = createDeferred<unknown>();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = args?.request as { nonce: string };
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimeMs: Date.now(),
            platform: 'macos',
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeBootstrapResponse());
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readStringArg(args, 'actionId');
          if (actionId === 'window.bound_repo_snapshot:repo-window-1') {
            return asIpcResult<T>({
              windowLabel: 'repo-window-1',
              repoId: boundSnap.repoId,
              snapshot: boundSnap,
            });
          }
          if (actionId === 'window.bound_repo_snapshot:repo-window-race') {
            return asIpcResult<T>(await gate.promise);
          }
          return asIpcResult<T>(null);
        }
        throw new Error(`Unexpected IPC command: ${command}`);
      },
    });

    // 1. 已绑定动态仓库窗口 -> 加载绑定快照且不走无仓回退布局
    const storeBound = createRepoStore();
    const loadedSnapshots: RepoSnapshot[] = [];
    let fallbackCount = 0;

    const bootBound = await bootstrapWindowRepositoryOnStartup({
      windowLabel: 'repo-window-1',
      isMounted: () => true,
      repo: storeBound,
      onBoundSnapshotLoaded: (snap) => {
        loadedSnapshots.push(snap);
      },
      onFallbackNoRepoLayout: () => {
        fallbackCount += 1;
      },
    });
    expect(bootBound?.repoId).toBe('repo-bound-dynamic');
    expect(storeBound.activeRepoId).toBe('repo-bound-dynamic');
    expect(storeBound.snapshot?.stateVersion).toBe(3);
    expect(loadedSnapshots).toHaveLength(1);
    expect(fallbackCount).toBe(0);

    // 2. 未绑定窗口 -> 保持空仓态并执行无仓回退布局
    const storeUnbound = createRepoStore();
    let unboundFallbackEpoch = -1;
    const bootUnbound = await bootstrapWindowRepositoryOnStartup({
      windowLabel: 'main',
      isMounted: () => true,
      repo: storeUnbound,
      onBoundSnapshotLoaded: () => {
        throw new Error('Unbound window must not call onBoundSnapshotLoaded');
      },
      onFallbackNoRepoLayout: (epoch) => {
        unboundFallbackEpoch = epoch;
      },
    });
    expect(bootUnbound).toBeNull();
    expect(storeUnbound.activeRepoId).toBeNull();
    expect(storeUnbound.lastError).toBeNull();
    expect(unboundFallbackEpoch).toBe(storeUnbound.selectionGeneration);

    // 3. 并发竞态保护：冷启动查询在途期间用户已手动打开其他仓库 -> 迟到启动快照不得覆盖
    const storeRace = createRepoStore();
    const pendingLoad = storeRace.loadBoundRepoForWindow('repo-window-race');
    const manualGen = storeRace.selectRepo(manualSnap.repoId);
    expect(storeRace.applySnapshot(manualSnap, { generation: manualGen })).toBe(true);

    gate.resolve({
      windowLabel: 'repo-window-race',
      repoId: boundSnap.repoId,
      snapshot: boundSnap,
    });
    const raceResult = await pendingLoad;
    expect(raceResult).toBeNull();
    expect(storeRace.activeRepoId).toBe('repo-manual-opened');
    expect(storeRace.snapshot?.repoId).toBe('repo-manual-opened');
  });

  it('真实挂载 App.svelte：动态仓库窗口 repo-window-7 启动自动加载绑定仓库并同步布局，无绑定窗口优雅保持空仓态', async () => {
    const boundSnap = makeRepoSnapshot({
      repoId: 'repo-bound-7',
      worktreePath: '/tmp/projects/bound-alpha',
      gitDirPath: '/tmp/projects/bound-alpha/.git',
      headBranch: 'feature/bound-7',
      stateVersion: 4,
    });
    const layoutLoads: Array<string | null> = [];

    const transport: IpcTransportAdapter = {
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = args?.request as { nonce: string };
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimeMs: Date.now(),
            platform: 'macos',
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeBootstrapResponse());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = readNullableStringArg(args, 'repoId');
          layoutLoads.push(reqRepoId);
          const rawKind = args ? Reflect.get(args, 'windowKind') : 'main';
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          const loaded: LayoutSnapshot = {
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
            windowKind,
          };
          return asIpcResult<T>(loaded);
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.REPO_GET_DIFF) {
          const req = args?.request as DiffRequest;
          return asIpcResult<T>(makeMockDiffResponse(req));
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readStringArg(args, 'actionId');
          if (actionId === 'window.bound_repo_snapshot:repo-window-7') {
            return asIpcResult<T>({
              windowLabel: 'repo-window-7',
              repoId: boundSnap.repoId,
              snapshot: boundSnap,
            });
          }
          if (actionId === 'window.bound_repo_snapshot:repo-window-empty') {
            return asIpcResult<T>(null);
          }
          return asIpcResult<T>(undefined);
        }
        return asIpcResult<T>(undefined);
      },
    };
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mountedBound: Record<string, unknown> | null = null;
    let mountedUnbound: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );

      // 场景 A：已绑定仓库的动态窗口启动
      const boundRoot = host.createHostRoot();
      mountedBound = mount(ClientApp, {
        target: boundRoot,
        renderer: host.renderer,
        props: {
          windowLabel: 'repo-window-7',
          windowBridge: null,
        },
      });
      flushSync();
      await flushAsyncTicks(16);

      expect(repoStore.activeRepoId).toBe('repo-bound-7');
      expect(repoStore.snapshot?.headBranch).toBe('feature/bound-7');
      expect(layoutStore.layout.repoId).toBe('repo-bound-7');
      expect(layoutLoads).toContain('repo-bound-7');

      const repoNameEl = host.findByTestId(boundRoot, 'toolbar-repo-name');
      expect(repoNameEl).not.toBeNull();
      expect(host.getTextContent(repoNameEl!)).toContain('bound-alpha');

      const headBadgeEl = host.findByTestId(boundRoot, 'toolbar-head-badge');
      expect(headBadgeEl).not.toBeNull();
      expect(host.getTextContent(headBadgeEl!)).toContain('feature/bound-7');

      await unmount(mountedBound);
      mountedBound = null;

      // 重置单例后再验证场景 B：未绑定仓库窗口保持空仓态
      repoStore.reset();
      layoutStore.reset();
      draftStore.reset();
      layoutLoads.length = 0;

      const emptyRoot = host.createHostRoot();
      mountedUnbound = mount(ClientApp, {
        target: emptyRoot,
        renderer: host.renderer,
        props: {
          windowLabel: 'repo-window-empty',
          windowBridge: null,
        },
      });
      flushSync();
      await flushAsyncTicks(16);

      expect(repoStore.activeRepoId).toBeNull();
      expect(repoStore.lastError).toBeNull();
      expect(layoutLoads).toContain(null);

      const emptyRepoName = host.findByTestId(emptyRoot, 'toolbar-repo-name');
      expect(emptyRepoName).not.toBeNull();
      expect(host.getTextContent(emptyRepoName!)).toContain('No Repository Open');
    } finally {
      if (mountedBound !== null) {
        await unmount(mountedBound);
      }
      if (mountedUnbound !== null) {
        await unmount(mountedUnbound);
      }
      restoreGlobals();
    }
  });

  it('capabilities/default.json：覆盖 main 与动态仓库窗口标签（repo-window-*），不放宽到通配 "*" 且保持最小权限集合', () => {
    const capPath = path.join(REPO_ROOT, 'src-tauri', 'capabilities', 'default.json');
    const cap = JSON.parse(fs.readFileSync(capPath, 'utf8')) as {
      identifier: string;
      windows: string[];
      permissions: string[];
    };

    expect(cap.identifier).toBe('default');
    expect(cap.windows).toContain('main');
    expect(cap.windows).not.toContain('*');

    // 验证动态仓库窗口标签（如 repo-window-1 / repo-window-42）被能力窗口模式精确命中
    const matchesWindowPattern = (label: string): boolean =>
      cap.windows.some((pattern) => {
        if (pattern === label) {
          return true;
        }
        if (pattern.endsWith('*')) {
          return label.startsWith(pattern.slice(0, -1));
        }
        return false;
      });

    expect(matchesWindowPattern('main')).toBe(true);
    expect(matchesWindowPattern('repo-window-1')).toBe(true);
    expect(matchesWindowPattern('repo-window-42')).toBe(true);
    expect(matchesWindowPattern('unrelated-external-window')).toBe(false);

    // 精确保持 main 既有 8 项最小权限集合，绝不授予多余权限
    expect(cap.permissions).toEqual([
      'core:default',
      'core:window:allow-set-size',
      'core:window:allow-set-position',
      'core:window:allow-close',
      'core:window:allow-destroy',
      'core:window:allow-minimize',
      'core:window:allow-unminimize',
      'core:window:allow-set-focus',
    ]);
  });
});

// ============================================================================
// P1-06: 关闭被阻止或销毁失败时不提前释放仓库资源、不陷入重入死循环
// ============================================================================
describe('Wave 11A R2 P1-06: 前端关闭失败/中止防提前释放与状态恢复', () => {
  it('createNativeWindowCloseController：destroy() 失败与 close() 重入/中止时绝不死循环并安全恢复 isClosing', async () => {
    let destroyAttempts = 0;
    let closeAttempts = 0;
    let flushCount = 0;
    const failedErrors: CommandError[] = [];
    let shouldFailDestroy = true;
    let shouldFailClose = true;
    let reentrantCloseOutcome: NativeWindowCloseOutcome | null = null;
    let reentrantPrevented = false;

    const controller = createNativeWindowCloseController({
      bridge: {
        async destroy() {
          destroyAttempts += 1;
          if (shouldFailDestroy) {
            throw {
              code: 'Internal',
              message: 'platform refused destroy()',
              retryable: true,
              details: null,
            };
          }
        },
        async close() {
          closeAttempts += 1;
          if (shouldFailClose) {
            throw {
              code: 'Internal',
              message: 'platform refused close()',
              retryable: true,
              details: null,
            };
          }
          // 模拟 Tauri close() 重入触发 onCloseRequested 后被系统/用户中止关闭
          reentrantPrevented = false;
          reentrantCloseOutcome = await controller.handleCloseRequested({
            preventDefault() {
              reentrantPrevented = true;
            },
          });
        },
      },
      prepareAndFlushLayout: async () => {
        flushCount += 1;
      },
      onCloseFailed: (err) => {
        failedErrors.push(err);
      },
    });

    // 1. destroy() 与 close() 同时失败 -> 布局已落盘、isClosing 安全恢复为 false、可重试
    let firstPrevented = false;
    const res1 = await controller.handleCloseRequested({
      preventDefault() {
        firstPrevented = true;
      },
    });
    expect(firstPrevented).toBe(true);
    expect(res1.outcome).toBe('failed');
    expect(res1.layoutFlushed).toBe(true);
    expect(controller.isClosing).toBe(false);
    expect(destroyAttempts).toBe(1);
    expect(closeAttempts).toBe(1);
    expect(flushCount).toBe(1);
    expect(failedErrors).toHaveLength(1);

    // 2. destroy() 失败但 close() 重入触发 onCloseRequested -> 重入事件放行不 preventDefault、不递归、结束后 isClosing 恢复 false
    shouldFailClose = false;
    let secondPrevented = false;
    const res2 = await controller.handleCloseRequested({
      preventDefault() {
        secondPrevented = true;
      },
    });
    expect(secondPrevented).toBe(true);
    expect(res2.outcome).toBe('closed_fallback');
    expect(reentrantCloseOutcome).toEqual({
      outcome: 'passthrough',
      layoutFlushed: false,
      error: null,
    });
    expect(reentrantPrevented).toBe(false);
    expect(destroyAttempts).toBe(2);
    expect(closeAttempts).toBe(2);
    expect(flushCount).toBe(2);
    expect(controller.isClosing).toBe(false);

    // 3. 存活窗口随后再次关闭且 destroy() 成功 -> 正常完成销毁
    shouldFailDestroy = false;
    const res3 = await controller.handleCloseRequested({
      preventDefault() {},
    });
    expect(res3.outcome).toBe('destroyed');
    expect(res3.layoutFlushed).toBe(true);
    expect(destroyAttempts).toBe(3);
    expect(flushCount).toBe(3);
    expect(controller.isClosing).toBe(false);
  });

  it('真实挂载 App.svelte：onCloseRequested 中 destroy()/close() 失败时不清空 repoStore、不破坏广播监听且后续可重试关闭', async () => {
    const initialSnap = makeRepoSnapshot({
      repoId: 'repo-p106-live',
      worktreePath: '/tmp/repo-p106-live',
      stateVersion: 2,
    });
    const updatedSnap = makeRepoSnapshot({
      repoId: 'repo-p106-live',
      worktreePath: '/tmp/repo-p106-live',
      stateVersion: 3,
      headBranch: 'main',
    });

    let layoutSaveCalls = 0;
    let shouldFailDestroy = true;
    let shouldFailClose = true;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = args?.request as { nonce: string };
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimeMs: Date.now(),
            platform: 'macos',
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeBootstrapResponse());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = readNullableStringArg(args, 'repoId');
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          layoutSaveCalls += 1;
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.REPO_GET_DIFF) {
          const req = args?.request as DiffRequest;
          return asIpcResult<T>(makeMockDiffResponse(req));
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readStringArg(args, 'actionId');
          if (actionId === 'window.bound_repo_snapshot:repo-window-106') {
            return asIpcResult<T>({
              windowLabel: 'repo-window-106',
              repoId: initialSnap.repoId,
              snapshot: initialSnap,
            });
          }
          return asIpcResult<T>(undefined);
        }
        return asIpcResult<T>(undefined);
      },
    });

    const mockBridge = createMockNativeWindowBridge({
      async onDestroy() {
        if (shouldFailDestroy) {
          throw new Error('simulated native destroy failure');
        }
      },
      async onClose() {
        if (shouldFailClose) {
          throw new Error('simulated native close failure');
        }
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mountedApp: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mountedApp = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: {
          windowLabel: 'repo-window-106',
          windowBridge: mockBridge.bridge,
        },
      });
      flushSync();
      await flushAsyncTicks(16);

      expect(repoStore.activeRepoId).toBe('repo-p106-live');
      expect(repoStore.snapshot?.stateVersion).toBe(2);

      // 1. 触发窗口关闭请求，但底层 destroy() 与 close() 均失败
      const firstClose = await mockBridge.emitCloseRequested();
      await flushAsyncTicks(10);

      expect(firstClose.prevented).toBe(true);
      expect(mockBridge.getDestroyCalls()).toBe(1);
      expect(mockBridge.getCloseCalls()).toBe(1);
      expect(layoutSaveCalls).toBeGreaterThanOrEqual(1);

      // 核心断言：窗口仍存活时绝未提前释放或清空 repoStore
      expect(repoStore.activeRepoId).toBe('repo-p106-live');
      expect(repoStore.snapshot?.repoId).toBe('repo-p106-live');
      expect(repoStore.snapshot?.stateVersion).toBe(2);

      // 核心断言：仓库快照广播监听依然存活，能够继续接收后端增量刷新
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId: updatedSnap.repoId,
        stateVersion: updatedSnap.stateVersion,
        seq: 10,
        payload: { snapshot: updatedSnap },
      });
      await flushAsyncTicks(8);
      expect(repoStore.snapshot?.stateVersion).toBe(3);
      expect(repoStore.snapshot?.headBranch).toBe('main');

      // 2. 修复底层销毁后再次触发关闭，验证关闭状态机已恢复而不是被卡死
      shouldFailDestroy = false;
      shouldFailClose = false;
      const secondClose = await mockBridge.emitCloseRequested();
      await flushAsyncTicks(8);
      expect(secondClose.prevented).toBe(true);
      expect(mockBridge.getDestroyCalls()).toBe(2);
    } finally {
      if (mountedApp !== null) {
        await unmount(mountedApp);
      }
      restoreGlobals();
    }
  });
});

// ============================================================================
// P1-24: Open Quickly 前端真实动作接线（不误开 11B–11D 其他动作）
// ============================================================================
describe('Wave 11A R2 P1-24: repo.open_quickly 真实动作接线与轻量面板交互', () => {
  it('生产动作执行器与 ToolbarController：repo.open_quickly 经菜单与快捷键均 executed === true，同时保持 10P 基线与 11B–11D 隔离', async () => {
    // 1. 冻结目录元数据保持原状，但生产精准白名单放行 repo.open_quickly（不误开同为 11B.1 的 window.bookmarks）
    const openQuicklyDef = getActionById('repo.open_quickly');
    const bookmarksDef = getActionById('window.bookmarks');
    const fetchDef = getActionById('remote.fetch');

    expect(ACTION_CATALOG).toHaveLength(43);
    expect(openQuicklyDef?.implementedInWave).toBe('11B.1');
    expect(openQuicklyDef?.macosShortcut).toBe('Cmd+Shift+O');
    expect(openQuicklyDef?.windowsShortcut).toBe('Ctrl+O');
    expect(PRODUCTION_EXTRA_DELIVERED_ACTION_IDS.has('repo.open_quickly')).toBe(true);
    expect(PRODUCTION_REQUIRED_ACTION_IDS).toContain('repo.open_quickly');
    expect(PRODUCTION_NATIVE_MENU_ACTION_IDS).toContain('repo.open_quickly');

    expect(openQuicklyDef && isActionDeliveredInProduction(openQuicklyDef)).toBe(true);
    expect(bookmarksDef && isActionDeliveredInProduction(bookmarksDef)).toBe(false);
    expect(fetchDef && isActionDeliveredInProduction(fetchDef)).toBe(false);

    // 2. 10P 基线 store 仍拒绝 repo.open_quickly 为 not_implemented（零回归）
    const baselineStore = createActionsStore();
    const unregBaseline = baselineStore.registerHandler('repo.open_quickly', () => {});
    const baselineRes = await baselineStore.dispatchAction(
      'repo.open_quickly',
      makeContext(),
    );
    unregBaseline();
    expect(baselineRes.executed).toBe(false);
    expect(baselineRes.reason).toBe('not_implemented');

    // 3. 生产 actionsStore 执行 repo.open_quickly -> executed: true，window.bookmarks 仍为 not_implemented
    const prodStore = createActionsStore({
      deliveredWaves: PRODUCTION_DELIVERED_WAVES,
    });
    const shellState = createStandaloneProductionShellState();
    let customOpenQuicklyCount = 0;
    const reg = registerProductionShellActions(prodStore, shellState, {
      onStageAll: () => {},
      onUnstageAll: () => {},
      onToggleStageSelected: () => {},
      onCommit: () => {},
      onOperationContinue: () => {},
      onOperationSkip: () => {},
      onOperationAbort: () => {},
      onOpenQuickly: () => {
        customOpenQuicklyCount += 1;
        shellState.setOpenQuicklyOpen?.(true);
      },
    });
    const unregBookmarks = prodStore.registerHandler('window.bookmarks', () => {});

    try {
      const dispatchRes = await prodStore.dispatchAction(
        'repo.open_quickly',
        makeContext({ hasRepo: false }),
      );
      expect(dispatchRes.executed).toBe(true);
      expect(dispatchRes.reason).toBeUndefined();
      expect(customOpenQuicklyCount).toBe(1);
      expect(shellState.snapshot().openQuicklyOpen).toBe(true);

      const blockedBookmarks = await prodStore.dispatchAction(
        'window.bookmarks',
        makeContext(),
      );
      expect(blockedBookmarks.executed).toBe(false);
      expect(blockedBookmarks.reason).toBe('not_implemented');

      // 原生菜单同步项包含启用态 repo.open_quickly（无仓时同样可用）
      const menuItems = buildNativeMenuSyncItems(makeContext({ hasRepo: false }));
      expect(menuItems.find((item) => item.id === 'repo.open_quickly')?.enabled).toBe(true);
    } finally {
      unregBookmarks();
      reg.dispose();
    }

    // 4. ToolbarController 菜单（全局与专属事件）与双端快捷键（macOS Cmd+Shift+O / Windows Ctrl+O）全链路 executed: true
    let clock = 1_000;
    let toolbarOpenQuicklyCalls = 0;
    const toolbarActions = createActionsStore({
      deliveredWaves: PRODUCTION_DELIVERED_WAVES,
    });
    const toolbarCtrl = createToolbarController({
      actions: toolbarActions,
      now: () => clock,
      dedupWindowMs: 80,
      getWindowLabel: () => 'main',
      getContext: () => makeContext({ hasRepo: false }),
      onOpenQuickly: () => {
        toolbarOpenQuicklyCalls += 1;
      },
    });

    expect(TOOLBAR_ACTION_IDS.OPEN_QUICKLY).toBe('repo.open_quickly');
    expect(toolbarCtrl.evaluateAction('repo.open_quickly')).toEqual({
      enabled: true,
      implemented: true,
      reason: null,
    });
    expect(toolbarCtrl.evaluateAction('window.bookmarks').reason).toBe('not_implemented');

    const globalMenuOutcome = await toolbarCtrl.handleNativeMenuEvent({
      eventName: TAURI_ACTION_EVENT_NAME,
      repoId: null,
      stateVersion: null,
      seq: 1,
      payload: {
        actionId: 'repo.open_quickly',
        invocationId: 'inv-oq-global-1',
        windowLabel: 'main',
      },
    });
    expect(globalMenuOutcome?.executed).toBe(true);
    expect(globalMenuOutcome?.reason).toBeUndefined();
    expect(toolbarOpenQuicklyCalls).toBe(1);

    clock += 200;
    const specificMenuOutcome = await toolbarCtrl.handleNativeMenuEvent({
      eventName: 'turret:action:repo/open_quickly',
      repoId: null,
      stateVersion: null,
      seq: 2,
      payload: {
        invocationId: 'inv-oq-specific-2',
        windowLabel: 'main',
      },
    });
    expect(specificMenuOutcome?.executed).toBe(true);
    expect(toolbarOpenQuicklyCalls).toBe(2);

    clock += 200;
    let macPrevented = false;
    const macShortcutOutcome = await toolbarCtrl.handleKeyDown(
      {
        key: 'o',
        code: 'KeyO',
        metaKey: true,
        shiftKey: true,
        preventDefault() {
          macPrevented = true;
        },
      },
      { platform: 'macos' },
    );
    expect(macShortcutOutcome?.executed).toBe(true);
    expect(macPrevented).toBe(true);
    expect(toolbarOpenQuicklyCalls).toBe(3);

    clock += 200;
    let winPrevented = false;
    const winShortcutOutcome = await toolbarCtrl.handleKeyDown(
      {
        key: 'o',
        code: 'KeyO',
        ctrlKey: true,
        shiftKey: false,
        preventDefault() {
          winPrevented = true;
        },
      },
      { platform: 'windows' },
    );
    expect(winShortcutOutcome?.executed).toBe(true);
    expect(winPrevented).toBe(true);
    expect(toolbarOpenQuicklyCalls).toBe(4);

    toolbarCtrl.dispose();
  });

  it('真实挂载 App.svelte：菜单与 Cmd+Shift+O 打开 Open Quickly 面板、Esc 关闭恢复焦点、提交路径触发 windowFocusOrOpenRepo', async () => {
    const focusRequests: WindowFocusRequest[] = [];
    const menuSyncPayloads: string[] = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = args?.request as { nonce: string };
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimeMs: Date.now(),
            platform: 'macos',
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeBootstrapResponse());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = readNullableStringArg(args, 'repoId');
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = args?.request as WindowFocusRequest;
          focusRequests.push(req);
          const response: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: 'repo-window-9',
            repoId: 'repo-opened-9',
            canonicalWorktreePath: req.path,
            canonicalGitDirPath: `${req.path}/.git`,
            snapshot: makeRepoSnapshot({
              repoId: 'repo-opened-9',
              worktreePath: req.path,
            }),
          };
          return asIpcResult<T>(response);
        }
        if (command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readStringArg(args, 'actionId');
          if (actionId.startsWith('menu.sync:')) {
            menuSyncPayloads.push(actionId.slice('menu.sync:'.length));
          }
          return asIpcResult<T>(undefined);
        }
        return asIpcResult<T>(undefined);
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mountedApp: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mountedApp = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: {
          windowLabel: 'main',
          windowBridge: null,
        },
      });
      flushSync();
      await flushAsyncTicks(16);

      // 验证 menu.sync 同步中 repo.open_quickly 为启用态
      expect(menuSyncPayloads.length).toBeGreaterThanOrEqual(1);
      const latestMenuSync = JSON.parse(
        menuSyncPayloads[menuSyncPayloads.length - 1],
      ) as { items: Array<{ id: string; enabled: boolean }> };
      expect(
        latestMenuSync.items.find((item) => item.id === 'repo.open_quickly')?.enabled,
      ).toBe(true);

      // 1. 空仓冷启动默认呈现 Bookmarks 启动台；切换到 Working Copy 后聚焦 file-list-slot，再由原生菜单触发 repo.open_quickly
      expect(host.findByTestId(root, 'bookmarks-slot')).not.toBeNull();
      const wcTab = host.findByTestId(root, 'shell-view-tab-working-copy');
      expect(wcTab).not.toBeNull();
      host.dispatchEvent(wcTab!, 'click');
      flushSync();
      await flushAsyncTicks(4);

      const fileListSlot = host.findByTestId(root, 'file-list-slot');
      expect(fileListSlot).not.toBeNull();
      host.setActiveElement(fileListSlot!);
      host.dispatchWindowEvent('focusin', { target: fileListSlot! });
      await flushAsyncTicks(4);

      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId: null,
        stateVersion: null,
        seq: 201,
        payload: {
          actionId: 'repo.open_quickly',
          invocationId: 'menu-open-quickly-1',
          windowLabel: 'main',
        },
      });
      await flushAsyncTicks(10);

      const panelAfterMenu = host.findByTestId(root, 'open-quickly-panel');
      const inputAfterMenu = host.findByTestId(root, 'open-quickly-input');
      expect(panelAfterMenu).not.toBeNull();
      expect(inputAfterMenu).not.toBeNull();
      expect(document.activeElement).toBe(inputAfterMenu);

      // 2. 按 Esc 关闭 Open Quickly 并验证焦点恢复至先前的 file-list-slot
      const escEvent = createMockKeyboardEvent({ key: 'Escape', code: 'Escape' });
      host.dispatchEvent(inputAfterMenu!, 'keydown', {
        key: 'Escape',
        code: 'Escape',
        preventDefault: escEvent.preventDefault,
        stopPropagation: escEvent.stopPropagation,
      });
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'open-quickly-panel')).toBeNull();
      expect(document.activeElement).toBe(fileListSlot);

      // 3. 超过 Toolbar 80ms 防双触发窗口后，用快捷键 Cmd+Shift+O 再次打开并提交路径（保留尾部空格验证路径原样透传）
      await sleepMs(95);
      const cmdShiftO = createMockKeyboardEvent({
        key: 'o',
        code: 'KeyO',
        metaKey: true,
        shiftKey: true,
      });
      host.dispatchWindowEvent('keydown', cmdShiftO);
      await flushAsyncTicks(10);

      expect(cmdShiftO.defaultPrevented).toBe(true);
      const inputAfterShortcut = host.findByTestId(root, 'open-quickly-input');
      const formAfterShortcut = host.findByTestId(root, 'open-quickly-form');
      expect(inputAfterShortcut).not.toBeNull();
      expect(formAfterShortcut).not.toBeNull();
      expect(document.activeElement).toBe(inputAfterShortcut);

      const targetPath = '/tmp/my-repo-with-trailing-space ';
      inputAfterShortcut!.value = targetPath;
      host.dispatchEvent(inputAfterShortcut!, 'input');
      host.dispatchEvent(formAfterShortcut!, 'submit');
      await flushAsyncTicks(12);

      expect(focusRequests).toHaveLength(1);
      expect(focusRequests[0].path).toBe(targetPath);
      expect(focusRequests[0].preferredWindowLabel).toBe('main');
      expect(focusRequests[0].requestId).toMatch(/^open-quickly-/);
      expect(host.findByTestId(root, 'open-quickly-panel')).toBeNull();
      expect(document.activeElement).toBe(fileListSlot);
    } finally {
      if (mountedApp !== null) {
        await unmount(mountedApp);
      }
      restoreGlobals();
    }
  });
});
