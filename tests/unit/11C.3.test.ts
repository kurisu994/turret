import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { render } from 'svelte/server';
import type * as SvelteStoreNamespace from 'svelte/store';
import { describe, expect, it, vi } from 'vitest';
import type { ActionRuntimeContext } from '$lib/actions';
import type { CommandError, RepoSnapshot } from '$lib/ipc';
import type {
  PullStrategy,
  RefEntry,
  RefTreeSnapshot,
  SyncAuthMode,
  SyncOperationResponse,
  SyncStreamFrame,
} from '$lib/ipc_m11';
import {
  createActionsStore,
  type ActionsStore,
} from '$stores/actions.svelte';
import Sync from '../../src/components/toolbar/Sync.svelte';
import * as SyncModule from '../../src/components/toolbar/Sync.svelte';
import Branch from '../../src/components/toolbar/Branch.svelte';
import * as BranchModule from '../../src/components/toolbar/Branch.svelte';
import Push from '../../src/components/toolbar/Push.svelte';
import * as PushModule from '../../src/components/toolbar/Push.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
} from '../ui/a-shared';

const __filename = fileURLToPath(import.meta.url);
const __dirname = path.dirname(__filename);
const REPO_ROOT = path.resolve(__dirname, '../..');

const svelteStoreClientUrl = pathToFileURL(
  fs.realpathSync(
    path.resolve(REPO_ROOT, 'node_modules/svelte/src/store/index-client.js'),
  ),
).href;
const { fromStore, writable }: typeof SvelteStoreNamespace = await import(
  svelteStoreClientUrl
);

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
}

/** 创建可精确控序的 Deferred 句柄，用于复现异步同步进行中、取消与失败恢复 */
function createDeferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/**
 * 以兼容 tsc --noEmit（declare module '*.svelte' 仅含 default）与 svelte-check 的方式读取 .svelte 模块导出
 */
function readModuleExport<T>(mod: object, exportName: string): T {
  if (!(exportName in mod)) {
    throw new Error(`Expected module export "${exportName}" to exist`);
  }
  const candidate: unknown = Reflect.get(mod, exportName);
  const widened: unknown = candidate;
  return widened as T;
}

// ── 与 Sync.svelte / Branch.svelte / Push.svelte <script module> 对齐的测试契约类型 ──

type SyncUpstreamStatus = 'unknown' | 'configured' | 'none';
type PushUpstreamStatus = 'unknown' | 'configured' | 'none';

interface SyncProgressState {
  active: boolean;
  operationId: string | null;
  repoId: string | null;
  kind: 'fetch' | 'pull' | 'push' | null;
  phase: string | null;
  percent: number | null;
  message: string | null;
  authWaiting: boolean;
  authPromptHint: string | null;
  cancelling: boolean;
  refreshFailed?: boolean;
  refreshError?: string | null;
  lastError: CommandError | null;
  lastNotice?: string | null;
}

interface SyncFetchTriggerPayload {
  repoId: string;
  remoteName: string | null;
  prune: boolean;
  authMode: SyncAuthMode;
  expectedStateVersion: number;
}

interface SyncPullTriggerPayload {
  repoId: string;
  remoteName: string | null;
  branchName: string | null;
  strategy: PullStrategy;
  authMode: SyncAuthMode;
  expectedStateVersion: number;
}

interface BranchNameValidationResult {
  valid: boolean;
  error: string | null;
  code: string | null;
}

interface BranchStartPointValidationResult {
  valid: boolean;
  normalized: string | null;
  error: string | null;
}

interface BranchCheckoutTriggerPayload {
  repoId: string;
  targetRef: string;
  fullRefName: string;
  intent: 'Checkout';
  expectedStateVersion: number;
}

interface BranchCreateTriggerPayload {
  repoId: string;
  name: string;
  startPoint: string | null;
  checkoutAfterCreate: boolean;
  expectedStateVersion: number;
}

interface PushUpstreamInfo {
  hasRepo: boolean;
  repoId: string | null;
  headKind: RepoSnapshot['headKind'] | null;
  branchName: string | null;
  upstreamStatus: PushUpstreamStatus;
  upstreamFullName: string | null;
  remoteName: string | null;
  ahead: number;
  behind: number;
  diverged: boolean;
  isPublishMode: boolean;
}

interface PushTriggerPayload {
  repoId: string;
  remoteName: string | null;
  branchName: string | null;
  setUpstream: boolean;
  publish: boolean;
  authMode: SyncAuthMode;
  expectedStateVersion: number;
}

interface SyncBranchTrackingInfo {
  hasRepo: boolean;
  repoId: string | null;
  headKind: RepoSnapshot['headKind'] | null;
  branchName: string | null;
  headDisplayLabel: string;
  upstreamStatus: SyncUpstreamStatus;
  upstreamFullName: string | null;
  upstreamDisplayName: string | null;
  remoteName: string | null;
  ahead: number;
  behind: number;
  diverged: boolean;
  hasAheadBehind: boolean;
  lastFetchTimestampMs: number | null;
}

interface BranchDropdownItem {
  shortName: string;
  fullName: string;
  targetOid: string;
  isHead: boolean;
  upstreamFullName: string | null;
  ahead: number;
  behind: number;
  diverged: boolean;
  hasAheadBehind: boolean;
  dirty: boolean;
}

interface BranchStartPointDraft {
  startPointSelect: string;
  customStartPoint: string;
}

interface PushActionCapability {
  actionId: string;
  enabled: boolean;
  reason: string | null;
  shortcutLabel: string | null;
  title: string;
}

// 读取三个新建组件的 <script module> 导出
const DEFAULT_FETCH_PRUNE = readModuleExport<boolean>(
  SyncModule,
  'DEFAULT_FETCH_PRUNE',
);
const deriveSyncBranchTrackingInfo = readModuleExport<
  (
    snapshot: RepoSnapshot | null,
    refs: RefTreeSnapshot | null,
    explicitUpstreamStatus?: SyncUpstreamStatus,
  ) => SyncBranchTrackingInfo
>(SyncModule, 'deriveSyncBranchTrackingInfo');
const buildFetchTriggerPayload = readModuleExport<
  (params: {
    repoId: string;
    remoteName?: string | null;
    prune?: boolean;
    authMode?: SyncAuthMode;
    expectedStateVersion: number;
  }) => SyncFetchTriggerPayload
>(SyncModule, 'buildFetchTriggerPayload');
const buildPullTriggerPayload = readModuleExport<
  (params: {
    repoId: string;
    remoteName?: string | null;
    branchName?: string | null;
    strategy: PullStrategy;
    authMode?: SyncAuthMode;
    expectedStateVersion: number;
  }) => SyncPullTriggerPayload
>(SyncModule, 'buildPullTriggerPayload');
const createIdleSyncProgressState = readModuleExport<() => SyncProgressState>(
  SyncModule,
  'createIdleSyncProgressState',
);
const applySyncStreamFrame = readModuleExport<
  (current: SyncProgressState, frame: SyncStreamFrame) => SyncProgressState
>(SyncModule, 'applySyncStreamFrame');

const CUSTOM_START_POINT_SENTINEL = readModuleExport<string>(
  BranchModule,
  'CUSTOM_START_POINT_SENTINEL',
);
const validateBranchName = readModuleExport<
  (
    rawName: string,
    existingLocalBranches?: readonly string[],
  ) => BranchNameValidationResult
>(BranchModule, 'validateBranchName');
const validateBranchStartPoint = readModuleExport<
  (rawStartPoint: string | null | undefined) => BranchStartPointValidationResult
>(BranchModule, 'validateBranchStartPoint');
const resolveInitialStartPointDraft = readModuleExport<
  (
    prefillStartPoint: string | null | undefined,
    localBranches: readonly BranchDropdownItem[],
  ) => BranchStartPointDraft
>(BranchModule, 'resolveInitialStartPointDraft');
const buildBranchDropdownItems = readModuleExport<
  (snapshot: RepoSnapshot | null, refs: RefTreeSnapshot | null) => BranchDropdownItem[]
>(BranchModule, 'buildBranchDropdownItems');

const derivePushUpstreamInfo = readModuleExport<
  (
    snapshot: RepoSnapshot | null,
    refs: RefTreeSnapshot | null,
    explicitUpstreamStatus?: PushUpstreamStatus,
  ) => PushUpstreamInfo
>(PushModule, 'derivePushUpstreamInfo');
const buildPushTriggerPayload = readModuleExport<
  (params: {
    snapshot: RepoSnapshot;
    upstreamInfo: PushUpstreamInfo;
    explicitRemoteName?: string | null;
    authMode?: SyncAuthMode;
  }) => PushTriggerPayload
>(PushModule, 'buildPushTriggerPayload');
const evaluatePushActionCapability = readModuleExport<
  (
    ctx: ActionRuntimeContext,
    options: {
      snapshot: RepoSnapshot | null;
      upstreamInfo: PushUpstreamInfo;
      syncActive: boolean;
      actions?: ActionsStore;
      syncWithStore?: boolean;
      explicitOverride?: boolean;
      explicitSourceBranch?: string | null;
    },
  ) => PushActionCapability
>(PushModule, 'evaluatePushActionCapability');
const applyPushStreamFrame = readModuleExport<
  (current: SyncProgressState, frame: SyncStreamFrame) => SyncProgressState
>(PushModule, 'applyPushStreamFrame');

// ── 隔离测试夹具 ──

function makeRepoSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-11c3',
    worktreePath: '/tmp/turret-isolated/11c3',
    gitDirPath: '/tmp/turret-isolated/11c3/.git',
    stateVersion: 7,
    indexVersion: 3,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: '1234567890abcdef1234567890abcdef12345678',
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
    ...overrides,
  };
}

function makeBranchEntry(overrides: Partial<RefEntry> = {}): RefEntry {
  const shortName = overrides.shortName ?? 'main';
  return {
    fullName: overrides.fullName ?? `refs/heads/${shortName}`,
    shortName,
    kind: 'LocalBranch',
    targetOid: '1234567890abcdef1234567890abcdef12345678',
    isHead: false,
    upstreamFullName: 'refs/remotes/origin/main',
    aheadBehind: {
      ahead: 2,
      behind: 1,
      diverged: true,
    },
    remoteName: 'origin',
    ...overrides,
  };
}

function makeRefsSnapshot(
  overrides: Partial<RefTreeSnapshot> = {},
): RefTreeSnapshot {
  return {
    repoId: 'repo-11c3',
    stateVersion: 7,
    headRef: 'refs/heads/main',
    headOid: '1234567890abcdef1234567890abcdef12345678',
    dirty: false,
    lastFetchTimestampMs: 1_730_000_000_000,
    localBranches: [
      makeBranchEntry({
        shortName: 'main',
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: { ahead: 3, behind: 2, diverged: true },
      }),
      makeBranchEntry({
        shortName: 'feature/ui',
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      }),
      makeBranchEntry({
        shortName: 'release/v1',
        isHead: false,
        upstreamFullName: 'refs/remotes/origin/release/v1',
        aheadBehind: { ahead: 0, behind: 4, diverged: false },
      }),
    ],
    remoteBranches: [
      {
        fullName: 'refs/remotes/origin/main',
        shortName: 'origin/main',
        kind: 'RemoteBranch',
        targetOid: 'abcdefabcdefabcdefabcdefabcdefabcdefabcd',
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: 'origin',
      },
    ],
    tags: [],
    ...overrides,
  };
}

function makeSyncResponse(
  overrides: Partial<SyncOperationResponse> = {},
): SyncOperationResponse {
  return {
    operationId: 'op-sync-1',
    snapshot: makeRepoSnapshot({ stateVersion: 8 }),
    refs: makeRefsSnapshot({ stateVersion: 8 }),
    rejectedNonFastForward: false,
    hasConflicts: false,
    diagnosticOutput: '',
    ...overrides,
  };
}

// ============================================================================
// 1. Sync.svelte：Fetch（禁用默认 prune: true）、Pull Merge/Rebase、进度/AuthWaiting/取消与恢复
// ============================================================================

describe('11C.3 Sync.svelte — Fetch(无默认 prune)、Pull 策略、认证提示、取消与恢复（b05 / b06）', () => {
  it('R2-P0-01 守卫：普通 Fetch 默认绝不强制 prune: true，遵循用户 Git 配置，并正确展示分支/上游/差值与 Pull Merge/Rebase', async () => {
    expect(DEFAULT_FETCH_PRUNE).toBe(false);
    expect(
      buildFetchTriggerPayload({
        repoId: 'repo-11c3',
        expectedStateVersion: 7,
      }),
    ).toEqual({
      repoId: 'repo-11c3',
      remoteName: null,
      prune: false,
      authMode: 'foregroundInteractive',
      expectedStateVersion: 7,
    });

    const fetchedPayloads: SyncFetchTriggerPayload[] = [];
    const pulledPayloads: SyncPullTriggerPayload[] = [];
    const strategyChanges: PullStrategy[] = [];

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSync = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        onFetch?: (payload: SyncFetchTriggerPayload) => void | Promise<void>;
        onPull?: (payload: SyncPullTriggerPayload) => void | Promise<void>;
        onPullStrategyChange?: (strategy: PullStrategy) => void;
      }>('src/components/toolbar/Sync.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientSync, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: makeRepoSnapshot(),
          refs: makeRefsSnapshot(),
          onFetch: (payload) => {
            fetchedPayloads.push(payload);
          },
          onPull: (payload) => {
            pulledPayloads.push(payload);
          },
          onPullStrategyChange: (strategy) => {
            strategyChanges.push(strategy);
          },
        },
      });
      flushSync();

      // 展示当前分支、上游名称、ahead/behind 差值与分叉标记
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-current-branch')!).trim(),
      ).toBe('main');
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-upstream-name')!).trim(),
      ).toBe('origin/main');
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-ahead-count')!).trim(),
      ).toBe('↑3');
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-behind-count')!).trim(),
      ).toBe('↓2');
      expect(host.findByTestId(root, 'sync-diverged-badge')).not.toBeNull();

      // 点击 Fetch：必须发送 prune: false，绝不默认强制 prune: true
      const fetchBtn = host.findByTestId(root, 'sync-fetch-btn');
      expect(fetchBtn).not.toBeNull();
      expect(fetchBtn!.disabled).toBe(false);
      host.dispatchEvent(fetchBtn!, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(fetchedPayloads).toHaveLength(1);
      expect(fetchedPayloads[0]).toEqual({
        repoId: 'repo-11c3',
        remoteName: 'origin',
        prune: false,
        authMode: 'foregroundInteractive',
        expectedStateVersion: 7,
      });

      // 默认 Pull 策略为 merge：点击 Pull 触发 strategy: 'merge'
      const pullBtn = host.findByTestId(root, 'sync-pull-btn');
      expect(pullBtn).not.toBeNull();
      expect(pullBtn!.disabled).toBe(false);
      expect(pullBtn!.getAttribute('data-pull-strategy')).toBe('merge');
      host.dispatchEvent(pullBtn!, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(pulledPayloads).toHaveLength(1);
      // C-R1-P1-01：普通 Pull 不传 remoteName/branchName，由 Git 完整尊重当前分支的上游跟踪配置
      expect(pulledPayloads[0]).toEqual({
        repoId: 'repo-11c3',
        remoteName: null,
        branchName: null,
        strategy: 'merge',
        authMode: 'foregroundInteractive',
        expectedStateVersion: 7,
      });

      // 打开 Pull 策略下拉，切换为 rebase 后再次点击 Pull
      const strategyToggle = host.findByTestId(root, 'sync-pull-strategy-toggle');
      expect(strategyToggle).not.toBeNull();
      host.dispatchEvent(strategyToggle!, 'click');
      flushSync();

      expect(host.findByTestId(root, 'sync-pull-strategy-menu')).not.toBeNull();
      const rebaseOption = host.findByTestId(root, 'sync-pull-strategy-rebase');
      expect(rebaseOption).not.toBeNull();
      host.dispatchEvent(rebaseOption!, 'click');
      flushSync();

      expect(strategyChanges).toEqual(['rebase']);
      expect(host.findByTestId(root, 'sync-pull-strategy-menu')).toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-pull-strategy-badge')!).trim(),
      ).toBe('Rebase');

      host.dispatchEvent(pullBtn!, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(pulledPayloads).toHaveLength(2);
      expect(pulledPayloads[1]?.strategy).toBe('rebase');

      // 再次展开策略下拉并按 Escape 应关闭菜单
      host.dispatchEvent(strategyToggle!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'sync-pull-strategy-menu')).not.toBeNull();
      host.dispatchWindowEvent('keydown', {
        key: 'Escape',
        preventDefault: () => {},
        stopPropagation: () => {},
      });
      flushSync();
      expect(host.findByTestId(root, 'sync-pull-strategy-menu')).toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('Sync.svelte 在存在进行中合并冲突或 Detached HEAD 时禁用 Pull，但保留 Fetch 能力', async () => {
    const snapSignal = fromStore(
      writable<RepoSnapshot>(
        makeRepoSnapshot({
          operationKind: 'Merging',
          conflictCount: 2,
          conflictedPaths: ['a.txt', 'b.txt'],
        }),
      ),
    );

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSync = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
      }>('src/components/toolbar/Sync.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientSync, {
        target: root,
        renderer: host.renderer,
        props: {
          get snapshot() {
            return snapSignal.current;
          },
          refs: makeRefsSnapshot(),
        },
      });
      flushSync();

      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'sync-pull-btn')!.disabled).toBe(true);

      snapSignal.current = makeRepoSnapshot({
        headKind: 'Detached',
        headBranch: null,
      });
      flushSync();
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'sync-pull-btn')!.disabled).toBe(true);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('Sync.svelte 展示进度、阶段、AuthWaiting 醒目提示、取消按钮及失败后脱敏中文错误并恢复可操作', async () => {
    // 1. 验证纯流帧归约函数 applySyncStreamFrame（含 AuthWaiting 与凭据脱敏）
    let state = createIdleSyncProgressState();
    state = applySyncStreamFrame(state, {
      kind: 'progress',
      operationId: 'op-fetch-1',
      seq: 1,
      phase: 'Receiving objects',
      percent: 45,
      message: 'Receiving from https://user:supersecret@example.com/repo.git',
    });
    expect(state.active).toBe(true);
    expect(state.percent).toBe(45);
    expect(state.authWaiting).toBe(false);
    expect(state.message).not.toContain('supersecret');

    state = applySyncStreamFrame(state, {
      kind: 'authWaiting',
      operationId: 'op-fetch-1',
      seq: 2,
      promptHint: '等待 SSH 密钥密码确认',
    });
    expect(state.authWaiting).toBe(true);
    expect(state.phase).toBe('AuthWaiting');
    expect(state.authPromptHint).toContain('等待 SSH 密钥密码确认');

    // 2. 挂载真实 Sync.svelte 验证进度/AuthWaiting/取消与失败恢复
    const syncStateSignal = fromStore(
      writable<SyncProgressState | null>({
        active: true,
        operationId: 'op-fetch-99',
        repoId: 'repo-11c3',
        kind: 'fetch',
        phase: 'Receiving objects',
        percent: 68,
        message: 'Receiving 68/100 objects',
        authWaiting: false,
        authPromptHint: null,
        cancelling: false,
        lastError: null,
      }),
    );
    const cancelSpy = vi.fn();
    const fetchDeferred = createDeferred<void>();
    const onFetchSpy = vi.fn(() => fetchDeferred.promise);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSync = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        syncState?: SyncProgressState | null;
        onFetch?: (payload: SyncFetchTriggerPayload) => Promise<void>;
        onCancel?: (operationId: string | null) => void;
      }>('src/components/toolbar/Sync.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientSync, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: makeRepoSnapshot(),
          refs: makeRefsSnapshot(),
          get syncState() {
            return syncStateSignal.current;
          },
          onFetch: onFetchSpy,
          onCancel: cancelSpy,
        },
      });
      flushSync();

      // 进行中：展示阶段、百分比、进度文本与取消按钮，禁用 Fetch/Pull
      expect(host.findByTestId(root, 'sync-progress-region')).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-progress-phase')!),
      ).toContain('Receiving objects');
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-progress-percent')!).trim(),
      ).toBe('68%');
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-progress-message')!),
      ).toContain('Receiving 68/100 objects');
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'sync-pull-btn')!.disabled).toBe(true);

      // 切换至 AuthWaiting 阶段（即使仅通过 phase='AuthWaiting' 触发也能识别）
      syncStateSignal.current = {
        active: true,
        operationId: 'op-fetch-99',
        repoId: 'repo-11c3',
        kind: 'fetch',
        phase: 'AuthWaiting',
        percent: null,
        message: null,
        authWaiting: true,
        authPromptHint: '请在系统凭据弹窗完成身份验证',
        cancelling: false,
        lastError: null,
      };
      flushSync();

      const authBadge = host.findByTestId(root, 'sync-auth-waiting');
      expect(authBadge).not.toBeNull();
      expect(host.getTextContent(authBadge!)).toContain('等待系统认证');
      expect(host.getTextContent(authBadge!)).toContain('请在系统凭据弹窗完成身份验证');

      // 点击取消按钮应透传 operationId
      const cancelBtn = host.findByTestId(root, 'sync-cancel-btn');
      expect(cancelBtn).not.toBeNull();
      expect(cancelBtn!.disabled).toBe(false);
      host.dispatchEvent(cancelBtn!, 'click');
      await flushMicrotasks(4);
      flushSync();
      expect(cancelSpy).toHaveBeenCalledTimes(1);
      expect(cancelSpy).toHaveBeenCalledWith('op-fetch-99');

      // 切回空闲后触发 Fetch 并模拟失败：展示脱敏中文错误并恢复按钮可操作
      syncStateSignal.current = createIdleSyncProgressState();
      flushSync();
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(false);

      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(true);

      fetchDeferred.reject({
        code: 'AuthFailed',
        message: 'Authentication failed for https://alice:secret123@git.example.com/repo.git',
        retryable: true,
        details: null,
      } satisfies CommandError);
      await flushMicrotasks(8);
      flushSync();

      const errBanner = host.findByTestId(root, 'sync-error-banner');
      expect(errBanner).not.toBeNull();
      const errText = host.getTextContent(errBanner!);
      expect(errText).toContain('远端认证失败');
      expect(errText).not.toContain('secret123');
      // 失败后按钮必须恢复可操作状态
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'sync-pull-btn')!.disabled).toBe(false);

      // 关闭错误提示
      host.dispatchEvent(host.findByTestId(root, 'sync-error-dismiss')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'sync-error-banner')).toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('Sync.svelte 与 actionsStore 能力状态严格同步（无处理器/忙碌/无上游时禁用，注册后随上下文联动）', async () => {
    const customActions = createActionsStore({
      deliveredWaves: ['11C.3'],
    });
    const busySignal = fromStore(writable<boolean>(false));
    const upstreamSignal = fromStore(writable<SyncUpstreamStatus>('configured'));

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSync = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        upstreamStatus?: SyncUpstreamStatus;
        actions?: ActionsStore;
        isBusy?: boolean;
      }>('src/components/toolbar/Sync.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientSync, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: makeRepoSnapshot(),
          refs: makeRefsSnapshot(),
          get upstreamStatus() {
            return upstreamSignal.current;
          },
          actions: customActions,
          get isBusy() {
            return busySignal.current;
          },
        },
      });
      flushSync();

      // 未注册 handler 时 actionsStore.canExecute 为 false，按钮均禁用
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'sync-pull-btn')!.disabled).toBe(true);

      // 注册 handler 后刷新上下文，Fetch 与 Pull 同步启用
      const unregFetch = customActions.registerHandler('remote.fetch', () => {});
      const unregPull = customActions.registerHandler('remote.pull', () => {});
      busySignal.current = true;
      flushSync();
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'sync-pull-btn')!.disabled).toBe(true);

      busySignal.current = false;
      flushSync();
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'sync-pull-btn')!.disabled).toBe(false);

      // 切换为无上游后仅 Pull 禁用，Fetch 仍可用
      upstreamSignal.current = 'none';
      flushSync();
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'sync-pull-btn')!.disabled).toBe(true);

      unregFetch();
      unregPull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('C-R1-P1-01 回归：本地 work 跟踪异名上游 upstream/main 时，普通 Pull 必须传 remoteName=null 与 branchName=null', async () => {
    // 1. 纯载荷构造：默认不拼远端与分支短名，显式指定时才透传
    expect(
      buildPullTriggerPayload({
        repoId: 'repo-11c3',
        strategy: 'merge',
        expectedStateVersion: 12,
      }),
    ).toEqual({
      repoId: 'repo-11c3',
      remoteName: null,
      branchName: null,
      strategy: 'merge',
      authMode: 'foregroundInteractive',
      expectedStateVersion: 12,
    });
    expect(
      buildPullTriggerPayload({
        repoId: 'repo-11c3',
        remoteName: 'upstream',
        branchName: 'main',
        strategy: 'rebase',
        expectedStateVersion: 12,
      }),
    ).toEqual({
      repoId: 'repo-11c3',
      remoteName: 'upstream',
      branchName: 'main',
      strategy: 'rebase',
      authMode: 'foregroundInteractive',
      expectedStateVersion: 12,
    });

    // 2. 挂载真实 Sync.svelte：本地 work 跟踪 refs/remotes/upstream/main
    const workOid = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
    const workSnap = makeRepoSnapshot({
      stateVersion: 12,
      headBranch: 'work',
      headOid: workOid,
    });
    const workRefs = makeRefsSnapshot({
      stateVersion: 12,
      headRef: 'refs/heads/work',
      headOid: workOid,
      localBranches: [
        makeBranchEntry({
          shortName: 'work',
          fullName: 'refs/heads/work',
          targetOid: workOid,
          isHead: true,
          upstreamFullName: 'refs/remotes/upstream/main',
          remoteName: 'upstream',
          aheadBehind: { ahead: 1, behind: 2, diverged: true },
        }),
      ],
    });
    const pulledPayloads: SyncPullTriggerPayload[] = [];

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSync = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        onPull?: (payload: SyncPullTriggerPayload) => void | Promise<void>;
      }>('src/components/toolbar/Sync.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientSync, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: workSnap,
          refs: workRefs,
          onPull: (payload) => {
            pulledPayloads.push(payload);
          },
        },
      });
      flushSync();

      expect(
        host.getTextContent(host.findByTestId(root, 'sync-current-branch')!).trim(),
      ).toBe('work');
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-upstream-name')!).trim(),
      ).toBe('upstream/main');

      const pullBtn = host.findByTestId(root, 'sync-pull-btn')!;
      expect(pullBtn.disabled).toBe(false);
      host.dispatchEvent(pullBtn, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(pulledPayloads).toHaveLength(1);
      expect(pulledPayloads[0]).toEqual({
        repoId: 'repo-11c3',
        remoteName: null,
        branchName: null,
        strategy: 'merge',
        authMode: 'foregroundInteractive',
        expectedStateVersion: 12,
      });

      // 切换为 Rebase 后再次执行普通 Pull，仍严禁拼接 local branch 短名 work
      host.dispatchEvent(host.findByTestId(root, 'sync-pull-strategy-toggle')!, 'click');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'sync-pull-strategy-rebase')!, 'click');
      flushSync();
      host.dispatchEvent(pullBtn, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(pulledPayloads).toHaveLength(2);
      expect(pulledPayloads[1]).toEqual({
        repoId: 'repo-11c3',
        remoteName: null,
        branchName: null,
        strategy: 'rebase',
        authMode: 'foregroundInteractive',
        expectedStateVersion: 12,
      });
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('C-R1-P1-13 与 P2-02 回归：旧版本/错 HEAD 的 refs 必须判定 unknown，且取消返回 false 时立即恢复取消按钮可重试', async () => {
    const oidA = '1111111111111111111111111111111111111111';
    const oidB = '2222222222222222222222222222222222222222';
    const snapV4 = makeRepoSnapshot({
      stateVersion: 4,
      headBranch: 'main',
      headOid: oidA,
    });

    // 版本 4 快照配版本 3 旧 refs（旧分支带有 isHead: true）
    const staleVersionRefs = makeRefsSnapshot({
      stateVersion: 3,
      headRef: 'refs/heads/old-branch',
      headOid: oidB,
      localBranches: [
        makeBranchEntry({
          shortName: 'old-branch',
          fullName: 'refs/heads/old-branch',
          targetOid: oidB,
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/old-branch',
          remoteName: 'origin',
        }),
      ],
    });
    const staleVersionTracking = deriveSyncBranchTrackingInfo(
      snapV4,
      staleVersionRefs,
    );
    expect(staleVersionTracking.upstreamStatus).toBe('unknown');
    expect(staleVersionTracking.remoteName).toBeNull();
    expect(staleVersionTracking.ahead).toBe(0);
    expect(staleVersionTracking.behind).toBe(0);

    // 同版本但 headRef 不匹配 / headOid 不匹配 / targetOid 不匹配均必须判定 unknown
    const wrongHeadRefRefs = makeRefsSnapshot({
      stateVersion: 4,
      headRef: 'refs/heads/other',
      headOid: oidA,
      localBranches: [
        makeBranchEntry({
          shortName: 'other',
          fullName: 'refs/heads/other',
          targetOid: oidA,
          isHead: true,
          upstreamFullName: null,
          remoteName: null,
        }),
      ],
    });
    expect(deriveSyncBranchTrackingInfo(snapV4, wrongHeadRefRefs).upstreamStatus).toBe(
      'unknown',
    );

    const wrongOidRefs = makeRefsSnapshot({
      stateVersion: 4,
      headRef: 'refs/heads/main',
      headOid: oidB,
      localBranches: [
        makeBranchEntry({
          shortName: 'main',
          fullName: 'refs/heads/main',
          targetOid: oidB,
          isHead: true,
          upstreamFullName: null,
          remoteName: null,
        }),
      ],
    });
    expect(deriveSyncBranchTrackingInfo(snapV4, wrongOidRefs).upstreamStatus).toBe(
      'unknown',
    );

    const wrongTargetOidRefs = makeRefsSnapshot({
      stateVersion: 4,
      headRef: 'refs/heads/main',
      headOid: null,
      localBranches: [
        makeBranchEntry({
          shortName: 'main',
          fullName: 'refs/heads/main',
          targetOid: oidB,
          isHead: true,
          upstreamFullName: null,
          remoteName: null,
        }),
      ],
    });
    expect(
      deriveSyncBranchTrackingInfo(snapV4, wrongTargetOidRefs).upstreamStatus,
    ).toBe('unknown');

    // 挂载 Sync.svelte：同时验证旧 refs 阻断 Pull 与取消回调返回 false 后允许同一次操作重试取消
    let cancelAttempt = 0;
    const cancelSpy = vi.fn(async (_opId: string | null): Promise<boolean> => {
      cancelAttempt += 1;
      if (cancelAttempt === 1) {
        return false;
      }
      return true;
    });
    const syncStateSignal = fromStore(
      writable<SyncProgressState | null>(null),
    );

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientSync = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        syncState?: SyncProgressState | null;
        onCancel?: (operationId: string | null) => Promise<boolean>;
      }>('src/components/toolbar/Sync.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientSync, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: snapV4,
          refs: staleVersionRefs,
          get syncState() {
            return syncStateSignal.current;
          },
          onCancel: cancelSpy,
        },
      });
      flushSync();

      // 旧 refs 下必须判定 unknown，禁用 Pull 且展示「上游待确认」
      expect(
        host.findByTestId(root, 'toolbar-sync-root')!.getAttribute('data-upstream-status'),
      ).toBe('unknown');
      expect(host.findByTestId(root, 'sync-pull-btn')!.disabled).toBe(true);
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-upstream-name')!).trim(),
      ).toBe('上游待确认');

      // P2-02：活动同步期间点击取消，主壳返回 false 时必须立刻恢复取消按钮允许再次点击
      syncStateSignal.current = {
        active: true,
        operationId: 'op-sync-cancel-retry',
        repoId: 'repo-11c3',
        kind: 'fetch',
        phase: 'Fetching',
        percent: 30,
        message: 'Fetching...',
        authWaiting: false,
        authPromptHint: null,
        cancelling: false,
        lastError: null,
      };
      flushSync();

      const cancelBtn = host.findByTestId(root, 'sync-cancel-btn')!;
      expect(cancelBtn.disabled).toBe(false);

      host.dispatchEvent(cancelBtn, 'click');
      await flushMicrotasks(6);
      flushSync();

      expect(cancelSpy).toHaveBeenCalledTimes(1);
      expect(cancelSpy).toHaveBeenLastCalledWith('op-sync-cancel-retry');
      // 取消返回 false 后按钮立即恢复可点击状态，文案回到「取消」
      expect(cancelBtn.disabled).toBe(false);
      expect(host.getTextContent(cancelBtn).trim()).toBe('取消');

      // 同一次操作中再次点击取消（第二次返回 true），成功进入取消中态
      host.dispatchEvent(cancelBtn, 'click');
      await flushMicrotasks(6);
      flushSync();

      expect(cancelSpy).toHaveBeenCalledTimes(2);
      expect(cancelBtn.disabled).toBe(true);
      expect(host.getTextContent(cancelBtn).trim()).toBe('取消中…');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

// ============================================================================
// 2. Branch.svelte：本地分支下拉切换、New Branch 对话框、校验、Escape/Enter 与焦点管理
// ============================================================================

describe('11C.3 Branch.svelte — 分支下拉切换、建分支校验、快捷键与焦点管理（b02 / b07）', () => {
  it('客户端分支名与起点校验规则与后端严格一致（覆盖空名、空白、- 开头、..、控制字符、尾随 . / / / .lock 与重名）', () => {
    const existing = ['main', 'feature/ui'];

    const invalidCases: Array<{ name: string; expectedCode: string }> = [
      { name: '', expectedCode: 'empty' },
      { name: '   ', expectedCode: 'empty' },
      { name: 'feat bad', expectedCode: 'whitespace' },
      { name: 'feat\tbad', expectedCode: 'control_char' },
      { name: 'feat\nbad', expectedCode: 'control_char' },
      { name: 'feat\x00bad', expectedCode: 'control_char' },
      { name: '-force', expectedCode: 'leading_dash' },
      { name: 'a..b', expectedCode: 'double_dot' },
      { name: 'feat.', expectedCode: 'trailing_dot' },
      { name: 'feat/', expectedCode: 'slash_boundary' },
      { name: '/feat', expectedCode: 'slash_boundary' },
      { name: 'feat.lock', expectedCode: 'lock_suffix' },
      { name: 'group/sub.lock', expectedCode: 'lock_suffix' },
      { name: 'a//b', expectedCode: 'double_slash' },
      { name: 'a/.hidden', expectedCode: 'invalid_segment' },
      { name: 'a@{0}', expectedCode: 'reflog_syntax' },
      { name: 'a:b', expectedCode: 'colon' },
      { name: 'refs/heads/new', expectedCode: 'refs_prefix' },
      { name: 'HEAD', expectedCode: 'reserved_name' },
      { name: '@', expectedCode: 'reserved_name' },
      { name: 'feat~1', expectedCode: 'forbidden_char' },
      { name: 'feat^2', expectedCode: 'forbidden_char' },
      { name: 'main', expectedCode: 'already_exists' },
    ];

    for (const tc of invalidCases) {
      const res = validateBranchName(tc.name, existing);
      expect(res.valid, `Expected "${tc.name}" to be invalid`).toBe(false);
      expect(res.code).toBe(tc.expectedCode);
      expect(res.error).not.toBeNull();
    }

    for (const okName of ['feat/toolbar-sync', 'hotfix/11c.3', 'release_v2']) {
      const res = validateBranchName(okName, existing);
      expect(res.valid, `Expected "${okName}" to be valid`).toBe(true);
      expect(res.error).toBeNull();
    }

    // 可选起点校验
    expect(validateBranchStartPoint(null)).toEqual({
      valid: true,
      normalized: null,
      error: null,
    });
    expect(validateBranchStartPoint('   ')).toEqual({
      valid: true,
      normalized: null,
      error: null,
    });
    expect(validateBranchStartPoint('release/v1')).toEqual({
      valid: true,
      normalized: 'release/v1',
      error: null,
    });
    expect(validateBranchStartPoint('--track').valid).toBe(false);
    expect(validateBranchStartPoint('bad ref').valid).toBe(false);
  });

  it('工具栏分支下拉展示 HEAD / ahead-behind / 脏态，支持切换本地分支，并完成 New Branch 对话框完整流程与焦点恢复', async () => {
    const checkoutPayloads: BranchCheckoutTriggerPayload[] = [];
    const createPayloads: BranchCreateTriggerPayload[] = [];

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientBranch = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        onCheckoutBranch?: (
          payload: BranchCheckoutTriggerPayload,
        ) => void | Promise<void>;
        onCreateBranch?: (
          payload: BranchCreateTriggerPayload,
        ) => void | Promise<void>;
      }>('src/components/toolbar/Branch.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientBranch, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: makeRepoSnapshot(),
          refs: makeRefsSnapshot({ dirty: true }),
          onCheckoutBranch: (payload) => {
            checkoutPayloads.push(payload);
          },
          onCreateBranch: (payload) => {
            createPayloads.push(payload);
          },
        },
      });
      flushSync();

      // 工具栏展示当前分支与脏状态标记
      const triggerBtn = host.findByTestId(root, 'toolbar-branch-trigger');
      expect(triggerBtn).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'toolbar-branch-current-label')!).trim(),
      ).toBe('main');
      expect(
        host.findByTestId(root, 'toolbar-branch-dirty-indicator'),
      ).not.toBeNull();

      // 展开本地分支下拉列表
      host.dispatchEvent(triggerBtn!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'toolbar-branch-dropdown')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-branch-head-marker')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-branch-item-dirty')).not.toBeNull();

      // 当前 HEAD 分支项禁用，不可重复检出
      const headItem = host.findByTestId(root, 'toolbar-branch-item-main');
      expect(headItem).not.toBeNull();
      expect(headItem!.disabled).toBe(true);

      // 点击其他本地分支触发 Checkout 回调
      const featureItem = host.findByTestId(root, 'toolbar-branch-item-feature/ui');
      expect(featureItem).not.toBeNull();
      expect(featureItem!.disabled).toBe(false);
      host.dispatchEvent(featureItem!, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(checkoutPayloads).toEqual([
        {
          repoId: 'repo-11c3',
          targetRef: 'feature/ui',
          fullRefName: 'refs/heads/feature/ui',
          intent: 'Checkout',
          expectedStateVersion: 7,
        },
      ]);
      expect(host.findByTestId(root, 'toolbar-branch-dropdown')).toBeNull();

      // 再次打开下拉并点击「New Branch…」打开对话框
      host.dispatchEvent(triggerBtn!, 'click');
      flushSync();
      const newEntryBtn = host.findByTestId(root, 'toolbar-branch-new-entry');
      expect(newEntryBtn).not.toBeNull();
      host.dispatchEvent(newEntryBtn!, 'click');
      flushSync();

      const dialog = host.findByTestId(root, 'new-branch-dialog');
      const nameInput = host.findByTestId(root, 'new-branch-name-input');
      const checkoutCheckbox = host.findByTestId(
        root,
        'new-branch-checkout-checkbox',
      );
      const startPointSelect = host.findByTestId(
        root,
        'new-branch-start-point-select',
      );
      const submitBtn = host.findByTestId(root, 'new-branch-submit-btn');

      expect(dialog).not.toBeNull();
      expect(nameInput).not.toBeNull();
      expect(startPointSelect).not.toBeNull();
      expect(startPointSelect!.value).toBe('');
      // 打开对话框自动聚焦分支名称输入框
      expect(document.activeElement).toBe(nameInput);
      // 默认勾选 checkoutAfterCreate === true
      expect(checkoutCheckbox!.checked).toBe(true);

      // 输入非法分支名 -> 展示中文错误提示并禁用提交
      nameInput!.value = '-bad..name.lock';
      host.dispatchEvent(nameInput!, 'input');
      flushSync();
      expect(host.findByTestId(root, 'new-branch-name-error')).not.toBeNull();
      expect(submitBtn!.disabled).toBe(true);

      // 按 Escape 取消对话框并恢复焦点到分支触发按钮
      host.dispatchEvent(nameInput!, 'keydown', { key: 'Escape' });
      flushSync();
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      expect(createPayloads).toHaveLength(0);
      expect(document.activeElement).toBe(triggerBtn);

      // 重新打开对话框：默认留空起点 (startPoint: null) + 默认 checkoutAfterCreate: true + Enter 提交
      host.dispatchEvent(triggerBtn!, 'click');
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'toolbar-branch-new-entry')!,
        'click',
      );
      flushSync();

      const nameInputDefault = host.findByTestId(root, 'new-branch-name-input')!;
      nameInputDefault.value = 'feat/default-head';
      host.dispatchEvent(nameInputDefault, 'input');
      flushSync();
      host.dispatchEvent(nameInputDefault, 'keydown', { key: 'Enter' });
      await flushMicrotasks(4);
      flushSync();

      expect(createPayloads).toEqual([
        {
          repoId: 'repo-11c3',
          name: 'feat/default-head',
          startPoint: null,
          checkoutAfterCreate: true,
          expectedStateVersion: 7,
        },
      ]);
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      expect(document.activeElement).toBe(triggerBtn);

      // 再次打开对话框：验证自定义起点 + checkoutAfterCreate=false + Enter 提交
      host.dispatchEvent(triggerBtn!, 'click');
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'toolbar-branch-new-entry')!,
        'click',
      );
      flushSync();

      const nameInput2 = host.findByTestId(root, 'new-branch-name-input')!;
      const startSelect2 = host.findByTestId(
        root,
        'new-branch-start-point-select',
      )!;
      const checkbox2 = host.findByTestId(
        root,
        'new-branch-checkout-checkbox',
      )!;

      nameInput2.value = 'feat/new-toolbar';
      host.dispatchEvent(nameInput2, 'input');
      flushSync();

      startSelect2.value = '__custom__';
      host.dispatchEvent(startSelect2, 'change');
      flushSync();

      const customStartInput = host.findByTestId(
        root,
        'new-branch-start-point-custom-input',
      );
      expect(customStartInput).not.toBeNull();
      customStartInput!.value = 'v1.0.0';
      host.dispatchEvent(customStartInput!, 'input');
      flushSync();

      checkbox2.checked = false;
      host.dispatchEvent(checkbox2, 'change');
      flushSync();

      // 按 Enter 确认提交
      host.dispatchEvent(nameInput2, 'keydown', { key: 'Enter' });
      await flushMicrotasks(4);
      flushSync();

      expect(createPayloads).toEqual([
        {
          repoId: 'repo-11c3',
          name: 'feat/default-head',
          startPoint: null,
          checkoutAfterCreate: true,
          expectedStateVersion: 7,
        },
        {
          repoId: 'repo-11c3',
          name: 'feat/new-toolbar',
          startPoint: 'v1.0.0',
          checkoutAfterCreate: false,
          expectedStateVersion: 7,
        },
      ]);
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      expect(document.activeElement).toBe(triggerBtn);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('Branch.svelte 支持受控打开并恢复外部触发元素焦点，且与 actionsStore 能力状态同步', async () => {
    const customActions = createActionsStore({
      deliveredWaves: ['11C.1'],
    });
    const dialogOpenSignal = fromStore(writable<boolean>(false));

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientBranch = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        actions?: ActionsStore;
        createDialogOpen?: boolean;
        onCreateDialogOpenChange?: (open: boolean) => void;
      }>('src/components/toolbar/Branch.svelte', host.renderer);

      const root = host.createHostRoot();
      const externalButton = host.renderer.createElement('button');
      root.children.push(externalButton);
      externalButton.parent = root;
      host.setActiveElement(externalButton);

      mounted = mount(ClientBranch, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: makeRepoSnapshot(),
          refs: makeRefsSnapshot(),
          actions: customActions,
          get createDialogOpen() {
            return dialogOpenSignal.current;
          },
          onCreateDialogOpenChange: (next) => {
            dialogOpenSignal.current = next;
          },
        },
      });
      flushSync();

      // 未注册 handler 时，下拉中的 New Branch… 与非 HEAD 分支均禁用
      host.dispatchEvent(
        host.findByTestId(root, 'toolbar-branch-trigger')!,
        'click',
      );
      flushSync();
      expect(
        host.findByTestId(root, 'toolbar-branch-new-entry')!.disabled,
      ).toBe(true);
      expect(
        host.findByTestId(root, 'toolbar-branch-item-feature/ui')!.disabled,
      ).toBe(true);

      // 外部受控打开对话框 -> 自动聚焦输入框；Escape 关闭 -> 焦点精准恢复回外部按钮（绝不被触发按钮覆盖）
      host.setActiveElement(externalButton);
      dialogOpenSignal.current = true;
      flushSync();

      const input = host.findByTestId(root, 'new-branch-name-input');
      expect(input).not.toBeNull();
      expect(document.activeElement).toBe(input);

      host.dispatchEvent(input!, 'keydown', { key: 'Escape' });
      flushSync();
      expect(dialogOpenSignal.current).toBe(false);
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      expect(document.activeElement).toBe(externalButton);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('C-R1-P1-02 回归：起点下拉使用完整引用 refs/heads/...，合法分支名 __custom__ 与哨兵零碰撞且杜绝同名标签歧义', async () => {
    const mainOid = '1111111111111111111111111111111111111111';
    const customBranchOid = '2222222222222222222222222222222222222222';
    const releaseBranchOid = '3333333333333333333333333333333333333333';
    const releaseTagOid = '4444444444444444444444444444444444444444';

    const snap = makeRepoSnapshot({
      stateVersion: 9,
      headBranch: 'main',
      headOid: mainOid,
    });
    const refs = makeRefsSnapshot({
      stateVersion: 9,
      headRef: 'refs/heads/main',
      headOid: mainOid,
      localBranches: [
        makeBranchEntry({
          shortName: 'main',
          fullName: 'refs/heads/main',
          targetOid: mainOid,
          isHead: true,
        }),
        makeBranchEntry({
          shortName: '__custom__',
          fullName: 'refs/heads/__custom__',
          targetOid: customBranchOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        }),
        makeBranchEntry({
          shortName: 'release',
          fullName: 'refs/heads/release',
          targetOid: releaseBranchOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        }),
      ],
      tags: [
        {
          fullName: 'refs/tags/release',
          shortName: 'release',
          kind: 'Tag',
          targetOid: releaseTagOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
    });

    // 1. 纯逻辑校验 resolveInitialStartPointDraft：完整引用优先、短名映射完整引用、标签不被同名本地分支劫持
    const dropdownItems = buildBranchDropdownItems(snap, refs);
    expect(resolveInitialStartPointDraft('refs/heads/__custom__', dropdownItems)).toEqual({
      startPointSelect: 'refs/heads/__custom__',
      customStartPoint: '',
    });
    expect(resolveInitialStartPointDraft('__custom__', dropdownItems)).toEqual({
      startPointSelect: 'refs/heads/__custom__',
      customStartPoint: '',
    });
    expect(resolveInitialStartPointDraft('release', dropdownItems)).toEqual({
      startPointSelect: 'refs/heads/release',
      customStartPoint: '',
    });
    expect(resolveInitialStartPointDraft('refs/tags/release', dropdownItems)).toEqual({
      startPointSelect: CUSTOM_START_POINT_SENTINEL,
      customStartPoint: 'refs/tags/release',
    });

    // 2. 挂载真实 Branch.svelte 验证下拉选项值、__custom__ 分支选择、同名标签去歧义与预填起点
    const createPayloads: BranchCreateTriggerPayload[] = [];
    const dialogOpenSignal = fromStore(writable<boolean>(false));
    const defaultStartSignal = fromStore(writable<string | null>(null));

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientBranch = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        createDialogOpen?: boolean;
        defaultStartPoint?: string | null;
        onCreateBranch?: (
          payload: BranchCreateTriggerPayload,
        ) => void | Promise<void>;
        onCreateDialogOpenChange?: (open: boolean) => void;
      }>('src/components/toolbar/Branch.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientBranch, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: snap,
          refs,
          get createDialogOpen() {
            return dialogOpenSignal.current;
          },
          get defaultStartPoint() {
            return defaultStartSignal.current;
          },
          onCreateBranch: (payload) => {
            createPayloads.push(payload);
          },
          onCreateDialogOpenChange: (open) => {
            dialogOpenSignal.current = open;
          },
        },
      });
      flushSync();

      // 打开对话框并检查全部 <option> 值：本地分支一律为 refs/heads/...，与哨兵 __custom__ 严格分离
      dialogOpenSignal.current = true;
      flushSync();

      const startSelect = host.findByTestId(root, 'new-branch-start-point-select')!;
      const optionValues = startSelect
        .querySelectorAll('option')
        .map((opt) => opt.getAttribute('value') ?? opt.value);
      expect(optionValues).toHaveLength(5);
      expect(optionValues[0]).toBe('');
      expect(optionValues[1]).toBe('refs/heads/main');
      expect(optionValues[optionValues.length - 1]).toBe(
        CUSTOM_START_POINT_SENTINEL,
      );
      expect(optionValues).toContain('refs/heads/__custom__');
      expect(optionValues).toContain('refs/heads/release');
      expect(optionValues).not.toContain('main');
      expect(optionValues).not.toContain('release');
      expect(new Set(optionValues).size).toBe(5);

      // 选择合法本地分支 __custom__（value='refs/heads/__custom__'）：绝不弹出自定义输入框，提交完整引用
      const nameInput = host.findByTestId(root, 'new-branch-name-input')!;
      nameInput.value = 'feat/from-custom-branch';
      host.dispatchEvent(nameInput, 'input');
      startSelect.value = 'refs/heads/__custom__';
      host.dispatchEvent(startSelect, 'change');
      flushSync();

      expect(
        host.findByTestId(root, 'new-branch-start-point-custom-input'),
      ).toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(createPayloads).toHaveLength(1);
      expect(createPayloads[0]?.startPoint).toBe('refs/heads/__custom__');

      // 同名分支与标签并存时：选择本地分支 release 提交完整引用 refs/heads/release
      defaultStartSignal.current = 'release';
      dialogOpenSignal.current = true;
      flushSync();

      const startSelect2 = host.findByTestId(root, 'new-branch-start-point-select')!;
      expect(startSelect2.value).toBe('refs/heads/release');
      expect(
        host.findByTestId(root, 'new-branch-start-point-custom-input'),
      ).toBeNull();
      const nameInput2 = host.findByTestId(root, 'new-branch-name-input')!;
      nameInput2.value = 'feat/from-release-branch';
      host.dispatchEvent(nameInput2, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(createPayloads).toHaveLength(2);
      expect(createPayloads[1]?.startPoint).toBe('refs/heads/release');

      // 预填短名 '__custom__' 自动映射到 refs/heads/__custom__（绝不落入自定义输入框）
      defaultStartSignal.current = '__custom__';
      dialogOpenSignal.current = true;
      flushSync();
      expect(
        host.findByTestId(root, 'new-branch-start-point-select')!.value,
      ).toBe('refs/heads/__custom__');
      expect(
        host.findByTestId(root, 'new-branch-start-point-custom-input'),
      ).toBeNull();
      dialogOpenSignal.current = false;
      flushSync();

      // 预填标签完整引用 'refs/tags/release' 必须落入自定义起点并原样提交（不被本地分支 release 劫持）
      defaultStartSignal.current = 'refs/tags/release';
      dialogOpenSignal.current = true;
      flushSync();
      expect(
        host.findByTestId(root, 'new-branch-start-point-select')!.value,
      ).toBe(CUSTOM_START_POINT_SENTINEL);
      const customTagInput = host.findByTestId(
        root,
        'new-branch-start-point-custom-input',
      )!;
      expect(customTagInput.value).toBe('refs/tags/release');
      const nameInput3 = host.findByTestId(root, 'new-branch-name-input')!;
      nameInput3.value = 'feat/from-release-tag';
      host.dispatchEvent(nameInput3, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-submit-btn')!, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(createPayloads).toHaveLength(3);
      expect(createPayloads[2]?.startPoint).toBe('refs/tags/release');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

// ============================================================================
// 3. Push.svelte：ahead 徽标、三态上游守卫（R2-P1-01）、非快进拒推（零强推）、进度/AuthWaiting/取消与恢复
// ============================================================================

describe('11C.3 Push.svelte — 三态上游 Publish 守卫、非快进拒推零强推、认证提示与恢复（b05 / b06）', () => {
  it('R2-P1-01 守卫：上游状态未知（unknown）绝不自动升级为 Publish；仅明确无上游（none）且正常分支才显示 Publish 并在点击后触发 publish/setUpstream', async () => {
    const snap = makeRepoSnapshot({ headBranch: 'feature/topic' });

    // 1. 纯逻辑验证三态推导与载荷构造
    const unknownInfo = derivePushUpstreamInfo(snap, null);
    expect(unknownInfo.upstreamStatus).toBe('unknown');
    expect(unknownInfo.isPublishMode).toBe(false);
    expect(
      buildPushTriggerPayload({ snapshot: snap, upstreamInfo: unknownInfo }),
    ).toEqual({
      repoId: 'repo-11c3',
      remoteName: null,
      branchName: null,
      setUpstream: false,
      publish: false,
      authMode: 'foregroundInteractive',
      expectedStateVersion: 7,
    });

    // 跨仓 refs 不匹配时同样判定 unknown，绝不误判无上游
    const mismatchedRefs = makeRefsSnapshot({ repoId: 'other-repo' });
    expect(derivePushUpstreamInfo(snap, mismatchedRefs).upstreamStatus).toBe(
      'unknown',
    );
    expect(derivePushUpstreamInfo(snap, mismatchedRefs).isPublishMode).toBe(
      false,
    );

    // Detached HEAD 即使显式 none 也绝不进入 Publish 模式
    const detachedSnap = makeRepoSnapshot({
      headKind: 'Detached',
      headBranch: null,
    });
    expect(
      derivePushUpstreamInfo(detachedSnap, null, 'none').isPublishMode,
    ).toBe(false);

    // 2. 挂载真实 Push.svelte 切换三态：unknown -> configured -> none
    const refsSignal = fromStore(writable<RefTreeSnapshot | null>(null));
    const pushPayloads: PushTriggerPayload[] = [];

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientPush = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        onPush?: (payload: PushTriggerPayload) => void | Promise<void>;
      }>('src/components/toolbar/Push.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientPush, {
        target: root,
        renderer: host.renderer,
        props: {
          snapshot: snap,
          get refs() {
            return refsSignal.current;
          },
          onPush: (payload) => {
            pushPayloads.push(payload);
          },
        },
      });
      flushSync();

      // 状态 A：refs 尚未加载（upstreamStatus === 'unknown'）
      const pushBtn = host.findByTestId(root, 'toolbar-push-btn')!;
      expect(pushBtn.getAttribute('data-upstream-status')).toBe('unknown');
      expect(pushBtn.getAttribute('data-push-mode')).toBe('push');
      expect(
        host.getTextContent(host.findByTestId(root, 'push-btn-label')!).trim(),
      ).toBe('Push');

      host.dispatchEvent(pushBtn, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(pushPayloads).toHaveLength(1);
      expect(pushPayloads[0]?.publish).toBe(false);
      expect(pushPayloads[0]?.setUpstream).toBe(false);

      // 状态 B：已明确配置上游（upstreamStatus === 'configured'），展示 ahead 徽标
      refsSignal.current = makeRefsSnapshot({
        headRef: 'refs/heads/feature/topic',
        localBranches: [
          makeBranchEntry({
            shortName: 'feature/topic',
            isHead: true,
            upstreamFullName: 'refs/remotes/origin/feature/topic',
            aheadBehind: { ahead: 4, behind: 0, diverged: false },
          }),
        ],
      });
      flushSync();

      expect(pushBtn.getAttribute('data-upstream-status')).toBe('configured');
      expect(pushBtn.getAttribute('data-push-mode')).toBe('push');
      expect(
        host.getTextContent(host.findByTestId(root, 'push-ahead-badge')!).trim(),
      ).toBe('↑4');

      host.dispatchEvent(pushBtn, 'click');
      await flushMicrotasks(4);
      flushSync();
      expect(pushPayloads).toHaveLength(2);
      expect(pushPayloads[1]?.publish).toBe(false);
      expect(pushPayloads[1]?.setUpstream).toBe(false);

      // 状态 C：明确确认无上游（upstreamStatus === 'none'）：显示 Publish，未点击前绝不自动触发，仅用户显式点击后传 publish: true, setUpstream: true
      refsSignal.current = makeRefsSnapshot({
        headRef: 'refs/heads/feature/topic',
        localBranches: [
          makeBranchEntry({
            shortName: 'feature/topic',
            isHead: true,
            upstreamFullName: null,
            aheadBehind: null,
            remoteName: null,
          }),
        ],
      });
      flushSync();

      expect(pushBtn.getAttribute('data-upstream-status')).toBe('none');
      expect(pushBtn.getAttribute('data-push-mode')).toBe('publish');
      expect(
        host.getTextContent(host.findByTestId(root, 'push-btn-label')!).trim(),
      ).toBe('Publish');
      expect(pushPayloads).toHaveLength(2);

      host.dispatchEvent(pushBtn, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(pushPayloads).toHaveLength(3);
      expect(pushPayloads[2]).toEqual({
        repoId: 'repo-11c3',
        remoteName: null,
        branchName: 'feature/topic',
        setUpstream: true,
        publish: true,
        authMode: 'foregroundInteractive',
        expectedStateVersion: 7,
      });
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('非快进拒推展示明确中文指引且绝不提供强推选项；同时覆盖推送进度、AuthWaiting、取消、失败恢复与 actionsStore 能力同步', async () => {
    // 验证 Push 流帧归约
    let pushFrameState = createIdleSyncProgressState();
    pushFrameState = applyPushStreamFrame(pushFrameState, {
      kind: 'authWaiting',
      operationId: 'op-push-1',
      seq: 1,
      promptHint: '等待 GPG / 凭据确认',
    });
    expect(pushFrameState.authWaiting).toBe(true);
    expect(pushFrameState.kind).toBe('push');

    const pushStateSignal = fromStore(writable<SyncProgressState | null>(null));
    const pushBusySignal = fromStore(writable<boolean>(false));
    const pushSnapSignal = fromStore(writable<RepoSnapshot>(makeRepoSnapshot()));
    const onRequestPullSpy = vi.fn();
    const cancelSpy = vi.fn();
    let pushAttempt = 0;

    const customActions = createActionsStore({
      deliveredWaves: ['11C.3'],
    });
    const unregPush = customActions.registerHandler('remote.push', () => {});

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientPush = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        pushState?: SyncProgressState | null;
        actions?: ActionsStore;
        isBusy?: boolean;
        onPush?: (
          payload: PushTriggerPayload,
        ) => Promise<SyncOperationResponse>;
        onCancel?: (operationId: string | null) => void;
        onRequestPull?: () => void;
      }>('src/components/toolbar/Push.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientPush, {
        target: root,
        renderer: host.renderer,
        props: {
          get snapshot() {
            return pushSnapSignal.current;
          },
          refs: makeRefsSnapshot(),
          get pushState() {
            return pushStateSignal.current;
          },
          actions: customActions,
          get isBusy() {
            return pushBusySignal.current;
          },
          onPush: async () => {
            pushAttempt += 1;
            if (pushAttempt === 1) {
              return makeSyncResponse({
                rejectedNonFastForward: true,
                diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
              });
            }
            throw {
              code: 'HookFailed',
              message: 'pre-push hook rejected with Bearer tok_secret_xyz999',
              retryable: false,
              details: null,
            } satisfies CommandError;
          },
          onCancel: cancelSpy,
          onRequestPull: onRequestPullSpy,
        },
      });
      flushSync();

      // 1. 首次推送被远端非快进拒绝：展示明确中文提示与 Pull 引导，绝无任何强推按钮
      const pushBtn = host.findByTestId(root, 'toolbar-push-btn')!;
      expect(pushBtn.disabled).toBe(false);
      host.dispatchEvent(pushBtn, 'click');
      await flushMicrotasks(6);
      flushSync();

      const nffNotice = host.findByTestId(root, 'push-non-fast-forward-notice');
      expect(nffNotice).not.toBeNull();
      const nffText = host.getTextContent(nffNotice!);
      expect(nffText).toContain('非快进');
      expect(nffText).toContain('Pull');
      expect(nffText).not.toContain('强制推送');
      expect(nffText).not.toContain('--force');

      const pullFirstBtn = host.findByTestId(root, 'push-pull-first-btn');
      expect(pullFirstBtn).not.toBeNull();
      host.dispatchEvent(pullFirstBtn!, 'click');
      expect(onRequestPullSpy).toHaveBeenCalledTimes(1);

      // 2. 推送进行中展示阶段、百分比、AuthWaiting 与取消按钮
      pushStateSignal.current = {
        active: true,
        operationId: 'op-push-live',
        repoId: 'repo-11c3',
        kind: 'push',
        phase: 'Writing objects',
        percent: 75,
        message: 'Writing objects 75%',
        authWaiting: false,
        authPromptHint: null,
        cancelling: false,
        lastError: null,
      };
      flushSync();

      expect(pushBtn.disabled).toBe(true);
      expect(
        host.getTextContent(host.findByTestId(root, 'push-progress-percent')!).trim(),
      ).toBe('75%');

      // 仅通过 phase='AuthWaiting'（即使 authWaiting=false）也应触发等待系统认证提示
      pushStateSignal.current = {
        active: true,
        operationId: 'op-push-live',
        repoId: 'repo-11c3',
        kind: 'push',
        phase: 'AuthWaiting',
        percent: null,
        message: null,
        authWaiting: false,
        authPromptHint: '等待系统凭据助手授权推送',
        cancelling: false,
        lastError: null,
      };
      flushSync();

      expect(host.findByTestId(root, 'push-auth-waiting')).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'push-auth-waiting')!),
      ).toContain('等待系统认证');

      host.dispatchEvent(host.findByTestId(root, 'push-cancel-btn')!, 'click');
      await flushMicrotasks(4);
      flushSync();
      expect(cancelSpy).toHaveBeenCalledWith('op-push-live');

      // 3. 恢复空闲后再次点击 Push 触发失败：展示脱敏中文错误并恢复按钮可操作
      pushStateSignal.current = null;
      flushSync();
      expect(pushBtn.disabled).toBe(false);

      host.dispatchEvent(pushBtn, 'click');
      await flushMicrotasks(6);
      flushSync();

      const errBanner = host.findByTestId(root, 'push-error-banner');
      expect(errBanner).not.toBeNull();
      const errText = host.getTextContent(errBanner!);
      expect(errText).toContain('Git Hook 拒绝推送');
      expect(errText).not.toContain('tok_secret_xyz999');
      expect(pushBtn.disabled).toBe(false);

      // 4. Unborn HEAD 禁用推送；恢复后随 actionsStore 能力状态同步（忙碌与注销 handler 均禁用）
      pushSnapSignal.current = makeRepoSnapshot({
        headKind: 'Unborn',
        headOid: null,
      });
      flushSync();
      expect(pushBtn.disabled).toBe(true);

      pushSnapSignal.current = makeRepoSnapshot();
      flushSync();
      expect(pushBtn.disabled).toBe(false);

      unregPush();
      pushBusySignal.current = true;
      flushSync();
      expect(pushBtn.disabled).toBe(true);
      pushBusySignal.current = false;
      flushSync();
      expect(pushBtn.disabled).toBe(true);
    } finally {
      unregPush();
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('C-R1-P0-03 与 C-R1-P1-13 回归：普通 Push 一律传 remoteName=null（不把上游 upstream 写入载荷），且版本 4 快照配版本 3 旧 refs 绝不诱导 Publish', async () => {
    const oidNew = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
    const oidOld = 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb';

    // --- 1. C-R1-P0-03：双远端工作流（上游为 upstream/main，pushRemote 为 fork） ---
    const forkWorkflowSnap = makeRepoSnapshot({
      stateVersion: 10,
      headBranch: 'main',
      headOid: oidNew,
    });
    const forkWorkflowRefs = makeRefsSnapshot({
      stateVersion: 10,
      headRef: 'refs/heads/main',
      headOid: oidNew,
      localBranches: [
        makeBranchEntry({
          shortName: 'main',
          fullName: 'refs/heads/main',
          targetOid: oidNew,
          isHead: true,
          upstreamFullName: 'refs/remotes/upstream/main',
          remoteName: 'upstream',
          aheadBehind: { ahead: 2, behind: 0, diverged: false },
        }),
      ],
    });
    const configuredInfo = derivePushUpstreamInfo(
      forkWorkflowSnap,
      forkWorkflowRefs,
    );
    expect(configuredInfo.upstreamStatus).toBe('configured');
    expect(configuredInfo.remoteName).toBe('upstream');
    expect(configuredInfo.isPublishMode).toBe(false);

    // 未显式指定远端时，buildPushTriggerPayload 必须输出 remoteName: null（绝不泄露跟踪上游 'upstream'）
    expect(
      buildPushTriggerPayload({
        snapshot: forkWorkflowSnap,
        upstreamInfo: configuredInfo,
      }),
    ).toEqual({
      repoId: 'repo-11c3',
      remoteName: null,
      branchName: null,
      setUpstream: false,
      publish: false,
      authMode: 'foregroundInteractive',
      expectedStateVersion: 10,
    });
    // 仅当调用方显式指定 explicitRemoteName 时才透传
    expect(
      buildPushTriggerPayload({
        snapshot: forkWorkflowSnap,
        upstreamInfo: configuredInfo,
        explicitRemoteName: 'fork',
      }).remoteName,
    ).toBe('fork');

    // --- 2. C-R1-P1-13：版本 4 快照配版本 3 旧无上游 refs，必须判定 unknown 且 isPublishMode === false ---
    const snapV4 = makeRepoSnapshot({
      stateVersion: 4,
      headBranch: 'main',
      headOid: oidNew,
    });
    const staleRefsV3 = makeRefsSnapshot({
      stateVersion: 3,
      headRef: 'refs/heads/old-untracked',
      headOid: oidOld,
      localBranches: [
        makeBranchEntry({
          shortName: 'old-untracked',
          fullName: 'refs/heads/old-untracked',
          targetOid: oidOld,
          isHead: true,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        }),
      ],
    });
    const staleInfoV3 = derivePushUpstreamInfo(snapV4, staleRefsV3);
    expect(staleInfoV3.upstreamStatus).toBe('unknown');
    expect(staleInfoV3.isPublishMode).toBe(false);
    // 即使外层误传 explicitUpstreamStatus='none'，存在明确不一致的 refs 时仍拒绝放行 Publish
    const staleExplicitInfo = derivePushUpstreamInfo(snapV4, staleRefsV3, 'none');
    expect(staleExplicitInfo.upstreamStatus).toBe('unknown');
    expect(staleExplicitInfo.isPublishMode).toBe(false);

    // 同版本但 headRef / headOid / targetOid 不一致同样拒绝诱导 Publish
    const sameVerWrongBranchRefs = makeRefsSnapshot({
      stateVersion: 4,
      headRef: 'refs/heads/old-untracked',
      headOid: oidNew,
      localBranches: [
        makeBranchEntry({
          shortName: 'old-untracked',
          fullName: 'refs/heads/old-untracked',
          targetOid: oidNew,
          isHead: true,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        }),
      ],
    });
    expect(derivePushUpstreamInfo(snapV4, sameVerWrongBranchRefs).upstreamStatus).toBe(
      'unknown',
    );
    expect(derivePushUpstreamInfo(snapV4, sameVerWrongBranchRefs).isPublishMode).toBe(
      false,
    );

    const sameVerWrongOidRefs = makeRefsSnapshot({
      stateVersion: 4,
      headRef: 'refs/heads/main',
      headOid: oidOld,
      localBranches: [
        makeBranchEntry({
          shortName: 'main',
          fullName: 'refs/heads/main',
          targetOid: oidOld,
          isHead: true,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        }),
      ],
    });
    expect(derivePushUpstreamInfo(snapV4, sameVerWrongOidRefs).upstreamStatus).toBe(
      'unknown',
    );
    expect(derivePushUpstreamInfo(snapV4, sameVerWrongOidRefs).isPublishMode).toBe(
      false,
    );

    const sameVerWrongTargetOidRefs = makeRefsSnapshot({
      stateVersion: 4,
      headRef: 'refs/heads/main',
      headOid: null,
      localBranches: [
        makeBranchEntry({
          shortName: 'main',
          fullName: 'refs/heads/main',
          targetOid: oidOld,
          isHead: true,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        }),
      ],
    });
    expect(
      derivePushUpstreamInfo(snapV4, sameVerWrongTargetOidRefs).upstreamStatus,
    ).toBe('unknown');
    expect(
      derivePushUpstreamInfo(snapV4, sameVerWrongTargetOidRefs).isPublishMode,
    ).toBe(false);

    // --- 3. 挂载真实 Push.svelte 端到端验证 P0-03 与 P1-13 ---
    const snapSignal = fromStore(writable<RepoSnapshot>(forkWorkflowSnap));
    const refsSignal = fromStore(writable<RefTreeSnapshot | null>(forkWorkflowRefs));
    const pushPayloads: PushTriggerPayload[] = [];

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientPush = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        onPush?: (payload: PushTriggerPayload) => void | Promise<void>;
      }>('src/components/toolbar/Push.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientPush, {
        target: root,
        renderer: host.renderer,
        props: {
          get snapshot() {
            return snapSignal.current;
          },
          get refs() {
            return refsSignal.current;
          },
          onPush: (payload) => {
            pushPayloads.push(payload);
          },
        },
      });
      flushSync();

      const pushBtn = host.findByTestId(root, 'toolbar-push-btn')!;
      host.dispatchEvent(pushBtn, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(pushPayloads).toHaveLength(1);
      expect(pushPayloads[0]?.remoteName).toBeNull();
      expect(pushPayloads[0]?.publish).toBe(false);
      expect(pushPayloads[0]?.setUpstream).toBe(false);

      // 切换为版本 4 快照 + 版本 3 旧无上游 refs：严禁变成 Publish 按钮，点击也不发 publish=true
      snapSignal.current = snapV4;
      refsSignal.current = staleRefsV3;
      flushSync();

      expect(pushBtn.getAttribute('data-upstream-status')).toBe('unknown');
      expect(pushBtn.getAttribute('data-push-mode')).toBe('push');
      expect(
        host.getTextContent(host.findByTestId(root, 'push-btn-label')!).trim(),
      ).toBe('Push');

      host.dispatchEvent(pushBtn, 'click');
      await flushMicrotasks(4);
      flushSync();

      expect(pushPayloads).toHaveLength(2);
      expect(pushPayloads[1]).toEqual({
        repoId: 'repo-11c3',
        remoteName: null,
        branchName: null,
        setUpstream: false,
        publish: false,
        authMode: 'foregroundInteractive',
        expectedStateVersion: 4,
      });
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P2-02 / P2-03 / P2-04 回归：取消失败恢复重试、拒推状态随 Pull/切分支/切仓立即清除、Detached HEAD 禁用普通 Push 并说明原因', async () => {
    const oid1 = '1111111111111111111111111111111111111111';
    const oid2 = '2222222222222222222222222222222222222222';

    // --- 1. P2-04 纯能力校验：Detached HEAD 禁用普通 Push 并返回清晰中文说明 ---
    const detachedSnap = makeRepoSnapshot({
      headKind: 'Detached',
      headBranch: null,
      headOid: oid1,
    });
    const detachedUpstream = derivePushUpstreamInfo(detachedSnap, null);
    const detachedCtx: ActionRuntimeContext = {
      focusScope: 'global',
      isTextInputFocused: false,
      hasRepo: true,
      hasSelection: false,
      hasStagedChanges: false,
      hasUnstagedChanges: false,
      hasActiveOperation: false,
      hasUpstream: false,
      isBusy: false,
    };
    const detachedCap = evaluatePushActionCapability(detachedCtx, {
      snapshot: detachedSnap,
      upstreamInfo: detachedUpstream,
      syncActive: false,
    });
    expect(detachedCap.enabled).toBe(false);
    expect(detachedCap.reason).not.toBeNull();
    expect(detachedCap.reason).toContain('Detached HEAD');
    expect(detachedCap.reason).toContain('本地分支');
    expect(detachedCap.title).toContain('Detached HEAD');

    // 指定显式源分支时放行能力评估
    const detachedExplicitCap = evaluatePushActionCapability(detachedCtx, {
      snapshot: detachedSnap,
      upstreamInfo: detachedUpstream,
      syncActive: false,
      explicitSourceBranch: 'main',
    });
    expect(detachedExplicitCap.enabled).toBe(true);

    // --- 2. 挂载真实 Push.svelte 验证 P2-04 / P2-02 / P2-03 ---
    const snapSignal = fromStore(
      writable<RepoSnapshot>(
        makeRepoSnapshot({ stateVersion: 7, headBranch: 'main', headOid: oid1 }),
      ),
    );
    const refsSignal = fromStore(
      writable<RefTreeSnapshot | null>(
        makeRefsSnapshot({
          stateVersion: 7,
          headRef: 'refs/heads/main',
          headOid: oid1,
          localBranches: [
            makeBranchEntry({
              shortName: 'main',
              fullName: 'refs/heads/main',
              targetOid: oid1,
              isHead: true,
            }),
          ],
        }),
      ),
    );
    const pushStateSignal = fromStore(writable<SyncProgressState | null>(null));
    const extRejectedNffSignal = fromStore(writable<boolean>(false));

    let pushCalls = 0;
    let setExternalNffOnPush = false;
    let cancelCalls = 0;
    const onCancelSpy = vi.fn(async (_opId: string | null): Promise<boolean> => {
      cancelCalls += 1;
      return cancelCalls >= 2;
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    let mounted: Record<string, unknown> | null = null;
    try {
      const ClientPush = await compileClientSvelteComponent<{
        snapshot?: RepoSnapshot | null;
        refs?: RefTreeSnapshot | null;
        pushState?: SyncProgressState | null;
        rejectedNonFastForward?: boolean;
        onPush?: (
          payload: PushTriggerPayload,
        ) => Promise<SyncOperationResponse>;
        onCancel?: (operationId: string | null) => Promise<boolean>;
      }>('src/components/toolbar/Push.svelte', host.renderer);

      const root = host.createHostRoot();
      mounted = mount(ClientPush, {
        target: root,
        renderer: host.renderer,
        props: {
          get snapshot() {
            return snapSignal.current;
          },
          get refs() {
            return refsSignal.current;
          },
          get pushState() {
            return pushStateSignal.current;
          },
          get rejectedNonFastForward() {
            return extRejectedNffSignal.current;
          },
          onPush: async () => {
            pushCalls += 1;
            if (setExternalNffOnPush) {
              extRejectedNffSignal.current = true;
            }
            return makeSyncResponse({
              rejectedNonFastForward: true,
              diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
            });
          },
          onCancel: onCancelSpy,
        },
      });
      flushSync();

      const pushBtn = host.findByTestId(root, 'toolbar-push-btn')!;

      // P2-03 子场景 A：受控 rejectedNonFastForward 由 true -> false（如 Pull 清除主壳状态）立即清除本地拒推提示
      setExternalNffOnPush = true;
      host.dispatchEvent(pushBtn, 'click');
      await flushMicrotasks(6);
      flushSync();
      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).not.toBeNull();

      extRejectedNffSignal.current = false;
      flushSync();
      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).toBeNull();

      // P2-03 子场景 B：组件本地拒推绑定 (repoId, branchName, headOid) —— 切换分支立即清除，且切回原分支不复活
      setExternalNffOnPush = false;
      host.dispatchEvent(pushBtn, 'click');
      await flushMicrotasks(6);
      flushSync();
      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).not.toBeNull();

      snapSignal.current = makeRepoSnapshot({
        stateVersion: 8,
        headBranch: 'feature/other',
        headOid: oid1,
      });
      flushSync();
      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).toBeNull();

      // 切回原分支 main@oid1，旧的拒推横幅已被彻底清除，绝不复活
      snapSignal.current = makeRepoSnapshot({
        stateVersion: 9,
        headBranch: 'main',
        headOid: oid1,
      });
      flushSync();
      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).toBeNull();

      // P2-03 子场景 C：Pull 推进 HEAD OID（oid1 -> oid2）立即清除本地拒推提示
      host.dispatchEvent(pushBtn, 'click');
      await flushMicrotasks(6);
      flushSync();
      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).not.toBeNull();

      snapSignal.current = makeRepoSnapshot({
        stateVersion: 10,
        headBranch: 'main',
        headOid: oid2,
      });
      flushSync();
      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).toBeNull();

      // P2-03 子场景 D：切换仓库立即清除本地拒推提示
      host.dispatchEvent(pushBtn, 'click');
      await flushMicrotasks(6);
      flushSync();
      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).not.toBeNull();

      snapSignal.current = makeRepoSnapshot({
        repoId: 'repo-other',
        stateVersion: 1,
        headBranch: 'main',
        headOid: oid2,
      });
      flushSync();
      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).toBeNull();

      // P2-04 界面验证：Detached HEAD 禁用 Push 按钮并在 title 中说明原因，点击不触发 onPush
      const pushCallsBeforeDetached = pushCalls;
      snapSignal.current = detachedSnap;
      flushSync();
      expect(pushBtn.disabled).toBe(true);
      expect(pushBtn.getAttribute('title') ?? '').toContain('Detached HEAD');
      host.dispatchEvent(pushBtn, 'click');
      await flushMicrotasks(4);
      flushSync();
      expect(pushCalls).toBe(pushCallsBeforeDetached);

      // P2-02 界面验证：取消回调返回 false 时立即复位按钮允许在同一次推送中再次点击取消
      snapSignal.current = makeRepoSnapshot({
        stateVersion: 11,
        headBranch: 'main',
        headOid: oid2,
      });
      pushStateSignal.current = {
        active: true,
        operationId: 'op-push-cancel-retry',
        repoId: 'repo-11c3',
        kind: 'push',
        phase: 'Writing objects',
        percent: 55,
        message: 'Writing objects 55%',
        authWaiting: false,
        authPromptHint: null,
        cancelling: false,
        lastError: null,
      };
      flushSync();

      const cancelBtn = host.findByTestId(root, 'push-cancel-btn')!;
      expect(cancelBtn.disabled).toBe(false);

      host.dispatchEvent(cancelBtn, 'click');
      await flushMicrotasks(6);
      flushSync();

      expect(onCancelSpy).toHaveBeenCalledTimes(1);
      expect(onCancelSpy).toHaveBeenLastCalledWith('op-push-cancel-retry');
      expect(cancelBtn.disabled).toBe(false);
      expect(host.getTextContent(cancelBtn).trim()).toBe('取消');

      // 同一次推送中重新点击取消（第二次返回 true）
      host.dispatchEvent(cancelBtn, 'click');
      await flushMicrotasks(6);
      flushSync();

      expect(onCancelSpy).toHaveBeenCalledTimes(2);
      expect(cancelBtn.disabled).toBe(true);
      expect(host.getTextContent(cancelBtn).trim()).toBe('取消中…');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

// ============================================================================
// 4. SSR 渲染与静态门禁基线自检
// ============================================================================

describe('11C.3 SSR 渲染完整性验证', () => {
  it('Sync / Branch / Push 均支持零副作用 svelte/server 渲染并输出稳定 data-testid', () => {
    const snap = makeRepoSnapshot();
    const refs = makeRefsSnapshot();

    const syncHtml = render(Sync, { props: { snapshot: snap, refs } }).body;
    expect(syncHtml).toContain('data-testid="toolbar-sync-root"');
    expect(syncHtml).toContain('data-testid="sync-fetch-btn"');
    expect(syncHtml).toContain('data-testid="sync-pull-btn"');
    expect(syncHtml).toContain('data-testid="sync-pull-strategy-toggle"');

    const branchHtml = render(Branch, { props: { snapshot: snap, refs } }).body;
    expect(branchHtml).toContain('data-testid="toolbar-branch-root"');
    expect(branchHtml).toContain('data-testid="toolbar-branch-trigger"');
    expect(branchHtml).toContain('main');

    const pushHtml = render(Push, {
      props: { snapshot: snap, refs, rejectedNonFastForward: true },
    }).body;
    expect(pushHtml).toContain('data-testid="toolbar-push-root"');
    expect(pushHtml).toContain('data-testid="toolbar-push-btn"');
    expect(pushHtml).toContain('data-testid="push-ahead-badge"');
    expect(pushHtml).toContain('data-testid="push-non-fast-forward-notice"');
    expect(pushHtml).not.toContain('--force');
  });
});
