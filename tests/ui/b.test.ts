// M1.1（b01–b07 + 多窗/切仓隔离与统一动作路由）端到端 UI 验收套件（波次 11C.4）
//
// 严格基于真实生产组件挂载（compileClientSvelteComponent + createInMemorySvelteRenderer）
// 与冻结 IPC 传输契约，验证侧边栏分支树、历史分页与多父切换、Amend 草稿保稿、工具栏同步/推送/分支控件、
// 轻量分支操作对话框、RepoConflict 切回 Working Copy、统一原生菜单/快捷键防双触发与 11B R2 全部残余收敛。

import { afterEach, describe, expect, it } from 'vitest';
import { TAURI_ACTION_EVENT_NAME } from '$lib/actions';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  emitLocalIpcEvent,
  getActiveIpcChannelCount,
  setIpcTransportAdapter,
  type AiGenerateCommitRequest,
  type AppBootstrapResponse,
  type CommandError,
  type DiffRequest,
  type DiffResponse,
  type IpcChannelLike,
  type IpcStreamFrame,
  type IpcTransportAdapter,
  type LayoutSnapshot,
  type NativeWindowBridge,
  type RepoSnapshot,
  type WindowKind,
} from '$lib/ipc';
import type {
  AmendBaselineResponse,
  BookmarkStoreSnapshot,
  BranchCreateRequest,
  BranchDeleteRequest,
  BranchOperationResponse,
  BranchRenameRequest,
  CheckoutRefRequest,
  CloneCancelRequest,
  CloneCancelResponse,
  CloneRepoRequest,
  CloneRepoResponse,
  CloneStreamFrame,
  CommitDetailRequest,
  CommitDetailResponse,
  CommitHistoryPage,
  CommitHistoryRequest,
  CommitSummaryEntry,
  FetchRequest,
  ListRefsRequest,
  MergeBranchRequest,
  PullRequest,
  PushRequest,
  RebaseBranchRequest,
  RefEntry,
  RefTreeSnapshot,
  RepoIdentityRequest,
  RepoIdentitySnapshot,
  RepoIdentityUpdateRequest,
  RepoIdentityUpdateResponse,
  SyncOperationResponse,
  SyncStreamFrame,
  WindowFocusRequest,
  WindowFocusResponse,
} from '$lib/ipc_m11';
import { actionsStore } from '$stores/actions.svelte';
import {
  createDraftStore,
  draftStore,
  type AiGenerationTransport,
  type AmendBaselineLoader,
} from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import * as AppModule from '../../src/App.svelte';
import { runP11BaselineMeasurement } from '../perf/b';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  createMockKeyboardEvent,
  flushMicrotasks,
  flushSync,
  makeSnapshot,
  mount,
  readModuleExport,
  unmount,
  type TestElementNode,
} from './a-shared';

// ============================================================================
// 读取 App.svelte <script module> 导出的 11C 收口纯函数（用于双层验证）
// ============================================================================

type RepoUpstreamStatus = 'unknown' | 'configured' | 'none';

interface SyncOutcomeResolution {
  businessOutcome: 'rejected_non_fast_forward' | 'conflict' | 'success';
  hasRefreshFailure: boolean;
  shouldSwitchToWorkingCopy: boolean;
  noticeText: string;
  activityMessage: string;
  markActivityAsFailed: boolean;
}

const shouldAcceptTransactionalRefs = readModuleExport<
  (params: {
    snapshotApplied: boolean;
    expectedRepoId: string;
    incomingSnapshot: RepoSnapshot;
    incomingRefs: RefTreeSnapshot;
    currentRefs: RefTreeSnapshot | null;
    refreshFailed?: boolean;
  }) => boolean
>(AppModule, 'shouldAcceptTransactionalRefs');

const classifySyncOperationOutcome = readModuleExport<
  (params: {
    kind: 'fetch' | 'pull' | 'push';
    title: string;
    response: SyncOperationResponse;
    safeRefreshError: string | null;
  }) => SyncOutcomeResolution
>(AppModule, 'classifySyncOperationOutcome');

const deriveRepoUpstreamStatus = readModuleExport<
  (
    snapshot: RepoSnapshot | null,
    refs: RefTreeSnapshot | null,
    amendBaseline?: {
      repoId: string;
      headOid: string;
      upstreamRef: string | null;
    } | null,
  ) => RepoUpstreamStatus
>(AppModule, 'deriveRepoUpstreamStatus');

const generateUniqueOperationId = readModuleExport<
  (prefix: string) => string
>(AppModule, 'generateUniqueOperationId');

const isEmptyPlaceholderRefTree = readModuleExport<
  (refs: RefTreeSnapshot, snapshot?: RepoSnapshot | null) => boolean
>(AppModule, 'isEmptyPlaceholderRefTree');

const isRefTreeConsistentWithSnapshot = readModuleExport<
  (snapshot: RepoSnapshot, refs: RefTreeSnapshot | null) => boolean
>(AppModule, 'isRefTreeConsistentWithSnapshot');

const parseBranchWritePartialOutcome = readModuleExport<
  (error: CommandError) => {
    writeSucceeded: boolean;
    needsRecovery: boolean;
    hookFailed: boolean;
    hookName: string | null;
    reason: string | null;
  }
>(AppModule, 'parseBranchWritePartialOutcome');

const isBranchTargetOidChangedError = readModuleExport<
  (error: CommandError) => boolean
>(AppModule, 'isBranchTargetOidChangedError');

// ============================================================================
// 共用夹具、可控 Deferred 与 App.svelte 真实客户端挂载辅助
// ============================================================================

interface AppMountProps extends Record<string, unknown> {
  windowLabel?: string;
  windowBridge?: NativeWindowBridge | null;
}

interface CapturedIpcCall {
  command: string;
  args: Record<string, unknown> | undefined;
}

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
}

function createDeferred<T>(): Deferred<T> {
  let resolve!: (value: T) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function asIpcResult<T>(value: unknown): T {
  return value as T;
}

function readRequestArg<T>(args: Record<string, unknown> | undefined): T {
  const raw: unknown = args ? Reflect.get(args, 'request') : undefined;
  return raw as T;
}

function readActionDispatchId(args: Record<string, unknown> | undefined): string {
  const raw: unknown = args ? Reflect.get(args, 'actionId') : undefined;
  return typeof raw === 'string' ? raw : '';
}

function readArgString(
  args: Record<string, unknown> | undefined,
  key: string,
): string | null {
  const raw: unknown = args ? Reflect.get(args, key) : undefined;
  return typeof raw === 'string' ? raw : null;
}

function readEventChannelOnMessage(
  args: Record<string, unknown> | undefined,
): ((frame: SyncStreamFrame) => void) | null {
  const rawChannel: unknown = args ? Reflect.get(args, 'onEvent') : undefined;
  if (rawChannel === null || rawChannel === undefined || typeof rawChannel !== 'object') {
    return null;
  }
  const fn: unknown = Reflect.get(rawChannel, 'onmessage');
  if (typeof fn !== 'function') {
    return null;
  }
  return (frame: SyncStreamFrame) => {
    (fn as (f: SyncStreamFrame) => void).call(rawChannel, frame);
  };
}

function readCloneEventChannelOnMessage(
  args: Record<string, unknown> | undefined,
): ((frame: CloneStreamFrame) => void) | null {
  const rawChannel: unknown = args ? Reflect.get(args, 'onEvent') : undefined;
  if (rawChannel === null || rawChannel === undefined || typeof rawChannel !== 'object') {
    return null;
  }
  const fn: unknown = Reflect.get(rawChannel, 'onmessage');
  if (typeof fn !== 'function') {
    return null;
  }
  return (frame: CloneStreamFrame) => {
    (fn as (f: CloneStreamFrame) => void).call(rawChannel, frame);
  };
}

async function flushAsyncTicks(rounds = 12): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

function sleepMs(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

function makeMockBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-ui-b-app-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.48.0',
    diffThresholds: {
      maxDiffLines: 10_000,
      maxDiffBytes: 2_000_000,
      maxDiffLineChars: 2_000,
      diffChunkMaxLines: 500,
      diffChunkMaxBytes: 262_144,
    },
  };
}

function makeBookmarkStoreSnapshot(): BookmarkStoreSnapshot {
  return {
    schemaVersion: 1,
    folders: [
      {
        id: 'folder-core',
        name: 'Core Repos',
        parentId: null,
        sortOrder: 0,
      },
    ],
    bookmarks: [
      {
        id: 'bm-alpha',
        name: 'Alpha Repo',
        worktreePath: '/tmp/repo-b-alpha',
        canonicalGitDirPath: '/tmp/repo-b-alpha/.git',
        folderId: 'folder-core',
        sortOrder: 0,
        addedAtMs: 1_730_000_000_000,
        summary: {
          repoId: null,
          headRef: 'refs/heads/main',
          ahead: 2,
          behind: 1,
          diverged: true,
          dirty: true,
          lastFetchTimestampMs: 1_730_000_120_000,
        },
      },
      {
        id: 'bm-beta',
        name: 'Beta Repo',
        worktreePath: '/tmp/repo-b-beta',
        canonicalGitDirPath: '/tmp/repo-b-beta/.git',
        folderId: null,
        sortOrder: 1,
        addedAtMs: 1_730_000_060_000,
        summary: null,
      },
    ],
    recents: [],
  };
}

function makeRepoSnapshot(
  repoId: string,
  overrides: Partial<RepoSnapshot> = {},
): RepoSnapshot {
  return makeSnapshot({
    repoId,
    worktreePath: `/tmp/${repoId}`,
    gitDirPath: `/tmp/${repoId}/.git`,
    stateVersion: 2,
    indexVersion: 2,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: makeOid(10),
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
    allowedActions: {
      hasStagedChanges: false,
      canCommit: false,
      canStage: true,
      canUnstage: false,
      canContinueOperation: false,
      canSkipOperation: false,
      canAbortOperation: false,
      canCreateBranchAtHead: true,
    },
    ...overrides,
  });
}

function makeRichRefsSnapshot(
  repoId: string,
  overrides: Partial<RefTreeSnapshot> = {},
): RefTreeSnapshot {
  const localBranches: RefEntry[] = [
    {
      fullName: 'refs/heads/main',
      shortName: 'main',
      kind: 'LocalBranch',
      targetOid: makeOid(10),
      isHead: true,
      upstreamFullName: 'refs/remotes/origin/main',
      aheadBehind: { ahead: 2, behind: 1, diverged: true },
      remoteName: 'origin',
    },
    {
      fullName: 'refs/heads/feat/ui/sidebar',
      shortName: 'feat/ui/sidebar',
      kind: 'LocalBranch',
      targetOid: makeOid(11),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    },
    {
      fullName: 'refs/heads/feat/ui/toolbar',
      shortName: 'feat/ui/toolbar',
      kind: 'LocalBranch',
      targetOid: makeOid(12),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    },
    {
      fullName: 'refs/heads/release/v1.1/rc1',
      shortName: 'release/v1.1/rc1',
      kind: 'LocalBranch',
      targetOid: makeOid(13),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    },
  ];
  const remoteBranches: RefEntry[] = [
    {
      fullName: 'refs/remotes/origin/main',
      shortName: 'origin/main',
      kind: 'RemoteBranch',
      targetOid: makeOid(20),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: 'origin',
    },
    {
      fullName: 'refs/remotes/origin/feat/remote-branch',
      shortName: 'origin/feat/remote-branch',
      kind: 'RemoteBranch',
      targetOid: makeOid(21),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: 'origin',
    },
    {
      fullName: 'refs/remotes/upstream/main',
      shortName: 'upstream/main',
      kind: 'RemoteBranch',
      targetOid: makeOid(22),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: 'upstream',
    },
  ];
  const tags: RefEntry[] = [
    {
      fullName: 'refs/tags/v1.1.0',
      shortName: 'v1.1.0',
      kind: 'Tag',
      targetOid: makeOid(30),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    },
    {
      fullName: 'refs/tags/release/v1.1.0-rc1',
      shortName: 'release/v1.1.0-rc1',
      kind: 'Tag',
      targetOid: makeOid(31),
      isHead: false,
      upstreamFullName: null,
      aheadBehind: null,
      remoteName: null,
    },
  ];
  return {
    repoId,
    stateVersion: 2,
    headRef: 'refs/heads/main',
    headOid: makeOid(10),
    dirty: true,
    lastFetchTimestampMs: Date.now() - 5 * 60_000,
    localBranches,
    remoteBranches,
    tags,
    ...overrides,
  };
}

function makeTextCommitDiff(req: DiffRequest, lineText: string): DiffResponse {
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
    sourceFingerprint: `fp-${req.repoId}-${req.commitOid ?? 'wc'}-${req.parentOid ?? 'root'}-${req.repoPath}`,
    totalLines: 1,
    totalBytes: lineText.length,
    maxLineChars: lineText.length,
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
    lines: [
      {
        kind: 'Addition',
        hunkId: 'hunk-0',
        oldLineNumber: null,
        newLineNumber: 1,
        content: lineText,
      },
    ],
    chunks: [],
    contentText: null,
    imageDiff: null,
    commitOid: req.commitOid ?? null,
    parentOid: req.parentOid ?? null,
  };
}

function findShellRoot(root: TestElementNode): TestElementNode {
  const shellEl = root.children.find(
    (node): node is TestElementNode => node.kind === 'element',
  );
  expect(shellEl).toBeDefined();
  return shellEl!;
}

/** 通过已挂载生产 Toolbar 打开指定路径仓库（自动等待 80ms 防双触发窗口后提交） */
async function openRepoThroughToolbar(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  repoPath: string,
): Promise<void> {
  const openBtn = host.findByTestId(root, 'toolbar-btn-open-repo');
  expect(openBtn).not.toBeNull();
  host.dispatchEvent(openBtn!, 'click');
  await flushAsyncTicks(6);

  const pathInput = host.findByTestId(root, 'toolbar-open-repo-input');
  const pathForm = host.findByTestId(root, 'toolbar-open-repo-prompt');
  expect(pathInput).not.toBeNull();
  expect(pathForm).not.toBeNull();

  pathInput!.value = repoPath;
  host.dispatchEvent(pathInput!, 'input');
  // 越过 ToolbarController 默认 80ms 去重窗口，确保提交路径能正常派发 file.open_repo
  await sleepMs(95);
  host.dispatchEvent(pathForm!, 'submit');
  await flushAsyncTicks(16);
}

/** 构造默认空仓响应齐全的基础传输分发器，单用例可按命令精准覆盖 */
function createMockAppTransport(
  handlers: Partial<
    Record<
      string,
      (
        args: Record<string, unknown> | undefined,
        captured: readonly CapturedIpcCall[],
      ) => unknown | Promise<unknown>
    >
  >,
): {
  transport: IpcTransportAdapter;
  capturedCalls: CapturedIpcCall[];
} {
  const capturedCalls: CapturedIpcCall[] = [];

  const transport: IpcTransportAdapter = {
    async invoke<T>(
      command: string,
      args?: Record<string, unknown>,
    ): Promise<T> {
      capturedCalls.push({ command, args });
      const custom = handlers[command];
      if (custom !== undefined) {
        return asIpcResult<T>(await custom(args, capturedCalls));
      }

      if (command === IPC_COMMANDS.PING) {
        const req = readRequestArg<{ nonce?: string }>(args);
        return asIpcResult<T>({
          pong: 'pong',
          nonce: typeof req.nonce === 'string' ? req.nonce : '',
          serverTimestampMs: Date.now(),
          platform: 'macos',
        });
      }
      if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
        return asIpcResult<T>(makeMockBootstrap());
      }
      if (command === IPC_COMMANDS.LAYOUT_LOAD) {
        const reqRepoId = readArgString(args, 'repoId');
        const rawKind = readArgString(args, 'windowKind');
        const windowKind: WindowKind =
          rawKind === 'bookmarks' ? 'bookmarks' : 'main';
        const layout: LayoutSnapshot = {
          ...structuredClone(DEFAULT_MAIN_LAYOUT),
          repoId: reqRepoId,
          windowKind,
        };
        return asIpcResult<T>(layout);
      }
      if (command === IPC_COMMANDS.LAYOUT_SAVE) {
        return asIpcResult<T>(undefined);
      }
      if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
        return asIpcResult<T>(makeBookmarkStoreSnapshot());
      }
      if (command === IPC_COMMANDS.REPO_GET_DIFF) {
        const req = readRequestArg<DiffRequest>(args);
        return asIpcResult<T>(makeTextCommitDiff(req, `+ diff for ${req.repoPath}`));
      }
      if (command === IPC_COMMANDS.ACTION_DISPATCH) {
        const actionId = readActionDispatchId(args);
        if (actionId === 'ai.secret.status') {
          return asIpcResult<T>({
            configured: false,
            confirmedConfigVersion: 0,
            activeConfigVersion: null,
            hasBoundEndpoint: false,
            boundEndpointFingerprint: null,
            endpointBindingRequired: false,
          });
        }
        if (actionId.startsWith('window.bound_repo_snapshot')) {
          return asIpcResult<T>(null);
        }
        return asIpcResult<T>(null);
      }

      throw new Error(`Unhandled IPC command in tests/ui/b.test.ts: ${command}`);
    },
  };

  return { transport, capturedCalls };
}

afterEach(() => {
  if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
    Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
  }
  setIpcTransportAdapter(null);
  repoStore.reset();
  layoutStore.reset();
  draftStore.reset();
  actionsStore.setFocusState('working_copy', false);
});

// ============================================================================
// 测试套件：M1.1 b 轨端到端 UI 验收（b01–b07 + 多窗/切仓隔离 + 统一动作路由）
// ============================================================================

describe('M1.1 UI Acceptance Suite (b01–b07 + Multi-Repo Isolation + Unified Actions)', () => {
  // --------------------------------------------------------------------------
  // b01 & 多窗/切仓隔离 + R2-P1-06 事务消费防迟到回写
  // --------------------------------------------------------------------------
  it('b01: enforces multi-repo & multi-window isolation across branch tree collapse, sync state, branch dialogs, history ref, and late transactional responses (R2-P1-06)', async () => {
    const repoAId = 'repo-b01-alpha';
    const repoBId = 'repo-b01-beta';

    const snapA = makeRepoSnapshot(repoAId, {
      stateVersion: 4,
      indexVersion: 4,
      headBranch: 'main',
      headOid: makeOid(101),
    });
    const refsA = makeRichRefsSnapshot(repoAId, {
      stateVersion: 4,
      headOid: makeOid(101),
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: makeOid(101),
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 1, behind: 0, diverged: false },
          remoteName: 'origin',
        },
        {
          fullName: 'refs/heads/feat/alpha/only-a',
          shortName: 'feat/alpha/only-a',
          kind: 'LocalBranch',
          targetOid: makeOid(102),
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
    });

    const snapB = makeRepoSnapshot(repoBId, {
      stateVersion: 6,
      indexVersion: 6,
      headBranch: 'develop',
      headOid: makeOid(201),
    });
    const refsB = makeRichRefsSnapshot(repoBId, {
      stateVersion: 6,
      headRef: 'refs/heads/develop',
      headOid: makeOid(201),
      dirty: false,
      localBranches: [
        {
          fullName: 'refs/heads/develop',
          shortName: 'develop',
          kind: 'LocalBranch',
          targetOid: makeOid(201),
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/develop',
          aheadBehind: { ahead: 0, behind: 2, diverged: false },
          remoteName: 'origin',
        },
        {
          fullName: 'refs/heads/feat/beta/only-b',
          shortName: 'feat/beta/only-b',
          kind: 'LocalBranch',
          targetOid: makeOid(202),
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
    });

    const delayedFetchA = createDeferred<SyncOperationResponse>();
    let repoAListRefsCount = 0;

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (args) => {
        const req = readRequestArg<WindowFocusRequest>(args);
        if (req.path === `/tmp/${repoAId}`) {
          const resp: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: 'main',
            repoId: repoAId,
            canonicalWorktreePath: `/tmp/${repoAId}`,
            canonicalGitDirPath: `/tmp/${repoAId}/.git`,
            snapshot: snapA,
          };
          return resp;
        }
        if (req.path === '/tmp/repo-other-window') {
          const resp: WindowFocusResponse = {
            outcome: 'FocusedExisting',
            windowLabel: 'win-other-repo',
            repoId: 'repo-other-window',
            canonicalWorktreePath: '/tmp/repo-other-window',
            canonicalGitDirPath: '/tmp/repo-other-window/.git',
            snapshot: makeRepoSnapshot('repo-other-window', { stateVersion: 9 }),
          };
          return resp;
        }
        if (req.path === '/tmp/repo-concurrent-slot') {
          const resp: WindowFocusResponse = {
            outcome: 'ReservedConcurrent',
            windowLabel: 'win-concurrent',
            repoId: 'repo-concurrent-slot',
            canonicalWorktreePath: '/tmp/repo-concurrent-slot',
            canonicalGitDirPath: '/tmp/repo-concurrent-slot/.git',
            snapshot: null,
          };
          return resp;
        }
        const respB: WindowFocusResponse = {
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId: repoBId,
          canonicalWorktreePath: `/tmp/${repoBId}`,
          canonicalGitDirPath: `/tmp/${repoBId}/.git`,
          snapshot: snapB,
        };
        return respB;
      },
      [IPC_COMMANDS.REPO_LIST_REFS]: (args) => {
        const req = readRequestArg<ListRefsRequest>(args);
        if (req.repoId === repoAId) {
          repoAListRefsCount += 1;
          return refsA;
        }
        return refsB;
      },
      [IPC_COMMANDS.REPO_FETCH]: (args) => {
        const req = readRequestArg<FetchRequest>(args);
        if (req.repoId === repoAId) {
          return delayedFetchA.promise;
        }
        // 针对 Repo B 模拟真实 Rust build_fallback_ref_tree_for_snapshot(&aligned_snapshot) 产生的写后刷新失败占位树：
        // 保留当前 headRef / headOid 与相同 stateVersion (7)，localBranches/remoteBranches/tags 均为空数组且 refreshFailed: true（Codex §6.2 ③ & C-R1-P1-14）
        const nextSnapB: RepoSnapshot = { ...snapB, stateVersion: 7 };
        const rustFallbackRefs: RefTreeSnapshot = {
          repoId: repoBId,
          stateVersion: 7,
          headRef: 'refs/heads/develop',
          headOid: makeOid(201),
          dirty: nextSnapB.files.length > 0,
          lastFetchTimestampMs: null,
          localBranches: [],
          remoteBranches: [],
          tags: [],
        };
        const resp: SyncOperationResponse = {
          operationId: req.operationId,
          snapshot: nextSnapB,
          refs: rustFallbackRefs,
          hasConflicts: false,
          rejectedNonFastForward: false,
          diagnosticOutput: '',
          refreshFailed: true,
          refreshError: 'temporary lock',
        };
        return resp;
      },
      [IPC_COMMANDS.REPO_GET_SNAPSHOT]: (args) => {
        const target = readArgString(args, 'repoId');
        return target === repoBId ? { ...snapB, stateVersion: 7 } : snapA;
      },
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);

      // 未绑定仓库时默认进入 Bookmarks 启动台，打开仓库后自动切入 Working Copy
      const shellRoot = findShellRoot(root);
      expect(shellRoot.getAttribute('data-active-view')).toBe('bookmarks');

      // 1) 在当前窗口打开仓库 A
      await openRepoThroughToolbar(host, root, `/tmp/${repoAId}`);
      expect(shellRoot.getAttribute('data-active-view')).toBe('working_copy');
      expect(repoStore.activeRepoId).toBe(repoAId);
      expect(repoAListRefsCount).toBeGreaterThanOrEqual(1);
      expect(host.findByTestId(root, 'branches-tree-branch-feat/alpha/only-a')).not.toBeNull();

      // 2) 在仓库 A 中：折叠 feat 目录、切换 Pull 策略为 rebase、输入草稿、打开重命名分支对话框、发起滞后 Fetch
      const alphaFolder = host.findByTestId(root, 'branches-tree-folder-feat');
      expect(alphaFolder).not.toBeNull();
      host.dispatchEvent(alphaFolder!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'branches-tree-branch-feat/alpha/only-a')).toBeNull();

      // 切换仓库 A 的 Pull 策略为 rebase
      const pullToggle = host.findByTestId(root, 'sync-pull-strategy-toggle');
      expect(pullToggle).not.toBeNull();
      host.dispatchEvent(pullToggle!, 'click');
      flushSync();
      const rebaseOpt = host.findByTestId(root, 'sync-pull-strategy-rebase');
      expect(rebaseOpt).not.toBeNull();
      host.dispatchEvent(rebaseOpt!, 'click');
      flushSync();
      expect(
        host.findByTestId(root, 'toolbar-sync-root')!.getAttribute('data-pull-strategy'),
      ).toBe('rebase');

      // 在仓库 A 写入提交草稿
      const subjectInputA = host.findByTestId(root, 'composer-subject-input')!;
      subjectInputA.value = 'wip(alpha): isolated draft only for repo A';
      host.dispatchEvent(subjectInputA, 'input');
      flushSync();
      expect(draftStore.subject).toBe('wip(alpha): isolated draft only for repo A');

      // 在仓库 A 打开分支右键菜单 -> 重命名对话框
      const alphaMainBtn = host.findByTestId(root, 'branches-tree-branch-main')!;
      host.dispatchEvent(alphaMainBtn, 'contextmenu', { clientX: 40, clientY: 80 });
      flushSync();
      const renameMenuBtn = host.findByTestId(root, 'branch-context-action-rename');
      expect(renameMenuBtn).not.toBeNull();
      host.dispatchEvent(renameMenuBtn!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'branch-op-dialog')).not.toBeNull();

      // 3) 尝试打开归属其他窗口或并发占位中的仓库 -> 当前窗口保持在仓库 A，绝不串仓
      await sleepMs(95);
      await openRepoThroughToolbar(host, root, '/tmp/repo-other-window');
      expect(repoStore.activeRepoId).toBe(repoAId);

      await sleepMs(95);
      await openRepoThroughToolbar(host, root, '/tmp/repo-concurrent-slot');
      expect(repoStore.activeRepoId).toBe(repoAId);

      // 在仓库 A 发起在途 Fetch（保持挂起，稍后在切到仓库 B 后迟到返回）
      const fetchBtnA = host.findByTestId(root, 'sync-fetch-btn')!;
      host.dispatchEvent(fetchBtnA, 'click');
      await flushAsyncTicks(6);
      expect(
        host.findByTestId(root, 'toolbar-sync-root')!.getAttribute('data-sync-active'),
      ).toBe('true');

      // 4) 同窗切仓至仓库 B：验证旧仓分支对话框清空、草稿隔离、分支树折叠复位、Pull 策略回归 merge、同步活动不串仓
      await sleepMs(95);
      await openRepoThroughToolbar(host, root, `/tmp/${repoBId}`);
      expect(repoStore.activeRepoId).toBe(repoBId);
      expect(host.findByTestId(root, 'branch-op-dialog')).toBeNull();
      expect(draftStore.subject).toBe('');
      expect(host.findByTestId(root, 'branches-tree-branch-feat/beta/only-b')).not.toBeNull();
      expect(host.findByTestId(root, 'branches-tree-branch-feat/alpha/only-a')).toBeNull();
      expect(
        host.findByTestId(root, 'toolbar-sync-root')!.getAttribute('data-pull-strategy'),
      ).toBe('merge');
      expect(
        host.findByTestId(root, 'toolbar-sync-root')!.getAttribute('data-sync-active'),
      ).toBe('false');

      // 5) 此时让仓库 A 的迟到 Fetch 响应落回：绝不可覆盖仓库 B 的快照与引用树
      delayedFetchA.resolve({
        operationId: 'op-late-alpha',
        snapshot: { ...snapA, stateVersion: 99 },
        refs: { ...refsA, stateVersion: 99 },
        hasConflicts: false,
        rejectedNonFastForward: false,
        diagnosticOutput: 'late alpha output',
      });
      await flushAsyncTicks(12);
      expect(repoStore.activeRepoId).toBe(repoBId);
      expect(repoStore.isBusy).toBe(false);
      expect(repoStore.snapshot?.headBranch).toBe('develop');
      expect(host.findByTestId(root, 'branches-tree-branch-feat/beta/only-b')).not.toBeNull();
      expect(host.findByTestId(root, 'branches-tree-branch-feat/alpha/only-a')).toBeNull();

      // 6) 在仓库 B 触发 refreshFailed=true 且携带空占位 refs 的 Fetch：验证 R2-P1-06 保护有效引用树不被清空
      await sleepMs(95);
      const fetchBtnB = host.findByTestId(root, 'sync-fetch-btn')!;
      expect(fetchBtnB.disabled).toBe(false);
      host.dispatchEvent(fetchBtnB, 'click');
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'branches-tree-branch-develop')).not.toBeNull();
      expect(host.findByTestId(root, 'branches-tree-branch-feat/beta/only-b')).not.toBeNull();

      // 同时直接断言 R2-P1-06 & C-R1-P1-14 事务校验纯函数：
      // 旧快照被拒、或真实 Rust build_fallback_ref_tree_for_snapshot 占位树（保留 headRef/headOid/同 stateVersion 但 localBranches=[]）一律拒绝
      expect(
        shouldAcceptTransactionalRefs({
          snapshotApplied: false,
          expectedRepoId: repoBId,
          incomingSnapshot: snapB,
          incomingRefs: refsB,
          currentRefs: refsB,
        }),
      ).toBe(false);
      const nextSnapB8: RepoSnapshot = { ...snapB, stateVersion: 8 };
      const rustFallbackPlaceholderRefs: RefTreeSnapshot = {
        repoId: repoBId,
        stateVersion: 8,
        headRef: 'refs/heads/develop',
        headOid: makeOid(201),
        dirty: true,
        lastFetchTimestampMs: null,
        localBranches: [],
        remoteBranches: [],
        tags: [],
      };
      expect(isEmptyPlaceholderRefTree(rustFallbackPlaceholderRefs, nextSnapB8)).toBe(true);
      expect(
        shouldAcceptTransactionalRefs({
          snapshotApplied: true,
          expectedRepoId: repoBId,
          incomingSnapshot: nextSnapB8,
          incomingRefs: rustFallbackPlaceholderRefs,
          currentRefs: refsB,
          refreshFailed: true,
        }),
      ).toBe(false);
      expect(
        shouldAcceptTransactionalRefs({
          snapshotApplied: true,
          expectedRepoId: repoBId,
          incomingSnapshot: nextSnapB8,
          incomingRefs: rustFallbackPlaceholderRefs,
          currentRefs: refsB,
          refreshFailed: false,
        }),
      ).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // b02: 侧边栏多层分支树折叠、远端分组/标签、差值/脏标记/上次 Fetch 时间、BrowseHistory vs Checkout
  // --------------------------------------------------------------------------
  it('b02: renders nested branch folders, remotes/tags, delta/dirty/last-fetch meta, separates BrowseHistory click from Checkout dblclick/menu', async () => {
    const repoId = 'repo-b02';
    let currentSnap = makeRepoSnapshot(repoId, {
      stateVersion: 3,
      headBranch: 'main',
      headOid: makeOid(10),
    });
    let currentRefs = makeRichRefsSnapshot(repoId, { stateVersion: 3 });

    const historyCalls: CommitHistoryRequest[] = [];
    const checkoutCalls: CheckoutRefRequest[] = [];

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
        outcome: 'OpenedNew',
        windowLabel: 'main',
        repoId,
        canonicalWorktreePath: `/tmp/${repoId}`,
        canonicalGitDirPath: `/tmp/${repoId}/.git`,
        snapshot: currentSnap,
      }),
      [IPC_COMMANDS.REPO_LIST_REFS]: () => currentRefs,
      [IPC_COMMANDS.REPO_LIST_HISTORY]: (args): CommitHistoryPage => {
        const req = readRequestArg<CommitHistoryRequest>(args);
        historyCalls.push(req);
        return {
          repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: currentSnap.stateVersion,
          entries: [
            {
              oid: makeOid(11),
              shortOid: makeOid(11).slice(0, 7),
              subject: `feat: commit on ${req.refName ?? 'HEAD'}`,
              authorName: 'Alice',
              authorEmail: 'alice@turret.local',
              authorTimestampSec: 1_730_000_000,
              committerTimestampSec: 1_730_000_000,
              parentOids: [makeOid(10)],
              refBadges: [],
              isHead: false,
              isMerge: false,
              isRoot: false,
            },
          ],
          nextCursor: null,
          hasMore: false,
        };
      },
      [IPC_COMMANDS.REPO_GET_COMMIT_DETAIL]: (args): CommitDetailResponse => {
        const req = readRequestArg<CommitDetailRequest>(args);
        return {
          repoId,
          requestId: req.requestId,
          commitOid: req.commitOid,
          selectedParentOid: makeOid(10),
          parentOids: [makeOid(10)],
          parents: [{ oid: makeOid(10), shortOid: makeOid(10).slice(0, 7), subject: 'base' }],
          subject: 'feat: sidebar commit',
          body: '',
          authorName: 'Alice',
          authorEmail: 'alice@turret.local',
          authorTimestampSec: 1_730_000_000,
          committerName: 'Alice',
          committerEmail: 'alice@turret.local',
          committerTimestampSec: 1_730_000_000,
          refBadges: [],
          files: [],
        };
      },
      [IPC_COMMANDS.REPO_CHECKOUT_REF]: (args): BranchOperationResponse => {
        const req = readRequestArg<CheckoutRefRequest>(args);
        checkoutCalls.push(req);
        const nextShort = req.targetRef.startsWith('refs/heads/')
          ? req.targetRef.slice('refs/heads/'.length)
          : req.targetRef;
        const nextVer = currentSnap.stateVersion + 1;
        const targetEntry = currentRefs.localBranches.find(
          (b) => b.fullName === req.targetRef || b.shortName === nextShort,
        );
        const nextOid = targetEntry?.targetOid ?? makeOid(99);
        currentSnap = makeRepoSnapshot(repoId, {
          stateVersion: nextVer,
          headBranch: nextShort,
          headOid: nextOid,
        });
        currentRefs = {
          ...currentRefs,
          stateVersion: nextVer,
          headRef: `refs/heads/${nextShort}`,
          headOid: nextOid,
          localBranches: currentRefs.localBranches.map((b) => ({
            ...b,
            isHead: b.shortName === nextShort,
          })),
        };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: currentRefs,
        };
      },
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 校验侧边栏挂接 Branches / RefTree 节点、多层目录折叠、远端分组、标签、脏状态与上次 Fetch 时间
      expect(host.findByTestId(root, 'sidebar-branches-ref-tree')).not.toBeNull();
      expect(host.findByTestId(root, 'sidebar-remotes-ref-tree')).not.toBeNull();
      expect(host.findByTestId(root, 'sidebar-tags-ref-tree')).not.toBeNull();
      expect(host.findByTestId(root, 'branches-dirty-badge')).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'branches-last-fetch')!),
      ).toContain('Fetch');
      expect(host.findByTestId(root, 'remotes-tree-remote-origin')).not.toBeNull();
      expect(host.findByTestId(root, 'remotes-tree-remote-upstream')).not.toBeNull();
      expect(host.findByTestId(root, 'tags-tree-tag-v1.1.0')).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-ahead-count')!).trim(),
      ).toBe('↑2');
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-behind-count')!).trim(),
      ).toBe('↓1');
      expect(host.findByTestId(root, 'sync-diverged-badge')).not.toBeNull();

      // 折叠与展开 feat/ui 目录
      const uiFolder = host.findByTestId(root, 'branches-tree-folder-feat/ui')!;
      expect(host.findByTestId(root, 'branches-tree-branch-feat/ui/sidebar')).not.toBeNull();
      host.dispatchEvent(uiFolder, 'click');
      flushSync();
      expect(host.findByTestId(root, 'branches-tree-branch-feat/ui/sidebar')).toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'branches-tree-folder-feat/ui')!, 'click');
      flushSync();
      const sidebarBranchBtn = host.findByTestId(
        root,
        'branches-tree-branch-feat/ui/sidebar',
      )!;
      expect(sidebarBranchBtn).not.toBeNull();

      // 1) 单击分支：仅进入 History 浏览目标 ref（BrowseHistory），绝不调用 repo_checkout_ref 且 HEAD 保持 main
      host.dispatchEvent(sidebarBranchBtn, 'click');
      await flushAsyncTicks(12);
      const shellEl = findShellRoot(root);
      expect(shellEl.getAttribute('data-active-view')).toBe('history');
      expect(
        host.getTextContent(host.findByTestId(root, 'history-active-ref-pill')!),
      ).toContain('feat/ui/sidebar');
      expect(historyCalls.some((c) => c.refName === 'refs/heads/feat/ui/sidebar')).toBe(true);
      expect(checkoutCalls).toHaveLength(0);
      expect(repoStore.snapshot?.headBranch).toBe('main');

      // 2) 双击分支：显式调用 repo_checkout_ref(intent: 'Checkout') 并更新 HEAD
      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-feat/ui/sidebar')!,
        'dblclick',
      );
      await flushAsyncTicks(12);
      expect(checkoutCalls).toHaveLength(1);
      expect(checkoutCalls[0]).toMatchObject({
        repoId,
        targetRef: 'refs/heads/feat/ui/sidebar',
        intent: 'Checkout',
      });
      expect(repoStore.snapshot?.headBranch).toBe('feat/ui/sidebar');

      // 3) 右键菜单「Checkout」切换至 release/v1.1/rc1
      const rc1Btn = host.findByTestId(root, 'branches-tree-branch-release/v1.1/rc1')!;
      host.dispatchEvent(rc1Btn, 'contextmenu', { clientX: 60, clientY: 120 });
      flushSync();
      const menuCheckoutBtn = host.findByTestId(root, 'branch-context-action-checkout')!;
      expect(menuCheckoutBtn.disabled).toBe(false);
      host.dispatchEvent(menuCheckoutBtn, 'click');
      await flushAsyncTicks(12);
      expect(checkoutCalls).toHaveLength(2);
      expect(checkoutCalls[1]).toMatchObject({
        repoId,
        targetRef: 'refs/heads/release/v1.1/rc1',
        intent: 'Checkout',
      });
      expect(repoStore.snapshot?.headBranch).toBe('release/v1.1/rc1');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // b03 & b04: 历史分页/键盘连选/多父切换 + Amend 草稿保稿与提交联动
  // --------------------------------------------------------------------------
  it('b03 & b04: supports history pagination, keyboard selection, merge parent switching, and reversible Amend draft preservation', async () => {
    const repoId = 'repo-b03-b04';
    const mergeOid = makeOid(300);
    const parent1Oid = makeOid(299);
    const parent2Oid = makeOid(298);
    const rootOid = makeOid(297);

    const page1Entries: CommitSummaryEntry[] = [
      {
        oid: mergeOid,
        shortOid: mergeOid.slice(0, 7),
        subject: 'merge: integrate feat/ui into main',
        authorName: 'Alice',
        authorEmail: 'alice@turret.local',
        authorTimestampSec: 1_730_000_300,
        committerTimestampSec: 1_730_000_300,
        parentOids: [parent1Oid, parent2Oid],
        refBadges: ['HEAD -> main'],
        isHead: true,
        isMerge: true,
        isRoot: false,
      },
      {
        oid: parent1Oid,
        shortOid: parent1Oid.slice(0, 7),
        subject: 'feat: main side change',
        authorName: 'Alice',
        authorEmail: 'alice@turret.local',
        authorTimestampSec: 1_730_000_200,
        committerTimestampSec: 1_730_000_200,
        parentOids: [rootOid],
        refBadges: [],
        isHead: false,
        isMerge: false,
        isRoot: false,
      },
    ];
    const page2Entries: CommitSummaryEntry[] = [
      {
        oid: rootOid,
        shortOid: rootOid.slice(0, 7),
        subject: 'chore: initial root commit',
        authorName: 'Bob',
        authorEmail: 'bob@turret.local',
        authorTimestampSec: 1_730_000_100,
        committerTimestampSec: 1_730_000_100,
        parentOids: [],
        refBadges: ['tag: v1.0.0'],
        isHead: false,
        isMerge: false,
        isRoot: true,
      },
    ];

    let currentSnap = makeRepoSnapshot(repoId, {
      stateVersion: 5,
      indexVersion: 5,
      headBranch: 'main',
      headOid: mergeOid,
      allowedActions: {
        hasStagedChanges: false,
        canCommit: false,
        canStage: true,
        canUnstage: false,
        canContinueOperation: false,
        canSkipOperation: false,
        canAbortOperation: false,
        canCreateBranchAtHead: true,
      },
    });
    const currentRefs = makeRichRefsSnapshot(repoId, {
      stateVersion: 5,
      headOid: mergeOid,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: mergeOid,
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 0, behind: 0, diverged: false },
          remoteName: 'origin',
        },
      ],
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/main',
          shortName: 'origin/main',
          kind: 'RemoteBranch',
          targetOid: mergeOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
        },
      ],
    });

    const detailCalls: CommitDetailRequest[] = [];
    const commitCalls: Array<{ subject: string; body: string; amend: boolean }> = [];

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
        outcome: 'OpenedNew',
        windowLabel: 'main',
        repoId,
        canonicalWorktreePath: `/tmp/${repoId}`,
        canonicalGitDirPath: `/tmp/${repoId}/.git`,
        snapshot: currentSnap,
      }),
      [IPC_COMMANDS.REPO_LIST_REFS]: () => currentRefs,
      [IPC_COMMANDS.REPO_LIST_HISTORY]: (args): CommitHistoryPage => {
        const req = readRequestArg<CommitHistoryRequest>(args);
        if (req.cursor === null) {
          return {
            repoId,
            refName: req.refName,
            requestId: req.requestId,
            stateVersion: currentSnap.stateVersion,
            entries: page1Entries,
            nextCursor: {
              lastOid: parent1Oid,
              lastCommitterTimestampSec: 1_730_000_200,
              offset: 2,
            },
            hasMore: true,
          };
        }
        return {
          repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: currentSnap.stateVersion,
          entries: page2Entries,
          nextCursor: null,
          hasMore: false,
        };
      },
      [IPC_COMMANDS.REPO_GET_COMMIT_DETAIL]: (args): CommitDetailResponse => {
        const req = readRequestArg<CommitDetailRequest>(args);
        detailCalls.push(req);
        if (req.commitOid === mergeOid) {
          const activeParent = req.parentOid ?? parent1Oid;
          const fileForParent =
            activeParent === parent2Oid ? 'src/main-side.ts' : 'src/feature-side.ts';
          return {
            repoId,
            requestId: req.requestId,
            commitOid: mergeOid,
            selectedParentOid: activeParent,
            parentOids: [parent1Oid, parent2Oid],
            parents: [
              { oid: parent1Oid, shortOid: parent1Oid.slice(0, 7), subject: 'feat: main side' },
              { oid: parent2Oid, shortOid: parent2Oid.slice(0, 7), subject: 'feat: branch side' },
            ],
            subject: 'merge: integrate feat/ui into main',
            body: 'Merge body',
            authorName: 'Alice',
            authorEmail: 'alice@turret.local',
            authorTimestampSec: 1_730_000_300,
            committerName: 'Alice',
            committerEmail: 'alice@turret.local',
            committerTimestampSec: 1_730_000_300,
            refBadges: ['HEAD -> main'],
            files: [
              {
                repoPath: fileForParent,
                displayPath: fileForParent,
                oldPath: null,
                status: 'Added',
                additions: 10,
                deletions: 0,
              },
            ],
          };
        }
        return {
          repoId,
          requestId: req.requestId,
          commitOid: req.commitOid,
          selectedParentOid: req.commitOid === rootOid ? null : rootOid,
          parentOids: req.commitOid === rootOid ? [] : [rootOid],
          parents:
            req.commitOid === rootOid
              ? []
              : [{ oid: rootOid, shortOid: rootOid.slice(0, 7), subject: 'root' }],
          subject: req.commitOid === rootOid ? 'chore: initial root commit' : 'feat: main side change',
          body: '',
          authorName: 'Alice',
          authorEmail: 'alice@turret.local',
          authorTimestampSec: 1_730_000_200,
          committerName: 'Alice',
          committerEmail: 'alice@turret.local',
          committerTimestampSec: 1_730_000_200,
          refBadges: [],
          files: [
            {
              repoPath: 'README.md',
              displayPath: 'README.md',
              oldPath: null,
              status: 'Modified',
              additions: 3,
              deletions: 1,
            },
          ],
        };
      },
      [IPC_COMMANDS.REPO_GET_AMEND_BASELINE]: (): AmendBaselineResponse => ({
        repoId,
        stateVersion: currentSnap.stateVersion,
        indexVersion: currentSnap.indexVersion,
        headOid: mergeOid,
        parentOids: [parent1Oid, parent2Oid],
        subject: 'merge: integrate feat/ui into main',
        body: 'Original merge commit body',
        isRootCommit: false,
        isMergeCommit: true,
        isPushedToUpstream: true,
        upstreamRef: 'refs/remotes/origin/main',
        canAmendMessageOnly: true,
      }),
      [IPC_COMMANDS.REPO_COMMIT]: (args): RepoSnapshot => {
        const req = readRequestArg<{
          subject: string;
          body: string;
          amend: boolean;
        }>(args);
        commitCalls.push({
          subject: req.subject,
          body: req.body,
          amend: req.amend,
        });
        currentSnap = makeRepoSnapshot(repoId, {
          stateVersion: currentSnap.stateVersion + 1,
          indexVersion: currentSnap.indexVersion + 1,
          headOid: makeOid(301),
        });
        return currentSnap;
      },
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // --- b03：切换至 History，验证分页加载无重复、多父切换与键盘连选 ---
      const historyTab = host.findByTestId(root, 'shell-view-tab-history')!;
      host.dispatchEvent(historyTab, 'click');
      await flushAsyncTicks(16);

      expect(host.findAllByTestId(root, 'commit-list-row')).toHaveLength(2);
      expect(host.findByTestId(root, 'commit-parent-option-0')).not.toBeNull();
      expect(host.findByTestId(root, 'commit-parent-option-1')).not.toBeNull();
      expect(
        host.findByTestId(root, 'commit-file-row')!.getAttribute('data-repo-path'),
      ).toBe('src/feature-side.ts');

      // 切换合并提交 Parent 2 -> 重新请求详情并切换文件列表
      host.dispatchEvent(host.findByTestId(root, 'commit-parent-option-1')!, 'click');
      await flushAsyncTicks(14);
      expect(
        detailCalls.some(
          (c) => c.commitOid === mergeOid && c.parentOid === parent2Oid,
        ),
      ).toBe(true);
      expect(
        host.findByTestId(root, 'commit-file-row')!.getAttribute('data-repo-path'),
      ).toBe('src/main-side.ts');

      // 点击「加载更多提交」拉取第 2 页，验证总计 3 条零重复
      const loadMoreBtn = host.findByTestId(root, 'commit-list-load-more-btn')!;
      host.dispatchEvent(loadMoreBtn, 'click');
      await flushAsyncTicks(14);
      const allRows = host.findAllByTestId(root, 'commit-list-row');
      expect(allRows).toHaveLength(3);
      const uniqueOids = new Set(allRows.map((row) => row.getAttribute('data-commit-oid')));
      expect(uniqueOids.size).toBe(3);

      // 键盘 ArrowDown 连选切换提交并联动加载对应详情
      const viewport = host.findByTestId(root, 'commit-list-viewport')!;
      host.dispatchEvent(viewport, 'keydown', { key: 'ArrowDown' });
      await flushAsyncTicks(12);
      expect(detailCalls.some((c) => c.commitOid === parent1Oid)).toBe(true);

      // --- b04：切回 Working Copy，验证 Amend 勾选回填、取消勾选完整恢复用户原稿与仅改说明 Amend 提交 ---
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-working-copy')!, 'click');
      await flushAsyncTicks(10);

      const subjectInput = host.findByTestId(root, 'composer-subject-input')!;
      const bodyInput = host.findByTestId(root, 'composer-body-input')!;
      subjectInput.value = 'wip: keep original user draft';
      host.dispatchEvent(subjectInput, 'input');
      bodyInput.value = 'User draft body must survive amend toggle.';
      host.dispatchEvent(bodyInput, 'input');
      flushSync();

      const amendCheckbox = host.findByTestId(root, 'composer-amend-checkbox')!;
      amendCheckbox.checked = true;
      host.dispatchEvent(amendCheckbox, 'change');
      await flushAsyncTicks(14);

      expect(draftStore.amend).toBe(true);
      expect(draftStore.subject).toBe('merge: integrate feat/ui into main');
      expect(host.findByTestId(root, 'composer-amend-pushed-warning')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-amend-structure-note')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-amend-message-only-note')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-commit-button')!.disabled).toBe(false);

      // 取消勾选 Amend -> 原用户草稿完整可逆恢复
      amendCheckbox.checked = false;
      host.dispatchEvent(amendCheckbox, 'change');
      await flushAsyncTicks(10);
      expect(draftStore.amend).toBe(false);
      expect(draftStore.subject).toBe('wip: keep original user draft');
      expect(draftStore.body).toBe('User draft body must survive amend toggle.');

      // 再次勾选 Amend 并修改标题提交仅改说明 Amend
      amendCheckbox.checked = true;
      host.dispatchEvent(amendCheckbox, 'change');
      await flushAsyncTicks(14);
      const amendSubjectInput = host.findByTestId(root, 'composer-subject-input')!;
      amendSubjectInput.value = 'merge: integrate feat/ui (amended message)';
      host.dispatchEvent(amendSubjectInput, 'input');
      flushSync();

      const composerSlot = host.findByTestId(root, 'composer-slot')!;
      const composerForm = composerSlot.querySelector('form');
      expect(composerForm).not.toBeNull();
      host.dispatchEvent(composerForm!, 'submit');
      await flushAsyncTicks(14);

      expect(commitCalls).toHaveLength(1);
      expect(commitCalls[0]).toEqual({
        subject: 'merge: integrate feat/ui (amended message)',
        body: 'Original merge commit body',
        amend: true,
      });
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // b05 & b06: Sync (R2-P0-01) / Push (R2-P1-01 / R2-P1-03) / AuthWaiting / 取消 / 失败恢复 / R2-P2-01
  // --------------------------------------------------------------------------
  it('b05 & b06: enforces R2-P0-01 prune=false, R2-P1-01 unknown vs none upstream, R2-P1-03 nff+refreshFailed, AuthWaiting/cancel/error redaction, and R2-P2-01 channel init reset', async () => {
    const repoId = 'repo-b05-b06';
    let currentSnap = makeRepoSnapshot(repoId, {
      stateVersion: 2,
      headBranch: 'main',
      headOid: makeOid(50),
    });
    let currentRefs: RefTreeSnapshot | null = null;
    let refsLoadShouldFail = true;

    const fetchRequests: FetchRequest[] = [];
    const pullRequests: PullRequest[] = [];
    const pushRequests: PushRequest[] = [];
    const cancelActions: string[] = [];

    let fetchMode: 'normal' | 'deferred_auth_cancel' | 'auth_fail' = 'normal';
    let pushMode: 'normal' | 'nff_with_refresh_failed' = 'normal';
    let activeFetchDeferred: Deferred<SyncOperationResponse> | null = null;
    let activeFetchEmit: ((frame: SyncStreamFrame) => void) | null = null;

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
        outcome: 'OpenedNew',
        windowLabel: 'main',
        repoId,
        canonicalWorktreePath: `/tmp/${repoId}`,
        canonicalGitDirPath: `/tmp/${repoId}/.git`,
        snapshot: currentSnap,
      }),
      [IPC_COMMANDS.REPO_LIST_REFS]: () => {
        if (refsLoadShouldFail || currentRefs === null) {
          throw {
            code: 'IoError',
            message: 'temporary refs probe failure',
            retryable: true,
            details: null,
          } satisfies CommandError;
        }
        return currentRefs;
      },
      [IPC_COMMANDS.REPO_GET_SNAPSHOT]: () => currentSnap,
      [IPC_COMMANDS.REPO_FETCH]: (args) => {
        const req = readRequestArg<FetchRequest>(args);
        fetchRequests.push(req);
        if (fetchMode === 'deferred_auth_cancel') {
          activeFetchEmit = readEventChannelOnMessage(args);
          activeFetchDeferred = createDeferred<SyncOperationResponse>();
          return activeFetchDeferred.promise;
        }
        if (fetchMode === 'auth_fail') {
          throw {
            code: 'AuthFailed',
            message: 'Authentication failed Bearer secret_ui_token_9991',
            retryable: false,
            details: null,
          } satisfies CommandError;
        }
        currentSnap = {
          ...currentSnap,
          stateVersion: currentSnap.stateVersion + 1,
          headBranch: 'main',
          headOid: makeOid(50),
        };
        const nextRefs = makeRichRefsSnapshot(repoId, {
          stateVersion: currentSnap.stateVersion,
          headRef: 'refs/heads/main',
          headOid: makeOid(50),
          localBranches: [
            {
              fullName: 'refs/heads/main',
              shortName: 'main',
              kind: 'LocalBranch',
              targetOid: makeOid(50),
              isHead: true,
              upstreamFullName: 'refs/remotes/origin/main',
              aheadBehind: { ahead: 1, behind: 1, diverged: true },
              remoteName: 'origin',
            },
          ],
        });
        currentRefs = nextRefs;
        refsLoadShouldFail = false;
        const resp: SyncOperationResponse = {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: nextRefs,
          hasConflicts: false,
          rejectedNonFastForward: false,
          diagnosticOutput: 'From origin',
        };
        return resp;
      },
      [IPC_COMMANDS.REPO_PULL]: (args): SyncOperationResponse => {
        const req = readRequestArg<PullRequest>(args);
        pullRequests.push(req);
        currentSnap = {
          ...currentSnap,
          stateVersion: currentSnap.stateVersion + 1,
          headBranch: 'main',
          headOid: makeOid(51),
        };
        const nextRefs = makeRichRefsSnapshot(repoId, {
          stateVersion: currentSnap.stateVersion,
          headRef: 'refs/heads/main',
          headOid: makeOid(51),
          localBranches: [
            {
              fullName: 'refs/heads/main',
              shortName: 'main',
              kind: 'LocalBranch',
              targetOid: makeOid(51),
              isHead: true,
              upstreamFullName: 'refs/remotes/origin/main',
              aheadBehind: { ahead: 1, behind: 0, diverged: false },
              remoteName: 'origin',
            },
          ],
        });
        currentRefs = nextRefs;
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: nextRefs,
          hasConflicts: false,
          rejectedNonFastForward: false,
          diagnosticOutput: `Pulled via ${req.strategy}`,
        };
      },
      [IPC_COMMANDS.REPO_PUSH]: (args): SyncOperationResponse => {
        const req = readRequestArg<PushRequest>(args);
        pushRequests.push(req);
        currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
        const nextRefs: RefTreeSnapshot =
          currentRefs !== null
            ? {
                ...currentRefs,
                stateVersion: currentSnap.stateVersion,
                headRef:
                  currentSnap.headBranch !== null
                    ? `refs/heads/${currentSnap.headBranch}`
                    : null,
                headOid: currentSnap.headOid,
              }
            : makeRichRefsSnapshot(repoId, {
                stateVersion: currentSnap.stateVersion,
                headRef:
                  currentSnap.headBranch !== null
                    ? `refs/heads/${currentSnap.headBranch}`
                    : null,
                headOid: currentSnap.headOid,
              });
        if (pushMode === 'nff_with_refresh_failed') {
          return {
            operationId: req.operationId,
            snapshot: currentSnap,
            refs: nextRefs,
            hasConflicts: false,
            rejectedNonFastForward: true,
            diagnosticOutput: '! [rejected] main -> main (non-fast-forward)',
            refreshFailed: true,
            refreshError: 'index.lock busy after push',
          };
        }
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: nextRefs,
          hasConflicts: false,
          rejectedNonFastForward: false,
          diagnosticOutput: 'Everything up-to-date',
        };
      },
      [IPC_COMMANDS.ACTION_DISPATCH]: (args) => {
        const actionId = readActionDispatchId(args);
        if (actionId.startsWith('operation.cancel:')) {
          cancelActions.push(actionId);
        }
        if (actionId === 'ai.secret.status') {
          return {
            configured: false,
            confirmedConfigVersion: 0,
            activeConfigVersion: null,
            hasBoundEndpoint: false,
            boundEndpointFingerprint: null,
            endpointBindingRequired: false,
          };
        }
        return null;
      },
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 1) R2-P1-01：refs 加载失败时上游三态必为 'unknown'，绝不自动升级为 Publish
      expect(deriveRepoUpstreamStatus(currentSnap, null)).toBe('unknown');
      const pushBtnUnknown = host.findByTestId(root, 'toolbar-push-btn')!;
      expect(pushBtnUnknown.getAttribute('data-upstream-status')).toBe('unknown');
      expect(pushBtnUnknown.getAttribute('data-push-mode')).toBe('push');
      expect(
        host.getTextContent(host.findByTestId(root, 'push-btn-label')!).trim(),
      ).toBe('Push');

      host.dispatchEvent(pushBtnUnknown, 'click');
      await flushAsyncTicks(12);
      expect(pushRequests).toHaveLength(1);
      expect(pushRequests[0].remoteName).toBeNull();
      expect(pushRequests[0].publish).toBe(false);
      expect(pushRequests[0].setUpstream).toBe(false);

      // 2) R2-P0-01：普通 Fetch 恒传 prune: false（并顺带拉取配置好上游的 refs）
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(fetchRequests).toHaveLength(1);
      expect(fetchRequests[0].prune).toBe(false);
      expect(fetchRequests[0].authMode).toBe('foregroundInteractive');

      // 3) Pull Merge 与切换策略后 Pull Rebase（C-R1-P1-01：普通 Pull 恒传 remoteName: null, branchName: null）
      host.dispatchEvent(host.findByTestId(root, 'sync-pull-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(pullRequests).toHaveLength(1);
      expect(pullRequests[0].strategy).toBe('merge');
      expect(pullRequests[0].remoteName).toBeNull();
      expect(pullRequests[0].branchName).toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'sync-pull-strategy-toggle')!, 'click');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'sync-pull-strategy-rebase')!, 'click');
      flushSync();
      expect(
        host.findByTestId(root, 'sync-pull-btn')!.getAttribute('data-pull-strategy'),
      ).toBe('rebase');

      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'sync-pull-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(pullRequests).toHaveLength(2);
      expect(pullRequests[1].strategy).toBe('rebase');
      expect(pullRequests[1].remoteName).toBeNull();
      expect(pullRequests[1].branchName).toBeNull();

      // 4) 非快进拒推 + R2-P1-03（叠加 refreshFailed: true 绝不误报“写入已成功”，且绝无强推入口）
      pushMode = 'nff_with_refresh_failed';
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(14);

      const nffNotice = host.findByTestId(root, 'push-non-fast-forward-notice');
      expect(nffNotice).not.toBeNull();
      expect(host.findByTestId(root, 'push-pull-first-btn')).not.toBeNull();
      const shellText = host.getTextContent(root);
      expect(shellText).not.toContain('写入已成功');
      expect(shellText).toContain('非快进');
      expect(shellText).not.toContain('--force');

      // 同步断言 Pull 冲突 + refreshFailed=true 同样走 conflict 终态且绝不报成功
      const conflictOutcome = classifySyncOperationOutcome({
        kind: 'pull',
        title: 'Git Pull (Merge)',
        response: {
          operationId: 'op-pull-conflict-rf',
          snapshot: makeRepoSnapshot(repoId, {
            operationKind: 'Merging',
            conflictCount: 1,
            conflictedPaths: ['shared.txt'],
          }),
          refs: currentRefs!,
          hasConflicts: true,
          rejectedNonFastForward: false,
          diagnosticOutput: 'CONFLICT (content): Merge conflict in shared.txt',
          refreshFailed: true,
          refreshError: 'index busy',
        },
        safeRefreshError: 'index busy',
      });
      expect(conflictOutcome.businessOutcome).toBe('conflict');
      expect(conflictOutcome.shouldSwitchToWorkingCopy).toBe(true);
      expect(conflictOutcome.markActivityAsFailed).toBe(true);
      expect(conflictOutcome.noticeText).not.toContain('写入已成功');

      // 5) R2-P1-01 & Codex §6.2 ④：严格事务一致（同 stateVersion + headRef + headOid + targetOid）且明确无上游 ('none') 时进入显式 Publish 模式
      pushMode = 'normal';
      const publishHeadOid = makeOid(52);
      currentSnap = {
        ...currentSnap,
        stateVersion: currentSnap.stateVersion + 1,
        headBranch: 'main',
        headOid: publishHeadOid,
      };
      currentRefs = makeRichRefsSnapshot(repoId, {
        stateVersion: currentSnap.stateVersion,
        headRef: 'refs/heads/main',
        headOid: publishHeadOid,
        localBranches: [
          {
            fullName: 'refs/heads/main',
            shortName: 'main',
            kind: 'LocalBranch',
            targetOid: publishHeadOid,
            isHead: true,
            upstreamFullName: null,
            aheadBehind: null,
            remoteName: null,
          },
        ],
      });
      // 通过 Refresh 触发 snapshots + refs 更新至严格一致的无上游状态
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-refresh')!, 'click');
      await flushAsyncTicks(14);
      const publishBtn = host.findByTestId(root, 'toolbar-push-btn')!;
      expect(publishBtn.getAttribute('data-upstream-status')).toBe('none');
      expect(publishBtn.getAttribute('data-push-mode')).toBe('publish');
      expect(
        host.getTextContent(host.findByTestId(root, 'push-btn-label')!).trim(),
      ).toBe('Publish');

      await sleepMs(95);
      host.dispatchEvent(publishBtn, 'click');
      await flushAsyncTicks(12);
      const latestPush = pushRequests[pushRequests.length - 1];
      expect(latestPush.remoteName).toBeNull();
      expect(latestPush.publish).toBe(true);
      expect(latestPush.setUpstream).toBe(true);

      // 6) AuthWaiting 等待提示、进度、取消链路与失败脱敏恢复
      fetchMode = 'deferred_auth_cancel';
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(8);

      const runningFetchOpId = fetchRequests[fetchRequests.length - 1].operationId;
      expect(activeFetchEmit).not.toBeNull();
      activeFetchEmit!({
        kind: 'progress',
        operationId: runningFetchOpId,
        seq: 1,
        phase: 'Fetching',
        percent: 42,
        message: 'Receiving objects',
      });
      flushSync();
      expect(
        host.getTextContent(host.findByTestId(root, 'sync-progress-percent')!).trim(),
      ).toBe('42%');

      activeFetchEmit!({
        kind: 'authWaiting',
        operationId: runningFetchOpId,
        seq: 2,
        promptHint: 'Waiting for SSH key passphrase',
      });
      flushSync();
      expect(
        host.findByTestId(root, 'sync-progress-region')!.getAttribute('data-auth-waiting'),
      ).toBe('true');
      expect(host.findByTestId(root, 'sync-auth-waiting')).not.toBeNull();

      // 点击取消按钮发送 operation.cancel:<operationId>
      host.dispatchEvent(host.findByTestId(root, 'sync-cancel-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(cancelActions).toContain(`operation.cancel:${runningFetchOpId}`);

      activeFetchDeferred!.reject({
        code: 'Cancelled',
        message: 'Fetch cancelled by user',
        retryable: false,
        details: null,
      } satisfies CommandError);
      await flushAsyncTicks(14);
      expect(
        host.findByTestId(root, 'toolbar-sync-root')!.getAttribute('data-sync-active'),
      ).toBe('false');
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(false);

      // 失败后脱敏展示并可关闭恢复
      fetchMode = 'auth_fail';
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(14);
      const errBanner = host.findByTestId(root, 'sync-error-banner');
      expect(errBanner).not.toBeNull();
      expect(errBanner!.getAttribute('data-error-code')).toBe('AuthFailed');
      expect(host.getTextContent(errBanner!)).not.toContain('secret_ui_token_9991');
      host.dispatchEvent(host.findByTestId(root, 'sync-error-dismiss')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'sync-error-banner')).toBeNull();

      // 7) R2-P2-01：通道初始化抛错时，正确复位忙碌态与活动任务，绝不永久锁死工具栏
      fetchMode = 'normal';
      const fetchCountBeforeChannelFail = fetchRequests.length;
      await sleepMs(95);
      Object.defineProperty(window, '__TAURI_INTERNALS__', {
        configurable: true,
        writable: true,
        value: {
          transformCallback() {
            throw new Error('Simulated Tauri channel initialization failure');
          },
        },
      });
      try {
        host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
        // 动态加载 @tauri-apps/api/core 通道构造后等待错误收口与忙碌态复位（避免删除 __TAURI_INTERNALS__ 抢跑）
        for (let attempt = 0; attempt < 25; attempt += 1) {
          await flushAsyncTicks(6);
          if (!repoStore.isBusy && host.findByTestId(root, 'sync-error-banner') !== null) {
            break;
          }
          await sleepMs(10);
        }
      } finally {
        Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
      }

      expect(fetchRequests.length).toBe(fetchCountBeforeChannelFail);
      expect(repoStore.isBusy).toBe(false);
      expect(
        host.findByTestId(root, 'toolbar-sync-root')!.getAttribute('data-sync-active'),
      ).toBe('false');
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'sync-error-banner')).not.toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // b07: Branch 下拉/新建对话框、右键菜单 6 项与 HEAD 禁用原因、轻量分支操作对话框与 RepoConflict 切回 Working Copy
  // --------------------------------------------------------------------------
  it('b07: validates Branch dropdown/create dialog, 6 context menu items with HEAD guards, branch-op-dialog CRUD, and RepoConflict takeover back to Working Copy', async () => {
    const repoId = 'repo-b07';
    let currentSnap = makeRepoSnapshot(repoId, {
      stateVersion: 10,
      headBranch: 'main',
      headOid: makeOid(70),
    });
    let currentRefs = makeRichRefsSnapshot(repoId, {
      stateVersion: 10,
      headRef: 'refs/heads/main',
      headOid: makeOid(70),
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: makeOid(70),
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 0, behind: 0, diverged: false },
          remoteName: 'origin',
        },
        {
          fullName: 'refs/heads/feat/dev',
          shortName: 'feat/dev',
          kind: 'LocalBranch',
          targetOid: makeOid(71),
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
        {
          fullName: 'refs/heads/feat/topic',
          shortName: 'feat/topic',
          kind: 'LocalBranch',
          targetOid: makeOid(72),
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
    });

    const createCalls: BranchCreateRequest[] = [];
    const renameCalls: BranchRenameRequest[] = [];
    const deleteCalls: BranchDeleteRequest[] = [];
    const checkoutCalls: CheckoutRefRequest[] = [];
    const mergeCalls: MergeBranchRequest[] = [];
    const rebaseCalls: RebaseBranchRequest[] = [];

    let rebaseAttempt = 0;

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
        outcome: 'OpenedNew',
        windowLabel: 'main',
        repoId,
        canonicalWorktreePath: `/tmp/${repoId}`,
        canonicalGitDirPath: `/tmp/${repoId}/.git`,
        snapshot: currentSnap,
      }),
      [IPC_COMMANDS.REPO_LIST_REFS]: () => currentRefs,
      [IPC_COMMANDS.REPO_GET_SNAPSHOT]: () => currentSnap,
      [IPC_COMMANDS.REPO_LIST_HISTORY]: (args): CommitHistoryPage => {
        const req = readRequestArg<CommitHistoryRequest>(args);
        return {
          repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: currentSnap.stateVersion,
          entries: [],
          nextCursor: null,
          hasMore: false,
        };
      },
      [IPC_COMMANDS.REPO_BRANCH_CREATE]: (args): BranchOperationResponse => {
        const req = readRequestArg<BranchCreateRequest>(args);
        createCalls.push(req);
        const nextVer = currentSnap.stateVersion + 1;
        const newEntry: RefEntry = {
          fullName: `refs/heads/${req.name}`,
          shortName: req.name,
          kind: 'LocalBranch',
          targetOid: makeOid(75),
          isHead: req.checkoutAfterCreate,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        };
        currentSnap = makeRepoSnapshot(repoId, {
          stateVersion: nextVer,
          headBranch: req.checkoutAfterCreate ? req.name : currentSnap.headBranch,
          headOid: req.checkoutAfterCreate ? makeOid(75) : currentSnap.headOid,
        });
        currentRefs = {
          ...currentRefs,
          stateVersion: nextVer,
          headRef: req.checkoutAfterCreate ? `refs/heads/${req.name}` : currentRefs.headRef,
          headOid: req.checkoutAfterCreate ? makeOid(75) : currentRefs.headOid,
          localBranches: [
            ...currentRefs.localBranches.map((b) => ({
              ...b,
              isHead: req.checkoutAfterCreate ? false : b.isHead,
            })),
            newEntry,
          ],
        };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: currentRefs,
        };
      },
      [IPC_COMMANDS.REPO_CHECKOUT_REF]: (args): BranchOperationResponse => {
        const req = readRequestArg<CheckoutRefRequest>(args);
        checkoutCalls.push(req);
        const nextShort = req.targetRef.startsWith('refs/heads/')
          ? req.targetRef.slice('refs/heads/'.length)
          : req.targetRef;
        const matchedLocal = currentRefs.localBranches.find((b) => b.shortName === nextShort);
        const isLocal = matchedLocal !== undefined;
        const targetOid = matchedLocal?.targetOid ?? makeOid(76);
        const nextVer = currentSnap.stateVersion + 1;
        currentSnap = makeRepoSnapshot(repoId, {
          stateVersion: nextVer,
          headKind: isLocal ? 'Normal' : 'Detached',
          headBranch: isLocal ? nextShort : null,
          headOid: targetOid,
        });
        currentRefs = {
          ...currentRefs,
          stateVersion: nextVer,
          headRef: isLocal ? `refs/heads/${nextShort}` : null,
          headOid: targetOid,
          localBranches: currentRefs.localBranches.map((b) => ({
            ...b,
            isHead: isLocal && b.shortName === nextShort,
          })),
        };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: currentRefs,
        };
      },
      [IPC_COMMANDS.REPO_BRANCH_RENAME]: (args): BranchOperationResponse => {
        const req = readRequestArg<BranchRenameRequest>(args);
        renameCalls.push(req);
        const oldShort = req.oldName.startsWith('refs/heads/')
          ? req.oldName.slice('refs/heads/'.length)
          : req.oldName;
        const nextVer = currentSnap.stateVersion + 1;
        currentSnap = {
          ...currentSnap,
          stateVersion: nextVer,
          headBranch:
            currentSnap.headBranch === oldShort ? req.newName : currentSnap.headBranch,
        };
        currentRefs = {
          ...currentRefs,
          stateVersion: nextVer,
          headRef:
            currentRefs.headRef === `refs/heads/${oldShort}`
              ? `refs/heads/${req.newName}`
              : currentRefs.headRef,
          localBranches: currentRefs.localBranches.map((b) =>
            b.shortName === oldShort
              ? { ...b, shortName: req.newName, fullName: `refs/heads/${req.newName}` }
              : b,
          ),
        };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: currentRefs,
        };
      },
      [IPC_COMMANDS.REPO_BRANCH_DELETE]: (args): BranchOperationResponse => {
        const req = readRequestArg<BranchDeleteRequest>(args);
        deleteCalls.push(req);
        const nextVer = currentSnap.stateVersion + 1;
        currentSnap = { ...currentSnap, stateVersion: nextVer };
        currentRefs = {
          ...currentRefs,
          stateVersion: nextVer,
          localBranches: currentRefs.localBranches.filter(
            (b) => b.shortName !== req.name && b.fullName !== req.name,
          ),
        };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: currentRefs,
        };
      },
      [IPC_COMMANDS.REPO_MERGE_BRANCH]: (args) => {
        const req = readRequestArg<MergeBranchRequest>(args);
        mergeCalls.push(req);
        // 模拟标准后端冲突返回 Err(AppErrorCode::RepoConflict) 且重扫后快照进入 Merging 冲突态
        currentSnap = makeRepoSnapshot(repoId, {
          stateVersion: currentSnap.stateVersion + 1,
          headBranch: currentSnap.headBranch,
          operationKind: 'Merging',
          conflictCount: 1,
          conflictedPaths: ['shared.txt'],
          allowedActions: {
            hasStagedChanges: false,
            canCommit: false,
            canStage: true,
            canUnstage: false,
            canContinueOperation: false,
            canSkipOperation: false,
            canAbortOperation: true,
            canCreateBranchAtHead: false,
          },
        });
        currentRefs = { ...currentRefs, stateVersion: currentSnap.stateVersion };
        throw {
          code: 'RepoConflict',
          message: 'Merge conflict in shared.txt',
          retryable: false,
          details: {
            reason: 'merge_conflict',
            operationKind: 'Merging',
            conflictCount: 1,
            conflictedPaths: ['shared.txt'],
          },
        } satisfies CommandError;
      },
      [IPC_COMMANDS.REPO_REBASE_BRANCH]: (args) => {
        const req = readRequestArg<RebaseBranchRequest>(args);
        rebaseCalls.push(req);
        rebaseAttempt += 1;
        if (rebaseAttempt === 1) {
          // 第一次：脏工作区会被覆盖 -> 原字节保留、不切冲突态、在对话框内展示 RepoConflict 错误
          throw {
            code: 'RepoConflict',
            message: 'Your local changes would be overwritten by rebase',
            retryable: false,
            details: {
              reason: 'local_changes_would_be_overwritten',
            },
          } satisfies CommandError;
        }
        // 第二次：真实 Rebase 冲突 -> 切回 Working Copy 并交由 StatusBanner 接管
        currentSnap = makeRepoSnapshot(repoId, {
          stateVersion: currentSnap.stateVersion + 1,
          headBranch: currentSnap.headBranch,
          operationKind: 'Rebasing',
          operationStep: 1,
          operationTotal: 1,
          conflictCount: 1,
          conflictedPaths: ['shared.txt'],
          allowedActions: {
            hasStagedChanges: false,
            canCommit: false,
            canStage: true,
            canUnstage: false,
            canContinueOperation: false,
            canSkipOperation: true,
            canAbortOperation: true,
            canCreateBranchAtHead: false,
          },
        });
        currentRefs = { ...currentRefs, stateVersion: currentSnap.stateVersion };
        throw {
          code: 'RepoConflict',
          message: 'Rebase conflict in shared.txt',
          retryable: false,
          details: {
            reason: 'rebase_conflict',
            operationKind: 'Rebasing',
            conflictCount: 1,
            conflictedPaths: ['shared.txt'],
          },
        } satisfies CommandError;
      },
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 1) 工具栏 Branch 下拉切换分支 feat/dev
      const triggerBtn = host.findByTestId(root, 'toolbar-branch-trigger')!;
      host.dispatchEvent(triggerBtn, 'click');
      flushSync();
      expect(host.findByTestId(root, 'toolbar-branch-item-main')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-item-feat/dev')!, 'click');
      await flushAsyncTicks(12);
      expect(checkoutCalls).toHaveLength(1);
      expect(checkoutCalls[0].targetRef).toBe('refs/heads/feat/dev');
      expect(repoStore.snapshot?.headBranch).toBe('feat/dev');

      // 2) New Branch 对话框：非法名称校验 + Escape 关闭 + 重开选起点与取消自动检出 + Enter 提交
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-trigger')!, 'click');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-new-entry')!, 'click');
      flushSync();

      const newNameInput = host.findByTestId(root, 'new-branch-name-input')!;
      newNameInput.value = '-invalid-branch';
      host.dispatchEvent(newNameInput, 'input');
      flushSync();
      expect(host.findByTestId(root, 'new-branch-name-error')).not.toBeNull();
      expect(host.findByTestId(root, 'new-branch-submit-btn')!.disabled).toBe(true);

      host.dispatchEvent(newNameInput, 'keydown', { key: 'Escape' });
      flushSync();
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-trigger')!, 'click');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-new-entry')!, 'click');
      flushSync();

      const newNameInput2 = host.findByTestId(root, 'new-branch-name-input')!;
      const startSelect = host.findByTestId(root, 'new-branch-start-point-select')!;
      const checkoutBox = host.findByTestId(root, 'new-branch-checkout-checkbox')!;
      newNameInput2.value = 'feat/created-ui';
      host.dispatchEvent(newNameInput2, 'input');
      startSelect.value = 'refs/heads/main';
      host.dispatchEvent(startSelect, 'change');
      checkoutBox.checked = false;
      host.dispatchEvent(checkoutBox, 'change');
      flushSync();
      host.dispatchEvent(newNameInput2, 'keydown', { key: 'Enter' });
      await flushAsyncTicks(12);

      expect(createCalls).toHaveLength(1);
      expect(createCalls[0]).toMatchObject({
        repoId,
        name: 'feat/created-ui',
        startPoint: 'refs/heads/main',
        checkoutAfterCreate: false,
      });
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();

      // 3) 右键当前 HEAD 分支 feat/dev：验证全部 6 项真实 testid 与当前 HEAD 禁用原因
      const headNode = host.findByTestId(root, 'branches-tree-branch-feat/dev')!;
      host.dispatchEvent(headNode, 'contextmenu', { clientX: 50, clientY: 90 });
      flushSync();
      for (const actionId of [
        'checkout',
        'new_branch_from',
        'rename',
        'delete',
        'merge_into_current',
        'rebase_current_onto',
      ] as const) {
        expect(
          host.findByTestId(root, `branch-context-action-${actionId}`),
          `missing branch context menu item ${actionId}`,
        ).not.toBeNull();
      }
      expect(host.findByTestId(root, 'branch-context-action-checkout')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'branch-context-reason-checkout')).not.toBeNull();
      expect(host.findByTestId(root, 'branch-context-action-delete')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'branch-context-reason-delete')).not.toBeNull();
      expect(host.findByTestId(root, 'branch-context-action-merge_into_current')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'branch-context-action-rebase_current_onto')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'branch-context-action-new_branch_from')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'branch-context-action-rename')!.disabled).toBe(false);

      // 点击 New Branch from… 预填完整引用起点 refs/heads/feat/dev 打开新建对话框，随后 Escape 关闭（C-R1-P1-02）
      host.dispatchEvent(host.findByTestId(root, 'branch-context-action-new_branch_from')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
      expect(host.findByTestId(root, 'new-branch-start-point-select')!.value).toBe(
        'refs/heads/feat/dev',
      );
      host.dispatchEvent(host.findByTestId(root, 'new-branch-close-btn')!, 'click');
      flushSync();

      // 4) 轻量分支操作对话框：Rename（先验非法名，再重命名 feat/created-ui -> feat/renamed-ui）
      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-feat/created-ui')!,
        'contextmenu',
        { clientX: 50, clientY: 110 },
      );
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-context-action-rename')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'branch-op-dialog')!.getAttribute('data-op-kind')).toBe('rename');
      const renameInput = host.findByTestId(root, 'branch-op-rename-input')!;
      renameInput.value = '-bad-rename';
      host.dispatchEvent(renameInput, 'input');
      flushSync();
      expect(host.findByTestId(root, 'branch-op-rename-error')).not.toBeNull();
      expect(host.findByTestId(root, 'branch-op-confirm-btn')!.disabled).toBe(true);

      renameInput.value = 'feat/renamed-ui';
      host.dispatchEvent(renameInput, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(12);
      expect(renameCalls).toHaveLength(1);
      expect(renameCalls[0]).toMatchObject({
        repoId,
        oldName: 'feat/created-ui',
        newName: 'feat/renamed-ui',
      });
      expect(host.findByTestId(root, 'branch-op-dialog')).toBeNull();

      // 5) 轻量分支操作对话框：Delete（勾选 -D force=true 删除 feat/renamed-ui，并携带冻结完整引用与 expectedOid，C-R1-P0-02）
      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-feat/renamed-ui')!,
        'contextmenu',
        { clientX: 50, clientY: 120 },
      );
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-context-action-delete')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'branch-op-dialog')!.getAttribute('data-op-kind')).toBe('delete');
      expect(
        host.getTextContent(host.findByTestId(root, 'branch-op-delete-expected-oid')!).trim(),
      ).toBe(makeOid(75).slice(0, 7));
      const forceBox = host.findByTestId(root, 'branch-op-delete-force-checkbox')!;
      forceBox.checked = true;
      host.dispatchEvent(forceBox, 'change');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(12);
      expect(deleteCalls).toHaveLength(1);
      expect(deleteCalls[0]).toMatchObject({
        repoId,
        name: 'refs/heads/feat/renamed-ui',
        expectedOid: makeOid(75),
        force: true,
      });

      // 6) 轻量分支操作对话框：Merge（先切 History，勾选 --no-ff，传完整引用，遇 RepoConflict 强制切回 Working Copy 并展示状态横幅）
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(10);
      const shellEl = findShellRoot(root);
      expect(shellEl.getAttribute('data-active-view')).toBe('history');

      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-feat/topic')!,
        'contextmenu',
        { clientX: 50, clientY: 130 },
      );
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-context-action-merge_into_current')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'branch-op-dialog')!.getAttribute('data-op-kind')).toBe('merge');
      const noffBox = host.findByTestId(root, 'branch-op-merge-noff-checkbox')!;
      noffBox.checked = true;
      host.dispatchEvent(noffBox, 'change');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(14);

      expect(mergeCalls).toHaveLength(1);
      expect(mergeCalls[0]).toMatchObject({
        repoId,
        sourceRef: 'refs/heads/feat/topic',
        noFastForward: true,
      });
      expect(host.findByTestId(root, 'branch-op-dialog')).toBeNull();
      expect(shellEl.getAttribute('data-active-view')).toBe('working_copy');
      expect(host.findByTestId(root, 'status-banner-action-abort')).not.toBeNull();

      // 7) 轻量分支操作对话框：Rebase（恢复干净态后，先验脏工作区 RepoConflict 留对话框报错，再验真实变基冲突切回 Working Copy）
      currentSnap = makeRepoSnapshot(repoId, {
        stateVersion: currentSnap.stateVersion + 1,
        headBranch: 'feat/dev',
        headOid: makeOid(71),
        operationKind: 'None',
        conflictCount: 0,
        conflictedPaths: [],
      });
      currentRefs = {
        ...currentRefs,
        stateVersion: currentSnap.stateVersion,
        headRef: 'refs/heads/feat/dev',
        headOid: makeOid(71),
      };
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-refresh')!, 'click');
      await flushAsyncTicks(12);
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(10);

      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-main')!,
        'contextmenu',
        { clientX: 50, clientY: 130 },
      );
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-context-action-rebase_current_onto')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'branch-op-dialog')!.getAttribute('data-op-kind')).toBe('rebase');

      // 第一次提交：脏工作区被保护 -> 对话框内呈现 RepoConflict，不误入冲突态
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(14);
      expect(rebaseCalls).toHaveLength(1);
      expect(rebaseCalls[0].ontoRef).toBe('refs/heads/main');
      const rebaseDialogErr = host.findByTestId(root, 'branch-op-dialog-error');
      expect(rebaseDialogErr).not.toBeNull();
      expect(rebaseDialogErr!.getAttribute('data-error-code')).toBe('RepoConflict');

      // 第二次提交：真实变基冲突 -> 关闭对话框、切回 Working Copy 并展示冲突横幅
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(14);
      expect(rebaseCalls).toHaveLength(2);
      expect(rebaseCalls[1].ontoRef).toBe('refs/heads/main');
      expect(host.findByTestId(root, 'branch-op-dialog')).toBeNull();
      expect(shellEl.getAttribute('data-active-view')).toBe('working_copy');
      expect(host.findByTestId(root, 'status-banner-action-abort')).not.toBeNull();

      // 8) Checkout 轻量对话框（via 原生菜单 branch.checkout）
      currentSnap = makeRepoSnapshot(repoId, {
        stateVersion: currentSnap.stateVersion + 1,
        headBranch: 'feat/dev',
        headOid: makeOid(71),
        operationKind: 'None',
        conflictCount: 0,
        conflictedPaths: [],
      });
      currentRefs = {
        ...currentRefs,
        stateVersion: currentSnap.stateVersion,
        headRef: 'refs/heads/feat/dev',
        headOid: makeOid(71),
      };
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-refresh')!, 'click');
      await flushAsyncTicks(12);

      const epoch = repoStore.selectionGeneration;
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentSnap.stateVersion,
        seq: 701,
        payload: {
          actionId: 'branch.checkout',
          repoId,
          invocationId: 'inv-b07-checkout-dialog',
          windowLabel: 'main',
          selectionEpoch: epoch,
        },
      });
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'branch-op-dialog')!.getAttribute('data-op-kind')).toBe(
        'checkout',
      );
      const checkoutInput = host.findByTestId(root, 'branch-op-checkout-input')!;
      checkoutInput.value = 'v1.1.0';
      host.dispatchEvent(checkoutInput, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(12);
      expect(
        checkoutCalls.some(
          (c) =>
            c.targetRef === 'refs/tags/v1.1.0' &&
            c.intent === 'Checkout' &&
            c.expectedTargetOid === makeOid(30),
        ),
      ).toBe(true);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // 统一菜单与工具栏动作（5 项核心 11C 动作单次触发防双触发 + 文本输入焦点保护）
  // --------------------------------------------------------------------------
  it('unified actions: executes branch.new, branch.checkout, remote.fetch, remote.pull, remote.push strictly once across native menu/toolbar/shortcuts and blocks shortcuts during text input focus', async () => {
    const repoId = 'repo-unified-actions';
    let currentSnap = makeRepoSnapshot(repoId, {
      stateVersion: 2,
      headBranch: 'main',
      headOid: makeOid(90),
    });
    const baseRefs = makeRichRefsSnapshot(repoId, {
      stateVersion: 2,
      headRef: 'refs/heads/main',
      headOid: makeOid(90),
    });
    const currentRefs: RefTreeSnapshot = {
      ...baseRefs,
      localBranches: baseRefs.localBranches.map((b) =>
        b.shortName === 'main' ? { ...b, targetOid: makeOid(90) } : b,
      ),
    };

    let fetchCount = 0;
    let pullCount = 0;
    let pushCount = 0;

    const { transport, capturedCalls } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
        outcome: 'OpenedNew',
        windowLabel: 'main',
        repoId,
        canonicalWorktreePath: `/tmp/${repoId}`,
        canonicalGitDirPath: `/tmp/${repoId}/.git`,
        snapshot: currentSnap,
      }),
      [IPC_COMMANDS.REPO_LIST_REFS]: () => currentRefs,
      [IPC_COMMANDS.REPO_FETCH]: (args): SyncOperationResponse => {
        const req = readRequestArg<FetchRequest>(args);
        fetchCount += 1;
        expect(req.prune).toBe(false);
        currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: { ...currentRefs, stateVersion: currentSnap.stateVersion },
          hasConflicts: false,
          rejectedNonFastForward: false,
          diagnosticOutput: '',
        };
      },
      [IPC_COMMANDS.REPO_PULL]: (args): SyncOperationResponse => {
        const req = readRequestArg<PullRequest>(args);
        pullCount += 1;
        currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: { ...currentRefs, stateVersion: currentSnap.stateVersion },
          hasConflicts: false,
          rejectedNonFastForward: false,
          diagnosticOutput: '',
        };
      },
      [IPC_COMMANDS.REPO_PUSH]: (args): SyncOperationResponse => {
        const req = readRequestArg<PushRequest>(args);
        pushCount += 1;
        currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: { ...currentRefs, stateVersion: currentSnap.stateVersion },
          hasConflicts: false,
          rejectedNonFastForward: false,
          diagnosticOutput: '',
        };
      },
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      const epoch = repoStore.selectionGeneration;

      // 1) 校验 menu.sync 同步了全部 5 个 11C 动作且启用状态与工具栏一致
      const menuSyncCalls = capturedCalls.filter(
        (c) =>
          c.command === IPC_COMMANDS.ACTION_DISPATCH &&
          readActionDispatchId(c.args).startsWith('menu.sync:'),
      );
      expect(menuSyncCalls.length).toBeGreaterThanOrEqual(1);
      const latestMenuSync = JSON.parse(
        readActionDispatchId(menuSyncCalls[menuSyncCalls.length - 1].args).slice(
          'menu.sync:'.length,
        ),
      ) as { items: Array<{ id: string; enabled: boolean }> };
      const menuEnabledById = new Map(
        latestMenuSync.items.map((item) => [item.id, item.enabled]),
      );
      for (const id of [
        'branch.new',
        'branch.checkout',
        'remote.fetch',
        'remote.pull',
        'remote.push',
      ] as const) {
        expect(menuEnabledById.get(id), `menu.sync must enable ${id}`).toBe(true);
      }

      // 将焦点置于非文本输入区域（file-list-slot）
      const fileListSlot = host.findByTestId(root, 'file-list-slot')!;
      host.setActiveElement(fileListSlot);
      host.dispatchWindowEvent('focusin', { target: fileListSlot });
      await flushAsyncTicks(6);

      // 2) remote.fetch：同 invocationId 重复菜单事件 + 紧邻快捷键仅执行 1 次
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentSnap.stateVersion,
        seq: 801,
        payload: {
          actionId: 'remote.fetch',
          repoId,
          invocationId: 'inv-dedup-fetch-1',
          windowLabel: 'main',
          selectionEpoch: epoch,
        },
      });
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentSnap.stateVersion,
        seq: 802,
        payload: {
          actionId: 'remote.fetch',
          repoId,
          invocationId: 'inv-dedup-fetch-1',
          windowLabel: 'main',
          selectionEpoch: epoch,
        },
      });
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: 'f', code: 'KeyF', metaKey: true, altKey: true }),
      );
      await flushAsyncTicks(14);
      expect(fetchCount).toBe(1);

      // 3) remote.pull：重复触发仅执行 1 次
      await sleepMs(95);
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentSnap.stateVersion,
        seq: 803,
        payload: {
          actionId: 'remote.pull',
          repoId,
          invocationId: 'inv-dedup-pull-1',
          windowLabel: 'main',
          selectionEpoch: epoch,
        },
      });
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: 'L', code: 'KeyL', metaKey: true, shiftKey: true }),
      );
      await flushAsyncTicks(14);
      expect(pullCount).toBe(1);

      // 4) remote.push：重复触发仅执行 1 次
      await sleepMs(95);
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentSnap.stateVersion,
        seq: 804,
        payload: {
          actionId: 'remote.push',
          repoId,
          invocationId: 'inv-dedup-push-1',
          windowLabel: 'main',
          selectionEpoch: epoch,
        },
      });
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: 'P', code: 'KeyP', metaKey: true, shiftKey: true }),
      );
      await flushAsyncTicks(14);
      expect(pushCount).toBe(1);

      // 5) branch.new / branch.checkout：原生菜单单次触发打开对应对话框
      await sleepMs(95);
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentSnap.stateVersion,
        seq: 805,
        payload: {
          actionId: 'branch.new',
          repoId,
          invocationId: 'inv-menu-branch-new',
          windowLabel: 'main',
          selectionEpoch: epoch,
        },
      });
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'new-branch-close-btn')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();

      await sleepMs(95);
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentSnap.stateVersion,
        seq: 806,
        payload: {
          actionId: 'branch.checkout',
          repoId,
          invocationId: 'inv-menu-branch-checkout',
          windowLabel: 'main',
          selectionEpoch: epoch,
        },
      });
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'branch-op-dialog')!.getAttribute('data-op-kind')).toBe(
        'checkout',
      );
      host.dispatchEvent(host.findByTestId(root, 'branch-op-cancel-btn')!, 'click');
      flushSync();
      expect(host.findByTestId(root, 'branch-op-dialog')).toBeNull();

      // 6) 文本输入焦点保护：聚焦 composer-subject-input 后按下全部 5 组快捷键绝不误触
      const subjectInput = host.findByTestId(root, 'composer-subject-input')!;
      host.setActiveElement(subjectInput);
      host.dispatchWindowEvent('focusin', { target: subjectInput });
      await flushAsyncTicks(6);
      expect(actionsStore.isTextInputFocused).toBe(true);

      await sleepMs(95);
      const shortcutsUnderTextInput = [
        createMockKeyboardEvent({ key: 'b', code: 'KeyB', metaKey: true }),
        createMockKeyboardEvent({ key: 'B', code: 'KeyB', metaKey: true, shiftKey: true }),
        createMockKeyboardEvent({ key: 'f', code: 'KeyF', metaKey: true, altKey: true }),
        createMockKeyboardEvent({ key: 'L', code: 'KeyL', metaKey: true, shiftKey: true }),
        createMockKeyboardEvent({ key: 'P', code: 'KeyP', metaKey: true, shiftKey: true }),
      ];
      for (const evt of shortcutsUnderTextInput) {
        host.dispatchWindowEvent('keydown', evt);
      }
      await flushAsyncTicks(12);

      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      expect(host.findByTestId(root, 'branch-op-dialog')).toBeNull();
      expect(fetchCount).toBe(1);
      expect(pullCount).toBe(1);
      expect(pushCount).toBe(1);

      // 移出文本输入焦点回 file-list-slot，Cmd+B 恢复正常打开新建分支对话框
      host.setActiveElement(fileListSlot);
      host.dispatchWindowEvent('focusin', { target: fileListSlot });
      await flushAsyncTicks(6);
      await sleepMs(95);
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: 'b', code: 'KeyB', metaKey: true }),
      );
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // ==========================================================================
  // 波次 11C R2 · UI 端到端定向回归套件
  // ==========================================================================

  // --------------------------------------------------------------------------
  // C-R1-P1-07: 真实 Sidebar.svelte / App.svelte 宿主中远端分支与标签右键/键盘上下文菜单 Checkout
  // --------------------------------------------------------------------------
  it('R2 C-R1-P1-07: opens context menu on remote branch and tag in real Sidebar.svelte/App.svelte via mouse and keyboard and dispatches full-ref Checkout', async () => {
    const repoId = 'repo-r2-p1-07';
    let currentSnap = makeRepoSnapshot(repoId, {
      stateVersion: 4,
      headBranch: 'main',
      headOid: makeOid(10),
    });
    let currentRefs = makeRichRefsSnapshot(repoId, {
      stateVersion: 4,
      headRef: 'refs/heads/main',
      headOid: makeOid(10),
    });
    const checkoutCalls: CheckoutRefRequest[] = [];

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
        outcome: 'OpenedNew',
        windowLabel: 'main',
        repoId,
        canonicalWorktreePath: `/tmp/${repoId}`,
        canonicalGitDirPath: `/tmp/${repoId}/.git`,
        snapshot: currentSnap,
      }),
      [IPC_COMMANDS.REPO_LIST_REFS]: () => currentRefs,
      [IPC_COMMANDS.REPO_GET_SNAPSHOT]: () => currentSnap,
      [IPC_COMMANDS.REPO_CHECKOUT_REF]: (args): BranchOperationResponse => {
        const req = readRequestArg<CheckoutRefRequest>(args);
        checkoutCalls.push(req);
        const nextVer = currentSnap.stateVersion + 1;
        const detachedOid = req.targetRef.includes('tags') ? makeOid(30) : makeOid(21);
        currentSnap = makeRepoSnapshot(repoId, {
          stateVersion: nextVer,
          headKind: 'Detached',
          headBranch: null,
          headOid: detachedOid,
        });
        currentRefs = {
          ...currentRefs,
          stateVersion: nextVer,
          headRef: null,
          headOid: detachedOid,
          localBranches: currentRefs.localBranches.map((b) => ({ ...b, isHead: false })),
        };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: currentRefs,
        };
      },
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 1) 远端分支节点右键打开上下文菜单 -> 校验 6 项启用/禁用语义并点击 Checkout 发出完整 refs/remotes/...
      const remoteBranchBtn = host.findByTestId(
        root,
        'remotes-tree-remote-branch-origin/feat/remote-branch',
      );
      expect(remoteBranchBtn).not.toBeNull();
      host.dispatchEvent(remoteBranchBtn!, 'contextmenu', { clientX: 72, clientY: 160 });
      flushSync();

      const remoteMenus = host.findAllByTestId(root, 'branch-context-menu');
      expect(remoteMenus).toHaveLength(1);
      expect(remoteMenus[0].getAttribute('data-menu-mode')).toBe('remote');
      expect(remoteMenus[0].getAttribute('data-target-ref')).toBe(
        'refs/remotes/origin/feat/remote-branch',
      );
      expect(host.findByTestId(root, 'branch-context-action-checkout')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'branch-context-action-new_branch_from')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'branch-context-action-merge_into_current')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'branch-context-action-rebase_current_onto')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'branch-context-action-rename')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'branch-context-reason-rename')).not.toBeNull();
      expect(host.findByTestId(root, 'branch-context-action-delete')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'branch-context-reason-delete')).not.toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'branch-context-action-checkout')!, 'click');
      await flushAsyncTicks(14);
      expect(checkoutCalls).toHaveLength(1);
      expect(checkoutCalls[0]).toMatchObject({
        repoId,
        targetRef: 'refs/remotes/origin/feat/remote-branch',
        intent: 'Checkout',
      });

      // 2) 标签节点通过键盘 ContextMenu / Shift+F10 打开上下文菜单 -> 点击 Checkout 发出完整 refs/tags/...
      const tagBtn = host.findByTestId(root, 'tags-tree-tag-v1.1.0');
      expect(tagBtn).not.toBeNull();
      host.dispatchEvent(
        tagBtn!,
        'keydown',
        { key: 'F10', code: 'F10', shiftKey: true },
      );
      flushSync();

      const tagMenus = host.findAllByTestId(root, 'branch-context-menu');
      expect(tagMenus).toHaveLength(1);
      expect(tagMenus[0].getAttribute('data-menu-mode')).toBe('tags');
      expect(tagMenus[0].getAttribute('data-target-ref')).toBe('refs/tags/v1.1.0');
      expect(host.findByTestId(root, 'branch-context-action-checkout')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'branch-context-action-rename')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'branch-context-action-delete')!.disabled).toBe(true);

      host.dispatchEvent(host.findByTestId(root, 'branch-context-action-checkout')!, 'click');
      await flushAsyncTicks(14);
      expect(checkoutCalls).toHaveLength(2);
      expect(checkoutCalls[1]).toMatchObject({
        repoId,
        targetRef: 'refs/tags/v1.1.0',
        intent: 'Checkout',
      });
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // C-R1-P0-02 / P0-03 / P1-01 / P1-02: 删除 OID 过期要求重新确认、普通 Push/Pull 传 null 与 __custom__ 合法分支分离
  // --------------------------------------------------------------------------
  it('R2 C-R1-P0-02/03 & P1-01/02: requires reconfirmation on stale delete OID, keeps ordinary Push/Pull remote/branch null, and separates __custom__ branch from sentinel', async () => {
    const repoId = 'repo-r2-contracts';
    const workOid = makeOid(401);
    const customBranchOid = makeOid(402);
    const staleBranchOid = makeOid(403);
    const refreshedStaleBranchOid = makeOid(404);

    let currentSnap = makeRepoSnapshot(repoId, {
      stateVersion: 5,
      headBranch: 'work',
      headOid: workOid,
    });
    let currentRefs: RefTreeSnapshot = {
      repoId,
      stateVersion: 5,
      headRef: 'refs/heads/work',
      headOid: workOid,
      dirty: false,
      lastFetchTimestampMs: Date.now() - 10_000,
      localBranches: [
        {
          fullName: 'refs/heads/work',
          shortName: 'work',
          kind: 'LocalBranch',
          targetOid: workOid,
          isHead: true,
          upstreamFullName: 'refs/remotes/upstream/main',
          aheadBehind: { ahead: 1, behind: 1, diverged: true },
          remoteName: 'upstream',
        },
        {
          fullName: 'refs/heads/__custom__',
          shortName: '__custom__',
          kind: 'LocalBranch',
          targetOid: customBranchOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
        {
          fullName: 'refs/heads/feat/stale-del',
          shortName: 'feat/stale-del',
          kind: 'LocalBranch',
          targetOid: staleBranchOid,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
      remoteBranches: [
        {
          fullName: 'refs/remotes/upstream/main',
          shortName: 'upstream/main',
          kind: 'RemoteBranch',
          targetOid: makeOid(410),
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'upstream',
        },
      ],
      tags: [],
    };

    const pushCalls: PushRequest[] = [];
    const pullCalls: PullRequest[] = [];
    const createCalls: BranchCreateRequest[] = [];
    const deleteCalls: BranchDeleteRequest[] = [];
    let rescanCount = 0;

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
        outcome: 'OpenedNew',
        windowLabel: 'main',
        repoId,
        canonicalWorktreePath: `/tmp/${repoId}`,
        canonicalGitDirPath: `/tmp/${repoId}/.git`,
        snapshot: currentSnap,
      }),
      [IPC_COMMANDS.REPO_LIST_REFS]: () => currentRefs,
      [IPC_COMMANDS.REPO_GET_SNAPSHOT]: () => {
        rescanCount += 1;
        return currentSnap;
      },
      [IPC_COMMANDS.REPO_PUSH]: (args): SyncOperationResponse => {
        const req = readRequestArg<PushRequest>(args);
        pushCalls.push(req);
        currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
        currentRefs = { ...currentRefs, stateVersion: currentSnap.stateVersion };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: currentRefs,
          hasConflicts: false,
          rejectedNonFastForward: false,
          diagnosticOutput: '',
        };
      },
      [IPC_COMMANDS.REPO_PULL]: (args): SyncOperationResponse => {
        const req = readRequestArg<PullRequest>(args);
        pullCalls.push(req);
        currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
        currentRefs = { ...currentRefs, stateVersion: currentSnap.stateVersion };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: currentRefs,
          hasConflicts: false,
          rejectedNonFastForward: false,
          diagnosticOutput: '',
        };
      },
      [IPC_COMMANDS.REPO_BRANCH_CREATE]: (args): BranchOperationResponse => {
        const req = readRequestArg<BranchCreateRequest>(args);
        createCalls.push(req);
        currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
        currentRefs = { ...currentRefs, stateVersion: currentSnap.stateVersion };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: currentRefs,
        };
      },
      [IPC_COMMANDS.REPO_BRANCH_DELETE]: (args) => {
        const req = readRequestArg<BranchDeleteRequest>(args);
        deleteCalls.push(req);
        currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
        currentRefs = {
          ...currentRefs,
          stateVersion: currentSnap.stateVersion,
          localBranches: currentRefs.localBranches.map((b) =>
            b.shortName === 'feat/stale-del'
              ? { ...b, targetOid: refreshedStaleBranchOid }
              : b,
          ),
        };
        throw {
          code: 'StaleState',
          message: 'Branch target OID changed before delete',
          retryable: true,
          details: {
            reason: 'branch_target_oid_changed',
            refName: 'refs/heads/feat/stale-del',
            expectedOid: staleBranchOid,
            actualOid: refreshedStaleBranchOid,
            requiresReconfirmation: true,
          },
        } satisfies CommandError;
      },
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 1) P0-03：本地分支 work 跟踪 upstream/main，普通 Push 恒传 remoteName: null（交由后端按 pushRemote/pushDefault 解析）
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(pushCalls).toHaveLength(1);
      expect(pushCalls[0].remoteName).toBeNull();
      expect(pushCalls[0].publish).toBe(false);

      // 2) P1-01：本地分支 work 跟踪异名上游 upstream/main，普通 Pull 恒传 remoteName: null, branchName: null
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'sync-pull-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(pullCalls).toHaveLength(1);
      expect(pullCalls[0].remoteName).toBeNull();
      expect(pullCalls[0].branchName).toBeNull();

      // 3) P1-02：合法本地分支 __custom__ 在 New Branch 对话框中值为 refs/heads/__custom__，与哨兵 __custom__ 彻底分离
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-trigger')!, 'click');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-new-entry')!, 'click');
      flushSync();

      const startSelect = host.findByTestId(root, 'new-branch-start-point-select')!;
      const nameInput = host.findByTestId(root, 'new-branch-name-input')!;
      nameInput.value = 'feat/from-custom-named-branch';
      host.dispatchEvent(nameInput, 'input');
      startSelect.value = 'refs/heads/__custom__';
      host.dispatchEvent(startSelect, 'change');
      flushSync();
      // 选中 refs/heads/__custom__ 绝不应触发自定义起点输入框
      expect(host.findByTestId(root, 'new-branch-custom-start-input')).toBeNull();
      host.dispatchEvent(nameInput, 'keydown', { key: 'Enter' });
      await flushAsyncTicks(12);
      expect(createCalls).toHaveLength(1);
      expect(createCalls[0].startPoint).toBe('refs/heads/__custom__');

      // 4) P0-02：强删分支携带冻结 expectedOid，遇 StaleState(branch_target_oid_changed) 绝不自动重试且禁用旧确认按钮
      const rescanBeforeDelete = rescanCount;
      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-feat/stale-del')!,
        'contextmenu',
        { clientX: 60, clientY: 120 },
      );
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-context-action-delete')!, 'click');
      flushSync();
      const forceBox = host.findByTestId(root, 'branch-op-delete-force-checkbox')!;
      forceBox.checked = true;
      host.dispatchEvent(forceBox, 'change');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(14);

      expect(deleteCalls).toHaveLength(1);
      expect(deleteCalls[0]).toMatchObject({
        repoId,
        name: 'refs/heads/feat/stale-del',
        expectedOid: staleBranchOid,
        force: true,
      });
      expect(
        isBranchTargetOidChangedError({
          code: 'StaleState',
          message: 'changed',
          retryable: true,
          details: { reason: 'branch_target_oid_changed', requiresReconfirmation: true },
        }),
      ).toBe(true);
      expect(host.findByTestId(root, 'branch-op-dialog')).not.toBeNull();
      expect(host.findByTestId(root, 'branch-op-dialog-error')).not.toBeNull();
      expect(host.findByTestId(root, 'branch-op-confirm-btn')!.disabled).toBe(true);
      expect(rescanCount).toBeGreaterThan(rescanBeforeDelete);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // C-R1-P1-08 & C-R1-P1-09: UUID 唯一操作 ID + 切仓后旧仓异步分支冲突迟到不污染新仓且忙碌态按仓隔离
  // --------------------------------------------------------------------------
  it('R2 C-R1-P1-08 & P1-09: generates collision-free UUID operationIds and isolates late branch conflict and busy state across repo switch', async () => {
    // 1) P1-08：连续生成 100 个操作 ID 必须全部全局唯一且携带标准 UUID
    const uuidPattern =
      /^op-sync-[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;
    const generatedIds = new Set<string>();
    for (let i = 0; i < 100; i += 1) {
      const id = generateUniqueOperationId('sync');
      expect(id).toMatch(uuidPattern);
      generatedIds.add(id);
    }
    expect(generatedIds.size).toBe(100);

    // 2) P1-09：仓 A 发起挂起 Merge（稍后迟到 reject RepoConflict）-> 切仓到仓 B（History 视图）-> 仓 B 不忙碌且迟到结果绝不切仓 B 视图/写仓 B 通知
    const repoAId = 'repo-r2-p1-09-alpha';
    const repoBId = 'repo-r2-p1-09-beta';
    const snapA = makeRepoSnapshot(repoAId, {
      stateVersion: 3,
      headBranch: 'main',
      headOid: makeOid(501),
    });
    const refsA = makeRichRefsSnapshot(repoAId, {
      stateVersion: 3,
      headRef: 'refs/heads/main',
      headOid: makeOid(501),
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: makeOid(501),
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 0, behind: 0, diverged: false },
          remoteName: 'origin',
        },
        {
          fullName: 'refs/heads/feat/conflict-a',
          shortName: 'feat/conflict-a',
          kind: 'LocalBranch',
          targetOid: makeOid(502),
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
    });
    const snapB = makeRepoSnapshot(repoBId, {
      stateVersion: 5,
      headBranch: 'develop',
      headOid: makeOid(601),
    });
    const refsB = makeRichRefsSnapshot(repoBId, {
      stateVersion: 5,
      headRef: 'refs/heads/develop',
      headOid: makeOid(601),
      localBranches: [
        {
          fullName: 'refs/heads/develop',
          shortName: 'develop',
          kind: 'LocalBranch',
          targetOid: makeOid(601),
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/develop',
          aheadBehind: { ahead: 0, behind: 0, diverged: false },
          remoteName: 'origin',
        },
      ],
    });

    const delayedMergeA = createDeferred<BranchOperationResponse>();
    const delayedRescanA = createDeferred<RepoSnapshot>();

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (args): WindowFocusResponse => {
        const req = readRequestArg<WindowFocusRequest>(args);
        if (req.path === `/tmp/${repoAId}`) {
          return {
            outcome: 'OpenedNew',
            windowLabel: 'main',
            repoId: repoAId,
            canonicalWorktreePath: `/tmp/${repoAId}`,
            canonicalGitDirPath: `/tmp/${repoAId}/.git`,
            snapshot: snapA,
          };
        }
        return {
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId: repoBId,
          canonicalWorktreePath: `/tmp/${repoBId}`,
          canonicalGitDirPath: `/tmp/${repoBId}/.git`,
          snapshot: snapB,
        };
      },
      [IPC_COMMANDS.REPO_LIST_REFS]: (args) => {
        const req = readRequestArg<ListRefsRequest>(args);
        return req.repoId === repoAId ? refsA : refsB;
      },
      [IPC_COMMANDS.REPO_LIST_HISTORY]: (args): CommitHistoryPage => {
        const req = readRequestArg<CommitHistoryRequest>(args);
        return {
          repoId: req.repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: req.repoId === repoAId ? snapA.stateVersion : snapB.stateVersion,
          entries: [],
          nextCursor: null,
          hasMore: false,
        };
      },
      [IPC_COMMANDS.REPO_MERGE_BRANCH]: () => delayedMergeA.promise,
      [IPC_COMMANDS.REPO_GET_SNAPSHOT]: (args) => {
        const target = readArgString(args, 'repoId');
        return target === repoAId ? delayedRescanA.promise : snapB;
      },
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoAId}`);

      // 在仓 A 打开合并对话框并提交（Merge 挂起）
      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-feat/conflict-a')!,
        'contextmenu',
        { clientX: 50, clientY: 110 },
      );
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-context-action-merge_into_current')!, 'click');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(6);
      expect(repoStore.isBusy).toBe(true);

      // 切仓到仓 B 并切入 History 视图 -> 仓 B 绝不被仓 A 的忙碌态阻塞
      await sleepMs(95);
      await openRepoThroughToolbar(host, root, `/tmp/${repoBId}`);
      expect(repoStore.activeRepoId).toBe(repoBId);
      expect(repoStore.isBusy).toBe(false);
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(false);

      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(10);
      const shellEl = findShellRoot(root);
      expect(shellEl.getAttribute('data-active-view')).toBe('history');

      // 此时让仓 A 的迟到 RepoConflict 与迟到 rescan 落回 -> 绝不切回仓 B 的 Working Copy、绝不污染仓 B 通知/错误
      delayedMergeA.reject({
        code: 'RepoConflict',
        message: 'Late merge conflict from repo A',
        retryable: false,
        details: { reason: 'merge_conflict', operationKind: 'Merging', conflictCount: 1 },
      } satisfies CommandError);
      delayedRescanA.resolve(
        makeRepoSnapshot(repoAId, {
          stateVersion: 4,
          operationKind: 'Merging',
          conflictCount: 1,
          conflictedPaths: ['a_conflict.txt'],
        }),
      );
      await flushAsyncTicks(16);

      expect(repoStore.activeRepoId).toBe(repoBId);
      expect(repoStore.isBusy).toBe(false);
      expect(repoStore.lastError).toBeNull();
      expect(shellEl.getAttribute('data-active-view')).toBe('history');
      expect(host.getTextContent(root)).not.toContain('feat/conflict-a');
      expect(host.getTextContent(root)).not.toContain('a_conflict.txt');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // C-R1-P1-13 & P1-14 & P1-15: 旧 refs 拒绝自动 Publish、真实占位树防护、Fetch 遇既有冲突不接管视图、Pull 冲突通知保留
  // --------------------------------------------------------------------------
  it('R2 C-R1-P1-13/14/15: rejects stale refs for Publish, preserves History on Fetch with existing merge conflict, and keeps Pull conflict notice after switching to Working Copy', async () => {
    const repoId = 'repo-r2-p1-13-15';
    const snapV4 = makeRepoSnapshot(repoId, {
      stateVersion: 4,
      headBranch: 'main',
      headOid: makeOid(704),
    });
    // 1) P1-13 负向回归：版本 4 快照配版本 3 旧无上游 refs -> 严格拒绝进入 Publish，必须判定 'unknown'
    const staleV3NoUpstreamRefs = makeRichRefsSnapshot(repoId, {
      stateVersion: 3,
      headRef: 'refs/heads/main',
      headOid: makeOid(703),
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: makeOid(703),
          isHead: true,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
    });
    expect(isRefTreeConsistentWithSnapshot(snapV4, staleV3NoUpstreamRefs)).toBe(false);
    expect(deriveRepoUpstreamStatus(snapV4, staleV3NoUpstreamRefs)).toBe('unknown');

    // 2) P1-15 纯函数回归：成功 Fetch 遇仓库既有 Merging 冲突态 -> businessOutcome='success', 不接管视图、不标失败
    const existingMergeSnap = makeRepoSnapshot(repoId, {
      stateVersion: 5,
      headBranch: 'main',
      headOid: makeOid(704),
      operationKind: 'Merging',
      conflictCount: 1,
      conflictedPaths: ['existing.txt'],
    });
    const consistentRefsV5 = makeRichRefsSnapshot(repoId, {
      stateVersion: 5,
      headRef: 'refs/heads/main',
      headOid: makeOid(704),
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: makeOid(704),
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 0, behind: 1, diverged: false },
          remoteName: 'origin',
        },
      ],
    });
    const fetchWithExistingConflictOutcome = classifySyncOperationOutcome({
      kind: 'fetch',
      title: 'Git Fetch',
      response: {
        operationId: 'op-r2-fetch-existing-merge',
        snapshot: existingMergeSnap,
        refs: consistentRefsV5,
        rejectedNonFastForward: false,
        hasConflicts: false,
        diagnosticOutput: 'From origin',
      },
      safeRefreshError: null,
    });
    expect(fetchWithExistingConflictOutcome.businessOutcome).toBe('success');
    expect(fetchWithExistingConflictOutcome.shouldSwitchToWorkingCopy).toBe(false);
    expect(fetchWithExistingConflictOutcome.markActivityAsFailed).toBe(false);

    // 3) 真实 App.svelte 端到端验证：
    //    (a) v4 快照配 v3 旧无上游 refs 时工具栏绝不切 Publish；
    //    (b) History 视图下仓库已有 Merging 冲突执行成功 Fetch 绝不强切视图；
    //    (c) History 视图下 Pull 产生新冲突切回 Working Copy 后冲突通知不被切视图清空！
    let currentSnap: RepoSnapshot = snapV4;
    let currentRefs: RefTreeSnapshot = staleV3NoUpstreamRefs;
    const pushRequests: PushRequest[] = [];

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
        outcome: 'OpenedNew',
        windowLabel: 'main',
        repoId,
        canonicalWorktreePath: `/tmp/${repoId}`,
        canonicalGitDirPath: `/tmp/${repoId}/.git`,
        snapshot: currentSnap,
      }),
      [IPC_COMMANDS.REPO_LIST_REFS]: () => currentRefs,
      [IPC_COMMANDS.REPO_GET_SNAPSHOT]: () => currentSnap,
      [IPC_COMMANDS.REPO_LIST_HISTORY]: (args): CommitHistoryPage => {
        const req = readRequestArg<CommitHistoryRequest>(args);
        return {
          repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: currentSnap.stateVersion,
          entries: [],
          nextCursor: null,
          hasMore: false,
        };
      },
      [IPC_COMMANDS.REPO_PUSH]: (args): SyncOperationResponse => {
        const req = readRequestArg<PushRequest>(args);
        pushRequests.push(req);
        currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: { ...currentRefs, stateVersion: currentSnap.stateVersion },
          rejectedNonFastForward: false,
          hasConflicts: false,
          diagnosticOutput: '',
        };
      },
      [IPC_COMMANDS.REPO_FETCH]: (args): SyncOperationResponse => {
        const req = readRequestArg<FetchRequest>(args);
        const nextVer = currentSnap.stateVersion + 1;
        currentSnap = {
          ...currentSnap,
          stateVersion: nextVer,
          operationKind: 'Merging',
          conflictCount: 1,
          conflictedPaths: ['existing.txt'],
        };
        currentRefs = {
          ...consistentRefsV5,
          stateVersion: nextVer,
        };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: currentRefs,
          rejectedNonFastForward: false,
          hasConflicts: false,
          diagnosticOutput: 'From origin',
        };
      },
      [IPC_COMMANDS.REPO_PULL]: (args): SyncOperationResponse => {
        const req = readRequestArg<PullRequest>(args);
        const nextVer = currentSnap.stateVersion + 1;
        currentSnap = makeRepoSnapshot(repoId, {
          stateVersion: nextVer,
          headBranch: 'main',
          headOid: makeOid(704),
          operationKind: 'Merging',
          conflictCount: 1,
          conflictedPaths: ['pulled_conflict.txt'],
          allowedActions: {
            hasStagedChanges: false,
            canCommit: false,
            canStage: true,
            canUnstage: false,
            canContinueOperation: false,
            canSkipOperation: false,
            canAbortOperation: true,
            canCreateBranchAtHead: false,
          },
        });
        currentRefs = {
          ...consistentRefsV5,
          stateVersion: nextVer,
        };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: currentRefs,
          rejectedNonFastForward: false,
          hasConflicts: true,
          diagnosticOutput: 'CONFLICT (content): Merge conflict in pulled_conflict.txt',
        };
      },
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // (a) v4 快照配 v3 旧无上游 refs -> 拒绝进入 Publish，保持 'unknown' / 'push'
      const pushBtn = host.findByTestId(root, 'toolbar-push-btn')!;
      expect(pushBtn.getAttribute('data-upstream-status')).toBe('unknown');
      expect(pushBtn.getAttribute('data-push-mode')).toBe('push');
      host.dispatchEvent(pushBtn, 'click');
      await flushAsyncTicks(12);
      expect(pushRequests).toHaveLength(1);
      expect(pushRequests[0].publish).toBe(false);
      expect(pushRequests[0].setUpstream).toBe(false);

      // (b) 切到 History 视图后，在已有 Merging 冲突态下执行成功 Fetch -> 不抢视图、不报失败
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(10);
      const shellEl = findShellRoot(root);
      expect(shellEl.getAttribute('data-active-view')).toBe('history');

      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(shellEl.getAttribute('data-active-view')).toBe('history');

      // (c) 恢复干净态并停留在 History 视图，点击 Pull 触发本次冲突 -> 切回 Working Copy 且通知栏保留冲突提示
      currentSnap = makeRepoSnapshot(repoId, {
        stateVersion: currentSnap.stateVersion + 1,
        headBranch: 'main',
        headOid: makeOid(704),
        operationKind: 'None',
        conflictCount: 0,
        conflictedPaths: [],
      });
      currentRefs = { ...consistentRefsV5, stateVersion: currentSnap.stateVersion };
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-refresh')!, 'click');
      await flushAsyncTicks(12);
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(10);
      expect(shellEl.getAttribute('data-active-view')).toBe('history');

      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'sync-pull-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(shellEl.getAttribute('data-active-view')).toBe('working_copy');
      const noticeBar = root.querySelector('.shell-notice-bar');
      expect(noticeBar).not.toBeNull();
      expect(host.getTextContent(noticeBar!)).toContain('冲突');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // C-R1-P1-04: 分支写入 writeSucceeded + post-checkout HookFailed 展示真实状态，needsRecovery 恢复前阻断重复写入
  // --------------------------------------------------------------------------
  it('R2 C-R1-P1-04: displays writeSucceeded + post-checkout HookFailed status and blocks repeated branch writes under needsRecovery until refreshed', async () => {
    const repoId = 'repo-r2-p1-04';
    let currentSnap = makeRepoSnapshot(repoId, {
      stateVersion: 2,
      headBranch: 'main',
      headOid: makeOid(801),
    });
    let currentRefs: RefTreeSnapshot = {
      repoId,
      stateVersion: 2,
      headRef: 'refs/heads/main',
      headOid: makeOid(801),
      dirty: false,
      lastFetchTimestampMs: null,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: makeOid(801),
          isHead: true,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
        {
          fullName: 'refs/heads/feat/hook-fail',
          shortName: 'feat/hook-fail',
          kind: 'LocalBranch',
          targetOid: makeOid(802),
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
        {
          fullName: 'refs/heads/feat/refresh-fail',
          shortName: 'feat/refresh-fail',
          kind: 'LocalBranch',
          targetOid: makeOid(803),
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        },
      ],
      remoteBranches: [],
      tags: [],
    };

    let checkoutCalls = 0;
    let checkoutMode: 'hook_failed' | 'needs_recovery' | 'ok' = 'hook_failed';

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
        outcome: 'OpenedNew',
        windowLabel: 'main',
        repoId,
        canonicalWorktreePath: `/tmp/${repoId}`,
        canonicalGitDirPath: `/tmp/${repoId}/.git`,
        snapshot: currentSnap,
      }),
      [IPC_COMMANDS.REPO_LIST_REFS]: () => currentRefs,
      [IPC_COMMANDS.REPO_GET_SNAPSHOT]: () => currentSnap,
      [IPC_COMMANDS.REPO_CHECKOUT_REF]: (args): BranchOperationResponse => {
        const req = readRequestArg<CheckoutRefRequest>(args);
        checkoutCalls += 1;
        if (checkoutMode === 'hook_failed') {
          currentSnap = makeRepoSnapshot(repoId, {
            stateVersion: currentSnap.stateVersion + 1,
            headBranch: 'feat/hook-fail',
            headOid: makeOid(802),
          });
          currentRefs = {
            ...currentRefs,
            stateVersion: currentSnap.stateVersion,
            headRef: 'refs/heads/feat/hook-fail',
            headOid: makeOid(802),
            localBranches: currentRefs.localBranches.map((b) => ({
              ...b,
              isHead: b.shortName === 'feat/hook-fail',
            })),
          };
          throw {
            code: 'HookFailed',
            message: 'post-checkout hook exited with code 1',
            retryable: false,
            details: {
              writeSucceeded: true,
              hookFailed: true,
              hookName: 'post-checkout',
              headChanged: true,
              headBranch: 'feat/hook-fail',
              headOid: makeOid(802),
            },
          } satisfies CommandError;
        }
        if (checkoutMode === 'needs_recovery') {
          currentSnap = makeRepoSnapshot(repoId, {
            stateVersion: currentSnap.stateVersion + 1,
            headBranch: 'feat/refresh-fail',
            headOid: makeOid(803),
          });
          currentRefs = {
            ...currentRefs,
            stateVersion: currentSnap.stateVersion,
            headRef: 'refs/heads/feat/refresh-fail',
            headOid: makeOid(803),
            localBranches: currentRefs.localBranches.map((b) => ({
              ...b,
              isHead: b.shortName === 'feat/refresh-fail',
            })),
          };
          throw {
            code: 'IoError',
            message: 'post-write refs refresh failed',
            retryable: true,
            details: {
              writeSucceeded: true,
              needsRecovery: true,
              refreshFailed: true,
              reason: 'post_write_refs_failed',
            },
          } satisfies CommandError;
        }
        currentSnap = makeRepoSnapshot(repoId, {
          stateVersion: currentSnap.stateVersion + 1,
          headBranch: 'main',
          headOid: makeOid(801),
        });
        currentRefs = {
          ...currentRefs,
          stateVersion: currentSnap.stateVersion,
          headRef: 'refs/heads/main',
          headOid: makeOid(801),
          localBranches: currentRefs.localBranches.map((b) => ({
            ...b,
            isHead: b.shortName === 'main',
          })),
        };
        return {
          operationId: req.operationId,
          snapshot: currentSnap,
          refs: currentRefs,
        };
      },
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 纯函数核验 parseBranchWritePartialOutcome
      expect(
        parseBranchWritePartialOutcome({
          code: 'HookFailed',
          message: 'hook failed',
          retryable: false,
          details: { writeSucceeded: true, hookFailed: true, hookName: 'post-checkout' },
        }),
      ).toMatchObject({
        writeSucceeded: true,
        hookFailed: true,
        hookName: 'post-checkout',
        needsRecovery: false,
      });

      // 1) post-checkout HookFailed 且 writeSucceeded=true -> 立即刷新最新 HEAD 并清晰展示实际写入已成功
      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-feat/hook-fail')!,
        'dblclick',
      );
      await flushAsyncTicks(16);
      expect(checkoutCalls).toBe(1);
      expect(repoStore.snapshot?.headBranch).toBe('feat/hook-fail');
      const hookNotice = root.querySelector('.shell-notice-bar');
      expect(hookNotice).not.toBeNull();
      expect(host.getTextContent(hookNotice!)).toContain('分支写入已成功');
      expect(host.getTextContent(hookNotice!)).toContain('post-checkout');

      // 2) writeSucceeded=true + needsRecovery=true -> 呈现恢复横幅并阻止恢复前重复提交分支写操作
      checkoutMode = 'needs_recovery';
      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-feat/refresh-fail')!,
        'dblclick',
      );
      await flushAsyncTicks(14);
      expect(checkoutCalls).toBe(2);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();

      // 恢复前再次双击分支 -> 被主壳阻断，绝不再发重复写入 IPC
      checkoutMode = 'ok';
      host.dispatchEvent(host.findByTestId(root, 'branches-tree-branch-main')!, 'dblclick');
      await flushAsyncTicks(12);
      expect(checkoutCalls).toBe(2);

      // 点击「刷新恢复」拿到最新一致快照与 refs -> 解除阻断，随后可正常执行 Checkout
      host.dispatchEvent(host.findByTestId(root, 'branch-recovery-refresh-btn')!, 'click');
      await flushAsyncTicks(16);
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'branches-tree-branch-main')!, 'dblclick');
      await flushAsyncTicks(14);
      expect(checkoutCalls).toBe(3);
      expect(repoStore.snapshot?.headBranch).toBe('main');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // P1-16 (b04): 真实 AiControls + Composer 挂载验证 Amend 切换中断在途 AI 生成（a12）、多父首父范围与原稿可逆恢复
  // --------------------------------------------------------------------------
  it('R2 P1-16 (b04): real Amend UI toggle cancels in-flight AI generation (a12), scopes merge Amend AI to first parent, and reversibly restores user draft', async () => {
    const repoId = 'repo-r2-b04-ai';
    const mergeOid = makeOid(900);
    const parent1Oid = makeOid(901);
    const parent2Oid = makeOid(902);

    const snapshot = makeRepoSnapshot(repoId, {
      stateVersion: 12,
      indexVersion: 6,
      headBranch: 'main',
      headOid: mergeOid,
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
    });

    const store = createDraftStore({
      repoId,
      indexVersion: 6,
      headOid: mergeOid,
      initialSubject: 'wip: user original subject before amend',
      initialBody: 'Original user body must be restored when Amend is unchecked.',
    });

    const streamAttempts: Array<{
      request: AiGenerateCommitRequest;
      channel: IpcChannelLike<IpcStreamFrame>;
      resolveInvoke: () => void;
    }> = [];
    const cancelledRequestIds: string[] = [];

    const transport: AiGenerationTransport = {
      generateCommitMessage(request, channel) {
        return new Promise<void>((resolve) => {
          streamAttempts.push({
            request,
            channel,
            resolveInvoke: () => {
              resolve();
            },
          });
        });
      },
      async cancelGeneration(requestId) {
        cancelledRequestIds.push(requestId);
      },
    };

    const baselineLoader: AmendBaselineLoader = async () => ({
      repoId,
      stateVersion: 12,
      indexVersion: 6,
      headOid: mergeOid,
      parentOids: [parent1Oid, parent2Oid],
      subject: 'merge: integrate branch into main',
      body: 'Original merge commit body',
      isRootCommit: false,
      isMergeCommit: true,
      isPushedToUpstream: true,
      upstreamRef: 'refs/remotes/origin/main',
      canAmendMessageOnly: true,
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    const aiSlotRoot = host.renderer.createElement('div');
    const composerSlotRoot = host.renderer.createElement('div');
    host.renderer.insert(root, aiSlotRoot, null);
    host.renderer.insert(root, composerSlotRoot, null);
    let mountedAi: Record<string, unknown> | null = null;
    let mountedComposer: Record<string, unknown> | null = null;

    try {
      const ClientAiControls = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/working-copy/AiControls.svelte',
        host.renderer,
      );
      const ClientComposer = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/working-copy/Composer.svelte',
        host.renderer,
      );

      mountedAi = mount(ClientAiControls, {
        target: aiSlotRoot,
        renderer: host.renderer,
        props: {
          store,
          actions: null,
          snapshot,
          aiConfigured: true,
          transport,
          disableLocalShortcutListener: true,
        },
      });
      mountedComposer = mount(ClientComposer, {
        target: composerSlotRoot,
        renderer: host.renderer,
        props: {
          store,
          snapshot,
          amendBaselineLoader: baselineLoader,
        },
      });
      await flushAsyncTicks(8);

      // 1) 普通模式下发起在途 AI 生成（baseOid 应为当前 merge HEAD）
      host.dispatchEvent(host.findByTestId(root, 'ai-controls-generate-button')!, 'click');
      await flushAsyncTicks(8);
      expect(streamAttempts).toHaveLength(1);
      expect(streamAttempts[0].request.commitMode).toBe('normal');
      expect(streamAttempts[0].request.baseOid).toBe(mergeOid);
      expect(store.isGenerating).toBe(true);

      // 2) 在途期间勾选 Amend -> 立即触发 a12 取消旧请求并丢弃迟到帧
      const amendCheckbox = host.findByTestId(root, 'composer-amend-checkbox')!;
      amendCheckbox.checked = true;
      host.dispatchEvent(amendCheckbox, 'change');
      await flushAsyncTicks(14);

      expect(cancelledRequestIds).toContain(streamAttempts[0].request.requestId);
      expect(store.amend).toBe(true);
      expect(store.subject).toBe('merge: integrate branch into main');

      streamAttempts[0].channel.emitLocal?.({
        kind: 'delta',
        requestId: streamAttempts[0].request.requestId,
        operationId: streamAttempts[0].request.operationId,
        seq: 1,
        chunk: 'LATE_NORMAL_POISON',
      });
      streamAttempts[0].resolveInvoke();
      await flushAsyncTicks(8);
      expect(store.subject).toBe('merge: integrate branch into main');

      // 3) Amend 模式下再次生成 -> 必须携带 commitMode='amend' 且多父合并提交按首父 parent1Oid 计算范围
      const regenBtn =
        host.findByTestId(root, 'ai-controls-regenerate-button') ??
        host.findByTestId(root, 'ai-controls-generate-button');
      expect(regenBtn).not.toBeNull();
      host.dispatchEvent(regenBtn!, 'click');
      await flushAsyncTicks(8);

      expect(streamAttempts).toHaveLength(2);
      expect(streamAttempts[1].request.commitMode).toBe('amend');
      expect(streamAttempts[1].request.baseOid).toBe(parent1Oid);

      // 4) 在 Amend AI 在途期间取消勾选 Amend -> 中止 Amend AI 请求并完整可逆恢复用户原草稿
      amendCheckbox.checked = false;
      host.dispatchEvent(amendCheckbox, 'change');
      await flushAsyncTicks(14);

      expect(cancelledRequestIds).toContain(streamAttempts[1].request.requestId);
      streamAttempts[1].resolveInvoke();
      await flushAsyncTicks(8);

      expect(store.amend).toBe(false);
      expect(store.subject).toBe('wip: user original subject before amend');
      expect(store.body).toBe(
        'Original user body must be restored when Amend is unchecked.',
      );
      expect(getActiveIpcChannelCount()).toBe(0);
    } finally {
      if (mountedComposer !== null) {
        await unmount(mountedComposer);
      }
      if (mountedAi !== null) {
        await unmount(mountedAi);
      }
      await store.dispose();
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // C-R1-P1-12 (P11): 验证 tests/perf/b.ts 接入真实生产 Bookmarks/Stores/CommitList/CommitDetails 路径且诚实标注 release 宿主待采项
  // --------------------------------------------------------------------------
  it('R2 C-R1-P1-12 (P11): executes production-bound P11 local baseline with zero contamination/duplicates/stale-details and honest REQUIRES_RELEASE_HOST markers', () => {
    const report = runP11BaselineMeasurement({
      seed: 20261112,
      folderCount: 6,
      bookmarkCount: 24,
      recentCount: 12,
      coldStartWarmup: 1,
      coldStartSamples: 5,
      switchWarmup: 1,
      switchSamples: 5,
      historyCommitCount: 300,
      historyPageSize: 100,
      paginationWarmupRuns: 1,
      paginationMeasuredRuns: 3,
      keyboardStepsPerRun: 30,
      keyboardWarmupRuns: 1,
      keyboardMeasuredRuns: 3,
    });

    expect(report.stage).toBe('P11');
    expect(report.status).toBe('BASELINE_MEASURED_LOCAL_ONLY');
    expect(report.integrityPassed).toBe(true);
    expect(report.productionBindings.length).toBeGreaterThanOrEqual(10);
    expect(report.singleRepoSwitchBack.crossRepoContaminationCount).toBe(0);
    expect(report.historyFastPagination.duplicateOidCount).toBe(0);
    expect(report.historyFastPagination.missingOidCount).toBe(0);
    expect(report.historyFastPagination.invalidPageResponseCount).toBe(0);
    expect(report.historyKeyboardSelection.injectedStaleResponses).toBeGreaterThan(0);
    expect(report.historyKeyboardSelection.staleDetailAppliedCount).toBe(0);
    expect(report.historyKeyboardSelection.wrongSelectionCount).toBe(0);
    expect(report.releaseHostRequiredMetrics).toHaveLength(4);
    for (const metric of report.releaseHostRequiredMetrics) {
      expect(metric.status).toBe('REQUIRES_RELEASE_HOST');
    }
  });

  // --------------------------------------------------------------------------
  // I-R2-P2-04 (P11 10k 规模): 10,000 条提交完整游标翻页与跨 100 条分页边界键盘连选独立参考游标校验
  // --------------------------------------------------------------------------
  it('I-R2-P2-04 (P11 10k Scale): validates 10,000-commit pagination and cross-100-boundary keyboard rapid selection with independent reference cursor', () => {
    const report = runP11BaselineMeasurement({
      seed: 20261119,
      folderCount: 8,
      bookmarkCount: 40,
      recentCount: 20,
      coldStartWarmup: 1,
      coldStartSamples: 3,
      switchWarmup: 1,
      switchSamples: 3,
      historyCommitCount: 10_000,
      historyPageSize: 100,
      paginationWarmupRuns: 1,
      paginationMeasuredRuns: 3,
      keyboardStepsPerRun: 140,
      keyboardWarmupRuns: 1,
      keyboardMeasuredRuns: 3,
    });

    expect(report.stage).toBe('P11');
    expect(report.status).toBe('BASELINE_MEASURED_LOCAL_ONLY');
    expect(report.integrityPassed).toBe(true);
    expect(report.historyFastPagination.commitCount).toBe(10_000);
    expect(report.historyFastPagination.totalPagesMeasured).toBe(300);
    expect(report.historyFastPagination.duplicateOidCount).toBe(0);
    expect(report.historyFastPagination.missingOidCount).toBe(0);
    expect(report.historyFastPagination.invalidPageResponseCount).toBe(0);
    expect(report.historyKeyboardSelection.commitCount).toBe(10_000);
    expect(report.historyKeyboardSelection.totalStepsMeasured).toBe(420);
    expect(report.historyKeyboardSelection.injectedStaleResponses).toBeGreaterThan(0);
    expect(report.historyKeyboardSelection.staleDetailAppliedCount).toBe(0);
    expect(report.historyKeyboardSelection.wrongSelectionCount).toBe(0);
  });

  // --------------------------------------------------------------------------
  // b08 (11D.4): 真实 App 壳 + Bookmarks + CloneDialog + CloneProgress 全链路验收
  // --------------------------------------------------------------------------
  it('b08: opens real CloneDialog from Bookmarks, renders streaming and unknown progress, waits for cleanup terminal on cancel, refuses opening on cancel/fail, and opens cloned repo strictly once on completion', async () => {
    const clonedRepoId = 'repo-b08-cloned';
    const clonedWorktreePath = '/tmp/turret-b08-clones/demo-app';
    const clonedSnap = makeRepoSnapshot(clonedRepoId, {
      stateVersion: 1,
      indexVersion: 1,
      worktreePath: clonedWorktreePath,
      headBranch: 'main',
      headOid: makeOid(808),
    });
    const clonedRefs = makeRichRefsSnapshot(clonedRepoId, {
      stateVersion: 1,
      headRef: 'refs/heads/main',
      headOid: makeOid(808),
    });

    interface CapturedCloneAttempt {
      request: CloneRepoRequest;
      emit: (frame: CloneStreamFrame) => void;
      deferred: Deferred<CloneRepoResponse>;
    }

    const cloneAttempts: CapturedCloneAttempt[] = [];
    const cloneCancelRequests: CloneCancelRequest[] = [];
    const focusOpenCalls: WindowFocusRequest[] = [];

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.REPO_CLONE]: (args) => {
        const request = readRequestArg<CloneRepoRequest>(args);
        const emit = readCloneEventChannelOnMessage(args);
        expect(emit).not.toBeNull();
        const deferred = createDeferred<CloneRepoResponse>();
        cloneAttempts.push({ request, emit: emit!, deferred });
        return deferred.promise;
      },
      [IPC_COMMANDS.REPO_CLONE_CANCEL]: (args): CloneCancelResponse => {
        const request = readRequestArg<CloneCancelRequest>(args);
        cloneCancelRequests.push(request);
        return {
          operationId: request.operationId,
          accepted: true,
          alreadyTerminal: false,
          cleanupStatus: 'NotNeeded',
          retainedTempPath: null,
        };
      },
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (args): WindowFocusResponse => {
        const request = readRequestArg<WindowFocusRequest>(args);
        focusOpenCalls.push(request);
        return {
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId: clonedRepoId,
          canonicalWorktreePath: clonedWorktreePath,
          canonicalGitDirPath: `${clonedWorktreePath}/.git`,
          snapshot: clonedSnap,
        };
      },
      [IPC_COMMANDS.REPO_LIST_REFS]: () => clonedRefs,
      [IPC_COMMANDS.BOOKMARKS_LIST]: () => makeBookmarkStoreSnapshot(),
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);

      // 1) 从主壳切到 Bookmarks 视图，验证旧占位条已移除并由 Bookmarks Clone 按钮打开真实 CloneDialog
      const bookmarksTab = host.findByTestId(root, 'shell-view-tab-bookmarks');
      expect(bookmarksTab).not.toBeNull();
      host.dispatchEvent(bookmarksTab!, 'click');
      await flushAsyncTicks(10);

      const shellRoot = findShellRoot(root);
      expect(shellRoot.getAttribute('data-active-view')).toBe('bookmarks');
      expect(host.findByTestId(root, 'bookmarks-manager')).not.toBeNull();
      expect(host.findByTestId(root, 'clone-dialog-slot')).toBeNull();
      expect(host.findByTestId(root, 'clone-dialog')).toBeNull();

      // ----------------------------------------------------------------------
      // 场景 A：流式未知进度 + 确定进度 + 迟到/异 op 帧忽略 + 取消等待清理终态 + RetainedUncertain + 不打开仓库
      // ----------------------------------------------------------------------
      const cloneOpenBtn = host.findByTestId(root, 'bookmarks-clone-btn');
      expect(cloneOpenBtn).not.toBeNull();
      host.dispatchEvent(cloneOpenBtn!, 'click');
      await flushAsyncTicks(6);

      expect(host.findByTestId(root, 'clone-dialog')).not.toBeNull();

      const remoteInputA = host.findByTestId(root, 'clone-remote-url-input')!;
      const targetInputA = host.findByTestId(root, 'clone-target-path-input')!;
      const branchInputA = host.findByTestId(root, 'clone-branch-input')!;
      const authSelectA = host.findByTestId(root, 'clone-auth-mode-select')!;

      remoteInputA.value = 'https://github.com/turret-dev/demo-app.git';
      host.dispatchEvent(remoteInputA, 'input');
      targetInputA.value = '/tmp/turret-b08-clones/cancel-target';
      host.dispatchEvent(targetInputA, 'input');
      branchInputA.value = 'main';
      host.dispatchEvent(branchInputA, 'input');
      authSelectA.value = 'nonInteractive';
      host.dispatchEvent(authSelectA, 'change');
      flushSync();

      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushAsyncTicks(8);

      expect(cloneAttempts).toHaveLength(1);
      const attemptA = cloneAttempts[0];
      expect(attemptA.request.remoteUrl).toBe('https://github.com/turret-dev/demo-app.git');
      expect(attemptA.request.targetPath).toBe('/tmp/turret-b08-clones/cancel-target');
      expect(attemptA.request.branch).toBe('main');
      expect(attemptA.request.authMode).toBe('nonInteractive');
      expect(attemptA.request.operationId.length).toBeGreaterThan(0);

      // 推送未知总量进度帧：严禁伪造百分比
      attemptA.emit({
        kind: 'progress',
        operationId: attemptA.request.operationId,
        seq: 1,
        phase: 'Enumerating',
        percent: null,
        received: 17,
        total: null,
        message: 'Enumerating objects: 17',
      });
      flushSync();

      const progressElA = host.findByTestId(root, 'clone-progress');
      expect(progressElA).not.toBeNull();
      expect(progressElA!.getAttribute('data-indeterminate')).toBe('true');
      expect(host.getTextContent(host.findByTestId(root, 'clone-progress-phase')!)).toContain(
        '枚举对象',
      );
      const unknownPercentText = host.getTextContent(
        host.findByTestId(root, 'clone-progress-percent')!,
      );
      expect(unknownPercentText).toContain('未知进度');
      expect(unknownPercentText).not.toContain('%');
      expect(host.getTextContent(host.findByTestId(root, 'clone-progress-counts')!)).toContain(
        '17',
      );

      // 推送确定进度帧并验证阶段、百分比与计数更新
      attemptA.emit({
        kind: 'progress',
        operationId: attemptA.request.operationId,
        seq: 2,
        phase: 'Receiving',
        percent: 45,
        received: 45,
        total: 100,
        message: 'Receiving objects: 45% (45/100)',
      });
      flushSync();

      expect(progressElA!.getAttribute('data-indeterminate')).toBe('false');
      expect(host.getTextContent(host.findByTestId(root, 'clone-progress-phase')!)).toContain(
        '接收对象',
      );
      expect(host.getTextContent(host.findByTestId(root, 'clone-progress-percent')!)).toBe('45%');
      expect(host.getTextContent(host.findByTestId(root, 'clone-progress-counts')!)).toBe(
        '45 / 100',
      );

      // 注入旧 seq 与异 operationId 干扰帧：必须被严格忽略
      attemptA.emit({
        kind: 'progress',
        operationId: attemptA.request.operationId,
        seq: 2,
        phase: 'Resolving',
        percent: 99,
        received: 99,
        total: 100,
        message: 'stale duplicate seq',
      });
      attemptA.emit({
        kind: 'progress',
        operationId: 'foreign-clone-op-id',
        seq: 99,
        phase: 'CheckingOut',
        percent: 98,
        received: 98,
        total: 100,
        message: 'cross-operation frame',
      });
      flushSync();
      expect(host.getTextContent(host.findByTestId(root, 'clone-progress-percent')!)).toBe('45%');
      expect(host.getTextContent(host.findByTestId(root, 'clone-progress-phase')!)).toContain(
        '接收对象',
      );

      // 点击取消：必须调用 REPO_CLONE_CANCEL 并保持对话框等待清理终态，绝不提前关闭或打开仓库
      host.dispatchEvent(host.findByTestId(root, 'clone-cancel-btn')!, 'click');
      await flushAsyncTicks(6);

      expect(cloneCancelRequests).toHaveLength(1);
      expect(cloneCancelRequests[0].operationId).toBe(attemptA.request.operationId);
      expect(host.findByTestId(root, 'clone-dialog')!.getAttribute('data-status')).toBe(
        'cancelling',
      );
      expect(host.findByTestId(root, 'clone-cleanup-status')).toBeNull();
      expect(focusOpenCalls).toHaveLength(0);
      expect(repoStore.activeRepoId).toBeNull();

      // 推送 CleaningUp 与 RetainedUncertain 取消终态，核验保留路径展示且绝不打开仓库
      const retainedPath = '/tmp/turret-b08-clones/.turret-clone-tmp-uncertain';
      attemptA.emit({
        kind: 'progress',
        operationId: attemptA.request.operationId,
        seq: 3,
        phase: 'CleaningUp',
        percent: null,
        received: null,
        total: null,
        message: 'Cleaning temporary staging directory',
      });
      attemptA.emit({
        kind: 'cancelled',
        operationId: attemptA.request.operationId,
        seq: 4,
        cleanupStatus: 'RetainedUncertain',
        retainedTempPath: retainedPath,
      });
      attemptA.deferred.resolve({
        operationId: attemptA.request.operationId,
        terminalKind: 'cancelled',
        repoId: null,
        worktreePath: null,
        cleanupStatus: 'RetainedUncertain',
        retainedTempPath: retainedPath,
      });
      await flushAsyncTicks(10);

      expect(host.findByTestId(root, 'clone-dialog')!.getAttribute('data-status')).toBe(
        'cancelled',
      );
      const cleanupElA = host.findByTestId(root, 'clone-cleanup-status');
      expect(cleanupElA).not.toBeNull();
      expect(cleanupElA!.getAttribute('data-cleanup-status')).toBe('RetainedUncertain');
      expect(cleanupElA!.getAttribute('role')).toBe('alert');
      const retainedElA = host.findByTestId(root, 'clone-retained-path');
      expect(retainedElA).not.toBeNull();
      expect(host.getTextContent(retainedElA!)).toContain(retainedPath);
      expect(focusOpenCalls).toHaveLength(0);
      expect(repoStore.activeRepoId).toBeNull();
      expect(getActiveIpcChannelCount()).toBe(0);

      // 终态后安全关闭对话框，仍留在 Bookmarks 视图
      host.dispatchEvent(host.findByTestId(root, 'clone-close-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'clone-dialog')).toBeNull();
      expect(shellRoot.getAttribute('data-active-view')).toBe('bookmarks');

      // ----------------------------------------------------------------------
      // 场景 B：克隆失败展示脱敏错误与清理结果，绝不打开仓库
      // ----------------------------------------------------------------------
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-clone-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'clone-dialog')).not.toBeNull();

      const remoteInputB = host.findByTestId(root, 'clone-remote-url-input')!;
      const targetInputB = host.findByTestId(root, 'clone-target-path-input')!;
      remoteInputB.value = '/tmp/turret-b08-clones/missing-remote.git';
      host.dispatchEvent(remoteInputB, 'input');
      targetInputB.value = '/tmp/turret-b08-clones/fail-target';
      host.dispatchEvent(targetInputB, 'input');
      flushSync();

      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(cloneAttempts).toHaveLength(2);
      const attemptB = cloneAttempts[1];

      attemptB.emit({
        kind: 'failed',
        operationId: attemptB.request.operationId,
        seq: 1,
        error: {
          code: 'GitCliFailed',
          message: 'fatal: repository https://alice:secret-token-b08@example.com/r.git not found',
          retryable: false,
          details: null,
        },
        cleanupStatus: 'Cleaned',
        retainedTempPath: null,
      });
      attemptB.deferred.resolve({
        operationId: attemptB.request.operationId,
        terminalKind: 'failed',
        repoId: null,
        worktreePath: null,
        cleanupStatus: 'Cleaned',
        retainedTempPath: null,
      });
      await flushAsyncTicks(10);

      expect(host.findByTestId(root, 'clone-dialog')!.getAttribute('data-status')).toBe('failed');
      const errBannerB = host.findByTestId(root, 'clone-dialog-error');
      expect(errBannerB).not.toBeNull();
      const errTextB = host.getTextContent(errBannerB!);
      expect(errTextB).toContain('GitCliFailed');
      expect(errTextB).not.toContain('secret-token-b08');
      expect(
        host.findByTestId(root, 'clone-cleanup-status')!.getAttribute('data-cleanup-status'),
      ).toBe('Cleaned');
      expect(focusOpenCalls).toHaveLength(0);
      expect(repoStore.activeRepoId).toBeNull();
      expect(getActiveIpcChannelCount()).toBe(0);

      host.dispatchEvent(host.findByTestId(root, 'clone-close-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'clone-dialog')).toBeNull();

      // ----------------------------------------------------------------------
      // 场景 C：克隆成功自动关闭对话框并严格仅打开克隆仓库一次（忽略终态后追帧）
      // ----------------------------------------------------------------------
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-clone-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'clone-dialog')).not.toBeNull();

      const remoteInputC = host.findByTestId(root, 'clone-remote-url-input')!;
      const targetInputC = host.findByTestId(root, 'clone-target-path-input')!;
      remoteInputC.value = 'https://github.com/turret-dev/demo-app.git';
      host.dispatchEvent(remoteInputC, 'input');
      targetInputC.value = clonedWorktreePath;
      host.dispatchEvent(targetInputC, 'input');
      flushSync();

      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(cloneAttempts).toHaveLength(3);
      const attemptC = cloneAttempts[2];

      attemptC.emit({
        kind: 'progress',
        operationId: attemptC.request.operationId,
        seq: 1,
        phase: 'Receiving',
        percent: 80,
        received: 80,
        total: 100,
        message: 'Receiving objects: 80%',
      });
      attemptC.emit({
        kind: 'progress',
        operationId: attemptC.request.operationId,
        seq: 2,
        phase: 'CheckingOut',
        percent: 100,
        received: 100,
        total: 100,
        message: 'Updating files: 100%',
      });
      attemptC.emit({
        kind: 'completed',
        operationId: attemptC.request.operationId,
        seq: 3,
        repoId: clonedRepoId,
        worktreePath: clonedWorktreePath,
        canonicalGitDirPath: `${clonedWorktreePath}/.git`,
        stateVersion: 1,
      });
      // 终态后追帧 + 响应返回均不得导致重复打开仓库
      attemptC.emit({
        kind: 'completed',
        operationId: attemptC.request.operationId,
        seq: 4,
        repoId: clonedRepoId,
        worktreePath: clonedWorktreePath,
        canonicalGitDirPath: `${clonedWorktreePath}/.git`,
        stateVersion: 1,
      });
      attemptC.deferred.resolve({
        operationId: attemptC.request.operationId,
        terminalKind: 'completed',
        repoId: clonedRepoId,
        worktreePath: clonedWorktreePath,
        cleanupStatus: 'NotNeeded',
        retainedTempPath: null,
      });
      await flushAsyncTicks(16);

      expect(host.findByTestId(root, 'clone-dialog')).toBeNull();
      expect(focusOpenCalls).toHaveLength(1);
      expect(focusOpenCalls[0].path).toBe(clonedWorktreePath);
      expect(repoStore.activeRepoId).toBe(clonedRepoId);
      expect(shellRoot.getAttribute('data-active-view')).toBe('working_copy');
      expect(getActiveIpcChannelCount()).toBe(0);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // b09 (11D.4): 真实 App 壳 + 设置抽屉「仓库身份」页签 + RepoIdentity 全链路验收
  // --------------------------------------------------------------------------
  it('b09: opens Settings Repository Identity tab in real App shell, renders inherited origins, saves single-field patch with expectedConfigVersion/expectedCommonGitDirPath, handles partial failure readback, and reloads cleanly on repo switch', async () => {
    const repoAId = 'repo-b09-alpha';
    const repoBId = 'repo-b09-beta';
    const repoAPath = '/tmp/turret-b09/repo-alpha';
    const repoBPath = '/tmp/turret-b09/repo-beta-wt';

    const snapA = makeRepoSnapshot(repoAId, {
      stateVersion: 3,
      indexVersion: 3,
      worktreePath: repoAPath,
      headBranch: 'main',
      headOid: makeOid(901),
    });
    const refsA = makeRichRefsSnapshot(repoAId, {
      stateVersion: 3,
      headRef: 'refs/heads/main',
      headOid: makeOid(901),
    });

    const snapB = makeRepoSnapshot(repoBId, {
      stateVersion: 5,
      indexVersion: 5,
      worktreePath: repoBPath,
      headBranch: 'develop',
      headOid: makeOid(902),
    });
    const refsB = makeRichRefsSnapshot(repoBId, {
      stateVersion: 5,
      headRef: 'refs/heads/develop',
      headOid: makeOid(902),
    });

    let identityA: RepoIdentitySnapshot = {
      repoId: repoAId,
      gitDirPath: `${repoAPath}/.git`,
      commonGitDirPath: `${repoAPath}/.git`,
      sharesGitDir: false,
      configVersion: 'cfg-v1-sha256:alpha-initial',
      userName: {
        localValue: null,
        effectiveValue: 'Global Author',
        origin: 'Global',
      },
      userEmail: {
        localValue: null,
        effectiveValue: 'global@turret.example',
        origin: 'Global',
      },
      gpgSign: {
        localSetting: 'Inherit',
        effectiveEnabled: true,
        origin: 'Global',
      },
    };

    const identityB: RepoIdentitySnapshot = {
      repoId: repoBId,
      gitDirPath: '/tmp/turret-b09/main-repo/.git/worktrees/repo-beta-wt',
      commonGitDirPath: '/tmp/turret-b09/main-repo/.git',
      sharesGitDir: true,
      configVersion: 'cfg-v1-sha256:beta-initial',
      userName: {
        localValue: 'Beta Worktree Dev',
        effectiveValue: 'Beta Worktree Dev',
        origin: 'Local',
      },
      userEmail: {
        localValue: 'beta@turret.local',
        effectiveValue: 'beta@turret.local',
        origin: 'Local',
      },
      gpgSign: {
        localSetting: 'Disabled',
        effectiveEnabled: false,
        origin: 'Local',
      },
    };

    const getIdentityCalls: RepoIdentityRequest[] = [];
    const setIdentityCalls: RepoIdentityUpdateRequest[] = [];

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (args): WindowFocusResponse => {
        const req = readRequestArg<WindowFocusRequest>(args);
        if (req.path === repoAPath) {
          return {
            outcome: 'OpenedNew',
            windowLabel: 'main',
            repoId: repoAId,
            canonicalWorktreePath: repoAPath,
            canonicalGitDirPath: `${repoAPath}/.git`,
            snapshot: snapA,
          };
        }
        return {
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId: repoBId,
          canonicalWorktreePath: repoBPath,
          canonicalGitDirPath: '/tmp/turret-b09/main-repo/.git/worktrees/repo-beta-wt',
          snapshot: snapB,
        };
      },
      [IPC_COMMANDS.REPO_LIST_REFS]: (args) => {
        const req = readRequestArg<ListRefsRequest>(args);
        return req.repoId === repoBId ? refsB : refsA;
      },
      [IPC_COMMANDS.REPO_GET_IDENTITY]: (args): RepoIdentitySnapshot => {
        const req = readRequestArg<RepoIdentityRequest>(args);
        getIdentityCalls.push(req);
        return req.repoId === repoBId ? structuredClone(identityB) : structuredClone(identityA);
      },
      [IPC_COMMANDS.REPO_SET_IDENTITY]: (args): RepoIdentityUpdateResponse => {
        const req = readRequestArg<RepoIdentityUpdateRequest>(args);
        setIdentityCalls.push(req);

        // 第 1 次：仅更新 user.name 成功
        if (setIdentityCalls.length === 1) {
          const nextName = req.userName.op === 'set' ? req.userName.value : 'Unexpected';
          identityA = {
            ...identityA,
            configVersion: 'cfg-v1-sha256:alpha-v2',
            userName: {
              localValue: nextName,
              effectiveValue: nextName,
              origin: 'Local',
            },
          };
          return {
            repoId: req.repoId,
            operationId: req.operationId,
            allSucceeded: true,
            results: [
              {
                field: 'userName',
                gitConfigKey: 'user.name',
                requestedOp: 'set',
                succeeded: true,
                error: null,
              },
              {
                field: 'userEmail',
                gitConfigKey: 'user.email',
                requestedOp: 'keep',
                succeeded: true,
                error: null,
              },
              {
                field: 'gpgSign',
                gitConfigKey: 'commit.gpgSign',
                requestedOp: 'keep',
                succeeded: true,
                error: null,
              },
            ],
            snapshot: structuredClone(identityA),
          };
        }

        // 第 2 次：模拟部分失败（user.email 遇锁冲突失败，commit.gpgSign 写入成功，回读快照保持真实值）
        identityA = {
          ...identityA,
          configVersion: 'cfg-v1-sha256:alpha-v3',
          gpgSign: {
            localSetting: 'Disabled',
            effectiveEnabled: false,
            origin: 'Local',
          },
        };
        return {
          repoId: req.repoId,
          operationId: req.operationId,
          allSucceeded: false,
          results: [
            {
              field: 'userName',
              gitConfigKey: 'user.name',
              requestedOp: 'keep',
              succeeded: true,
              error: null,
            },
            {
              field: 'userEmail',
              gitConfigKey: 'user.email',
              requestedOp: 'set',
              succeeded: false,
              error: {
                code: 'ExternalLock',
                message: 'Unable to acquire .git/config.lock while updating user.email',
                retryable: true,
                details: { lockPath: `${repoAPath}/.git/config.lock` },
              },
            },
            {
              field: 'gpgSign',
              gitConfigKey: 'commit.gpgSign',
              requestedOp: 'set',
              succeeded: true,
              error: null,
            },
          ],
          snapshot: structuredClone(identityA),
        };
      },
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);

      // 1) 打开仓库 A，通过 Cmd+, 打开设置抽屉并切换到「仓库身份」页签
      await openRepoThroughToolbar(host, root, repoAPath);
      expect(repoStore.activeRepoId).toBe(repoAId);

      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: ',', code: 'Comma', metaKey: true }),
      );
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'settings-drawer')).not.toBeNull();

      const identityTab = host.findByTestId(root, 'settings-tab-identity');
      expect(identityTab).not.toBeNull();
      host.dispatchEvent(identityTab!, 'click');
      await flushAsyncTicks(12);

      // 2) 校验真实 RepoIdentity 挂载并展示继承来源与生效值
      const panel = host.findByTestId(root, 'repo-identity-panel');
      expect(panel).not.toBeNull();
      expect(panel!.getAttribute('data-repo-id')).toBe(repoAId);
      expect(getIdentityCalls.some((c) => c.repoId === repoAId)).toBe(true);
      expect(host.findByTestId(root, 'repo-identity-shared-notice')).toBeNull();

      expect(
        host.findByTestId(root, 'repo-identity-userName-origin')!.getAttribute('data-origin'),
      ).toBe('Global');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-origin')!),
      ).toContain('继承自全局配置');
      expect(
        host.findByTestId(root, 'repo-identity-userEmail-origin')!.getAttribute('data-origin'),
      ).toBe('Global');
      expect(
        host.findByTestId(root, 'repo-identity-gpgSign-origin')!.getAttribute('data-origin'),
      ).toBe('Global');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Global Author');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userEmail-effective')!),
      ).toContain('global@turret.example');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-gpgSign-effective')!),
      ).toContain('已启用');
      expect(host.findByTestId(root, 'repo-identity-save-btn')!.disabled).toBe(true);

      // 3) 只改一项（user.name）保存，验证请求严格携带 expectedConfigVersion / expectedCommonGitDirPath 与 Q11 7 键白名单
      const userNameInput = host.findByTestId(root, 'repo-identity-userName-input')!;
      userNameInput.value = 'RepoA Local Name';
      host.dispatchEvent(userNameInput, 'input');
      flushSync();

      expect(host.findByTestId(root, 'repo-identity-userName-mode')!.value).toBe('set');
      expect(host.findByTestId(root, 'repo-identity-userEmail-mode')!.value).toBe('keep');
      expect(host.findByTestId(root, 'repo-identity-gpgSign-mode')!.value).toBe('keep');
      expect(host.findByTestId(root, 'repo-identity-save-btn')!.disabled).toBe(false);

      host.dispatchEvent(host.findByTestId(root, 'repo-identity-save-btn')!, 'click');
      await flushAsyncTicks(12);

      expect(setIdentityCalls).toHaveLength(1);
      const req1 = setIdentityCalls[0];
      expect(req1.repoId).toBe(repoAId);
      expect(req1.expectedConfigVersion).toBe('cfg-v1-sha256:alpha-initial');
      expect(req1.expectedCommonGitDirPath).toBe(`${repoAPath}/.git`);
      expect(req1.userName).toEqual({ op: 'set', value: 'RepoA Local Name' });
      expect(req1.userEmail).toEqual({ op: 'keep' });
      expect(req1.gpgSign).toEqual({ op: 'keep' });
      expect(Object.keys(req1).sort()).toEqual([
        'expectedCommonGitDirPath',
        'expectedConfigVersion',
        'gpgSign',
        'operationId',
        'repoId',
        'userEmail',
        'userName',
      ]);

      expect(
        host.findByTestId(root, 'repo-identity-userName-origin')!.getAttribute('data-origin'),
      ).toBe('Local');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('RepoA Local Name');
      expect(
        host.findByTestId(root, 'repo-identity-userEmail-origin')!.getAttribute('data-origin'),
      ).toBe('Global');
      expect(
        host.findByTestId(root, 'repo-identity-result-userName')!.getAttribute('data-succeeded'),
      ).toBe('true');

      // 4) 部分失败回读：user.email 写入失败、commit.gpgSign 成功，界面逐项汇报并以快照回读真实值
      const userEmailInput = host.findByTestId(root, 'repo-identity-userEmail-input')!;
      userEmailInput.value = 'locked-fail@turret.local';
      host.dispatchEvent(userEmailInput, 'input');
      const gpgSignSelect = host.findByTestId(root, 'repo-identity-gpgSign-select')!;
      gpgSignSelect.value = 'Disabled';
      host.dispatchEvent(gpgSignSelect, 'change');
      flushSync();

      host.dispatchEvent(host.findByTestId(root, 'repo-identity-save-btn')!, 'click');
      await flushAsyncTicks(12);

      expect(setIdentityCalls).toHaveLength(2);
      expect(setIdentityCalls[1].expectedConfigVersion).toBe('cfg-v1-sha256:alpha-v2');
      expect(setIdentityCalls[1].userName).toEqual({ op: 'keep' });
      expect(setIdentityCalls[1].userEmail).toEqual({
        op: 'set',
        value: 'locked-fail@turret.local',
      });
      expect(setIdentityCalls[1].gpgSign).toEqual({ op: 'set', value: 'Disabled' });

      expect(host.findByTestId(root, 'repo-identity-error')!.getAttribute('data-error-code')).toBe(
        'PartialFailure',
      );
      const emailResultEl = host.findByTestId(root, 'repo-identity-result-userEmail')!;
      expect(emailResultEl.getAttribute('data-succeeded')).toBe('false');
      expect(emailResultEl.getAttribute('data-error-code')).toBe('ExternalLock');
      expect(
        host.findByTestId(root, 'repo-identity-result-gpgSign')!.getAttribute('data-succeeded'),
      ).toBe('true');

      // 真实回读：user.email 仍显示全局生效值（绝不伪造成功），commit.gpgSign 更新为已禁用
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userEmail-effective')!),
      ).toContain('global@turret.example');
      expect(
        host.findByTestId(root, 'repo-identity-userEmail-origin')!.getAttribute('data-origin'),
      ).toBe('Global');
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-gpgSign-effective')!),
      ).toContain('已禁用');
      expect(
        host.findByTestId(root, 'repo-identity-gpgSign-origin')!.getAttribute('data-origin'),
      ).toBe('Local');

      // 5) 在仓库 A 输入未保存草稿后切仓至 linked worktree 仓库 B：自动丢弃旧仓草稿、重拉新仓身份并展示共享提示
      const draftNameInput = host.findByTestId(root, 'repo-identity-userName-input')!;
      draftNameInput.value = 'Unsaved RepoA Draft Should Drop';
      host.dispatchEvent(draftNameInput, 'input');
      flushSync();
      expect(host.findByTestId(root, 'repo-identity-panel')!.getAttribute('data-dirty')).toBe(
        'true',
      );

      // 越过 ToolbarController 默认 80ms 防双触发窗口，确保再次点击 Open Repo 可正常弹出路径输入框
      await sleepMs(95);
      await openRepoThroughToolbar(host, root, repoBPath);
      await flushAsyncTicks(12);

      expect(repoStore.activeRepoId).toBe(repoBId);
      expect(getIdentityCalls.some((c) => c.repoId === repoBId)).toBe(true);
      const reloadedPanel = host.findByTestId(root, 'repo-identity-panel')!;
      expect(reloadedPanel.getAttribute('data-repo-id')).toBe(repoBId);
      expect(reloadedPanel.getAttribute('data-dirty')).toBe('false');
      expect(host.findByTestId(root, 'repo-identity-userName-input')!.value).toBe(
        'Beta Worktree Dev',
      );
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userEmail-effective')!),
      ).toContain('beta@turret.local');
      const sharedNotice = host.findByTestId(root, 'repo-identity-shared-notice');
      expect(sharedNotice).not.toBeNull();
      expect(sharedNotice!.getAttribute('data-common-git-dir')).toBe(
        '/tmp/turret-b09/main-repo/.git',
      );
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // b08 R2 (P1-07 / P1-08 / P1-09 / P2-05): 原生菜单与快捷键、原生关窗协调、交付身份核验与分组隔离
  // --------------------------------------------------------------------------
  it('b08 R2: wires file.clone_repo native menu & Cmd+Shift+N, prevents addFolderId leak, coordinates native window close on in-flight clone, rejects drifted repoId on open, and surfaces folder bookmark save error', async () => {
    const folders = [
      { id: 'folder-work', name: 'Work', parentId: null, sortOrder: 0 },
      { id: 'folder-oss', name: 'OSS', parentId: null, sortOrder: 1 },
    ];
    const bookmarkSnap: BookmarkStoreSnapshot = {
      ...makeBookmarkStoreSnapshot(),
      folders,
    };

    interface CapturedClone {
      request: CloneRepoRequest;
      emit: (frame: CloneStreamFrame) => void;
      deferred: Deferred<CloneRepoResponse>;
    }
    const clones: CapturedClone[] = [];
    const cancels: CloneCancelRequest[] = [];
    const focusCalls: WindowFocusRequest[] = [];
    const bookmarkMutations: unknown[] = [];

    let openMode: 'drift' | 'match_with_folder_err' = 'drift';
    const expectedClonedRepoId = 'repo-b08-r2-expected';
    const driftedRepoId = 'repo-b08-r2-drifted-other';
    const clonedPath = '/tmp/turret-b08-r2/target-repo';
    const expectedSnap = makeRepoSnapshot(expectedClonedRepoId, {
      stateVersion: 1,
      indexVersion: 1,
      worktreePath: clonedPath,
      headBranch: 'main',
      headOid: makeOid(819),
    });
    const driftedSnap = makeRepoSnapshot(driftedRepoId, {
      stateVersion: 1,
      indexVersion: 1,
      worktreePath: clonedPath,
      headBranch: 'main',
      headOid: makeOid(820),
    });

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.BOOKMARKS_LIST]: () => structuredClone(bookmarkSnap),
      [IPC_COMMANDS.BOOKMARKS_MUTATE]: (args) => {
        bookmarkMutations.push(args);
        const err: CommandError = {
          code: 'IoError',
          message: 'simulated bookmark folder write error',
          retryable: true,
          details: null,
        };
        throw err;
      },
      [IPC_COMMANDS.REPO_CLONE]: (args) => {
        const request = readRequestArg<CloneRepoRequest>(args);
        const emit = readCloneEventChannelOnMessage(args);
        expect(emit).not.toBeNull();
        const deferred = createDeferred<CloneRepoResponse>();
        clones.push({ request, emit: emit!, deferred });
        return deferred.promise;
      },
      [IPC_COMMANDS.REPO_CLONE_CANCEL]: (args): CloneCancelResponse => {
        const request = readRequestArg<CloneCancelRequest>(args);
        cancels.push(request);
        return {
          operationId: request.operationId,
          accepted: true,
          alreadyTerminal: false,
          cleanupStatus: 'Cleaned',
          retainedTempPath: null,
        };
      },
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (args): WindowFocusResponse => {
        const request = readRequestArg<WindowFocusRequest>(args);
        focusCalls.push(request);
        if (openMode === 'drift') {
          return {
            outcome: 'OpenedNew',
            windowLabel: 'main',
            repoId: driftedRepoId,
            canonicalWorktreePath: clonedPath,
            canonicalGitDirPath: `${clonedPath}/.git`,
            snapshot: driftedSnap,
          };
        }
        return {
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId: expectedClonedRepoId,
          canonicalWorktreePath: clonedPath,
          canonicalGitDirPath: `${clonedPath}/.git`,
          snapshot: expectedSnap,
        };
      },
      [IPC_COMMANDS.REPO_LIST_REFS]: () =>
        makeRichRefsSnapshot(expectedClonedRepoId, {
          stateVersion: 1,
          headRef: 'refs/heads/main',
          headOid: makeOid(819),
        }),
    });
    setIpcTransportAdapter(transport);

    let closeRequestedHandler:
      | ((event: { preventDefault: () => void }) => Promise<void> | void)
      | null = null;
    let destroyCalls = 0;
    let closeCalls = 0;

    const mockBridge: NativeWindowBridge = {
      readGeometry: async () => ({
        displayId: 'display-main',
        x: 100,
        y: 100,
        width: 1280,
        height: 800,
        scaleFactor: 2,
      }),
      listMonitors: async () => [
        {
          displayId: 'display-main',
          x: 0,
          y: 0,
          width: 1920,
          height: 1080,
          scaleFactor: 2,
          isPrimary: true,
        },
      ],
      applyGeometry: async () => {},
      minimize: async () => {},
      destroy: async () => {
        destroyCalls += 1;
      },
      close: async () => {
        closeCalls += 1;
      },
      onResized: async () => () => {},
      onMoved: async () => () => {},
      onScaleChanged: async () => () => {},
      onCloseRequested: async (handler) => {
        closeRequestedHandler = handler;
        return () => {
          closeRequestedHandler = null;
        };
      },
    };

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: mockBridge },
      });
      await flushAsyncTicks(12);

      // 1) D-R1-P1-08：原生菜单派发 file.clone_repo 可打开 CloneDialog，再按 Cmd+Shift+N 不重复重置
      expect(actionsStore.hasHandler('file.clone_repo')).toBe(true);
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId: null,
        stateVersion: null,
        seq: 901,
        payload: {
          actionId: 'file.clone_repo',
          repoId: null,
          invocationId: 'inv-clone-menu-1',
          windowLabel: 'main',
          selectionEpoch: repoStore.selectionGeneration,
        },
      });
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'clone-dialog')).not.toBeNull();

      // 关闭后再等待超过 Toolbar 默认 80ms 防双触发窗口后用快捷键 Cmd+Shift+N 唤起，确认双入口同源可用
      host.dispatchEvent(host.findByTestId(root, 'clone-close-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'clone-dialog')).toBeNull();

      await sleepMs(95);
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: 'N', code: 'KeyN', metaKey: true, shiftKey: true }),
      );
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'clone-dialog')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'clone-close-btn')!, 'click');
      await flushAsyncTicks(6);

      // 2) D-R1-P2-05：在 Bookmarks 添加表单选择分组后点取消，再点 Clone 绝不沿用已取消分组
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-bookmarks')!, 'click');
      await flushAsyncTicks(10);
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-toggle-add-btn')!, 'click');
      await flushAsyncTicks(4);
      const addFolderSel = host.findByTestId(root, 'bookmarks-add-folder-select')!;
      addFolderSel.value = 'folder-work';
      host.dispatchEvent(addFolderSel, 'change');
      flushSync();
      // 点击添加表单内的取消按钮
      const addForm = host.findByTestId(root, 'bookmarks-add-form')!;
      const cancelAddBtn = Array.from(addForm.querySelectorAll('button')).find(
        (btn) => host.getTextContent(btn).trim() === '取消',
      );
      expect(cancelAddBtn).not.toBeNull();
      host.dispatchEvent(cancelAddBtn!, 'click');
      await flushAsyncTicks(6);

      host.dispatchEvent(host.findByTestId(root, 'bookmarks-clone-btn')!, 'click');
      await flushAsyncTicks(6);
      const cloneFolderSel = host.findByTestId(root, 'clone-folder-select')!;
      expect(cloneFolderSel).not.toBeNull();
      expect(cloneFolderSel.value).toBe('');

      // 3) D-R1-P1-07：启动在途克隆，随后触发原生窗口关闭 -> 拦截销毁、取消并等待终态；RetainedUncertain 暂缓关窗
      const remoteInput1 = host.findByTestId(root, 'clone-remote-url-input')!;
      const targetInput1 = host.findByTestId(root, 'clone-target-path-input')!;
      remoteInput1.value = 'https://example.invalid/slow.git';
      host.dispatchEvent(remoteInput1, 'input');
      targetInput1.value = '/tmp/turret-b08-r2/close-wait';
      host.dispatchEvent(targetInput1, 'input');
      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(clones).toHaveLength(1);
      expect(closeRequestedHandler).not.toBeNull();

      let prevented = false;
      const closePromise = Promise.resolve(
        closeRequestedHandler!({
          preventDefault: () => {
            prevented = true;
          },
        }),
      );
      await flushAsyncTicks(8);
      expect(prevented).toBe(true);
      expect(destroyCalls).toBe(0);
      expect(closeCalls).toBe(0);
      expect(cancels).toHaveLength(1);
      expect(cancels[0].operationId).toBe(clones[0].request.operationId);

      // 推送 RetainedUncertain 取消终态 -> 必须中止关闭窗口，保持对话框可见提示保留路径
      clones[0].emit({
        kind: 'cancelled',
        operationId: clones[0].request.operationId,
        seq: 1,
        cleanupStatus: 'RetainedUncertain',
        retainedTempPath: '/tmp/turret-b08-r2/.turret-clone-tmp-uncertain',
      });
      clones[0].deferred.resolve({
        operationId: clones[0].request.operationId,
        terminalKind: 'cancelled',
        repoId: null,
        worktreePath: null,
        cleanupStatus: 'RetainedUncertain',
        retainedTempPath: '/tmp/turret-b08-r2/.turret-clone-tmp-uncertain',
      });
      await closePromise;
      await flushAsyncTicks(8);
      expect(destroyCalls).toBe(0);
      expect(host.findByTestId(root, 'clone-retained-path')).not.toBeNull();

      // 关闭旧弹窗后测试 D-R1-P1-09（交付 repoId 漂移拦截）
      host.dispatchEvent(host.findByTestId(root, 'clone-close-btn')!, 'click');
      await flushAsyncTicks(6);

      openMode = 'drift';
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-clone-btn')!, 'click');
      await flushAsyncTicks(6);
      const remoteInput2 = host.findByTestId(root, 'clone-remote-url-input')!;
      const targetInput2 = host.findByTestId(root, 'clone-target-path-input')!;
      const folderSel2 = host.findByTestId(root, 'clone-folder-select')!;
      remoteInput2.value = 'https://example.invalid/drift.git';
      host.dispatchEvent(remoteInput2, 'input');
      targetInput2.value = clonedPath;
      host.dispatchEvent(targetInput2, 'input');
      folderSel2.value = 'folder-oss';
      host.dispatchEvent(folderSel2, 'change');
      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushAsyncTicks(8);

      clones[1].emit({
        kind: 'completed',
        operationId: clones[1].request.operationId,
        seq: 1,
        repoId: expectedClonedRepoId,
        worktreePath: clonedPath,
        canonicalGitDirPath: `${clonedPath}/.git`,
        stateVersion: 1,
      });
      clones[1].deferred.resolve({
        operationId: clones[1].request.operationId,
        terminalKind: 'completed',
        repoId: expectedClonedRepoId,
        worktreePath: clonedPath,
        cleanupStatus: 'NotNeeded',
        retainedTempPath: null,
      });
      await flushAsyncTicks(12);

      // 身份漂移时绝不切换 activeRepoId、绝不登记错位仓库到书签分组，且给出冲突提示
      expect(repoStore.activeRepoId).toBeNull();
      expect(bookmarkMutations).toHaveLength(0);
      expect(host.getTextContent(root)).toContain(driftedRepoId);

      // 4) D-R1-P2-05：身份匹配但分组书签保存失败时，打开仓库同时明确提示分组保存失败（不静默忽略）
      openMode = 'match_with_folder_err';
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-clone-btn')!, 'click');
      await flushAsyncTicks(6);
      const remoteInput3 = host.findByTestId(root, 'clone-remote-url-input')!;
      const targetInput3 = host.findByTestId(root, 'clone-target-path-input')!;
      const folderSel3 = host.findByTestId(root, 'clone-folder-select')!;
      remoteInput3.value = 'https://example.invalid/ok.git';
      host.dispatchEvent(remoteInput3, 'input');
      targetInput3.value = clonedPath;
      host.dispatchEvent(targetInput3, 'input');
      folderSel3.value = 'folder-oss';
      host.dispatchEvent(folderSel3, 'change');
      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushAsyncTicks(8);

      clones[2].emit({
        kind: 'completed',
        operationId: clones[2].request.operationId,
        seq: 1,
        repoId: expectedClonedRepoId,
        worktreePath: clonedPath,
        canonicalGitDirPath: `${clonedPath}/.git`,
        stateVersion: 1,
      });
      clones[2].deferred.resolve({
        operationId: clones[2].request.operationId,
        terminalKind: 'completed',
        repoId: expectedClonedRepoId,
        worktreePath: clonedPath,
        cleanupStatus: 'NotNeeded',
        retainedTempPath: null,
      });
      await flushAsyncTicks(14);

      expect(repoStore.activeRepoId).toBe(expectedClonedRepoId);
      expect(bookmarkMutations).toHaveLength(1);
      expect(host.getTextContent(root)).toContain('保存到指定书签分组失败');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // b09 R2 (P2-04 & P1-12): 身份保存期间防关闭设置丢失结果 + 双独立窗口隔离与重开回读
  // --------------------------------------------------------------------------
  it('b09 R2: blocks closing or switching settings tab while identity save is in-flight, and preserves independent repo identity on separate window allocation and reopen', async () => {
    const repoAId = 'repo-b09-r2-a';
    const repoAPath = '/tmp/turret-b09-r2/repo-a';
    const repoBId = 'repo-b09-r2-b';
    const repoBPath = '/tmp/turret-b09-r2/repo-b';

    const snapA = makeRepoSnapshot(repoAId, {
      stateVersion: 2,
      indexVersion: 2,
      worktreePath: repoAPath,
      headBranch: 'main',
      headOid: makeOid(910),
    });
    const snapB = makeRepoSnapshot(repoBId, {
      stateVersion: 4,
      indexVersion: 4,
      worktreePath: repoBPath,
      headBranch: 'main',
      headOid: makeOid(911),
    });

    let identityA: RepoIdentitySnapshot = {
      repoId: repoAId,
      gitDirPath: `${repoAPath}/.git`,
      commonGitDirPath: `${repoAPath}/.git`,
      sharesGitDir: false,
      configVersion: 'cfg-v1-sha256:r2-a-1',
      userName: { localValue: null, effectiveValue: 'Global A', origin: 'Global' },
      userEmail: { localValue: null, effectiveValue: 'global@turret.example', origin: 'Global' },
      gpgSign: { localSetting: 'Inherit', effectiveEnabled: true, origin: 'Global' },
    };
    const identityB: RepoIdentitySnapshot = {
      repoId: repoBId,
      gitDirPath: `${repoBPath}/.git`,
      commonGitDirPath: `${repoBPath}/.git`,
      sharesGitDir: false,
      configVersion: 'cfg-v1-sha256:r2-b-1',
      userName: { localValue: 'Window B Dev', effectiveValue: 'Window B Dev', origin: 'Local' },
      userEmail: { localValue: 'b@turret.local', effectiveValue: 'b@turret.local', origin: 'Local' },
      gpgSign: { localSetting: 'Disabled', effectiveEnabled: false, origin: 'Local' },
    };

    const saveDeferred = createDeferred<RepoIdentityUpdateResponse>();
    const focusResponses: WindowFocusResponse[] = [];

    const { transport } = createMockAppTransport({
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (args): WindowFocusResponse => {
        const req = readRequestArg<WindowFocusRequest>(args);
        if (req.path === repoAPath) {
          const resp: WindowFocusResponse = {
            outcome: 'OpenedNew',
            windowLabel: 'main',
            repoId: repoAId,
            canonicalWorktreePath: repoAPath,
            canonicalGitDirPath: `${repoAPath}/.git`,
            snapshot: snapA,
          };
          focusResponses.push(resp);
          return resp;
        }
        // 生产多窗语义：当 main 窗口已有 repoA 时，打开独立仓库 B 分配独立窗口 label 'repo-2'
        const resp: WindowFocusResponse = {
          outcome: 'OpenedNew',
          windowLabel: 'repo-2',
          repoId: repoBId,
          canonicalWorktreePath: repoBPath,
          canonicalGitDirPath: `${repoBPath}/.git`,
          snapshot: snapB,
        };
        focusResponses.push(resp);
        return resp;
      },
      [IPC_COMMANDS.REPO_LIST_REFS]: (args) => {
        const req = readRequestArg<ListRefsRequest>(args);
        return makeRichRefsSnapshot(req.repoId, {
          stateVersion: req.repoId === repoBId ? 4 : 2,
          headRef: 'refs/heads/main',
          headOid: makeOid(req.repoId === repoBId ? 911 : 910),
        });
      },
      [IPC_COMMANDS.REPO_GET_IDENTITY]: (args): RepoIdentitySnapshot => {
        const req = readRequestArg<RepoIdentityRequest>(args);
        return req.repoId === repoBId ? structuredClone(identityB) : structuredClone(identityA);
      },
      [IPC_COMMANDS.REPO_SET_IDENTITY]: () => saveDeferred.promise,
    });
    setIpcTransportAdapter(transport);

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientApp = await compileClientSvelteComponent<AppMountProps>(
        'src/App.svelte',
        host.renderer,
      );
      mounted = mount(ClientApp, {
        target: root,
        renderer: host.renderer,
        props: { windowLabel: 'main', windowBridge: null },
      });
      await flushAsyncTicks(12);

      // 1) 在 main 窗口打开 repoA 并进入仓库身份页签发起保存（挂起中）
      await openRepoThroughToolbar(host, root, repoAPath);
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: ',', code: 'Comma', metaKey: true }),
      );
      await flushAsyncTicks(8);
      host.dispatchEvent(host.findByTestId(root, 'settings-tab-identity')!, 'click');
      await flushAsyncTicks(10);

      const nameInput = host.findByTestId(root, 'repo-identity-userName-input')!;
      nameInput.value = 'Saved Alice A';
      host.dispatchEvent(nameInput, 'input');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'repo-identity-save-btn')!, 'click');
      await flushAsyncTicks(6);

      // D-R1-P2-04：保存进行中禁用「关闭设置」按钮且按 Cmd+, 不关闭抽屉
      const closeSettingsBtn = host.findByTestId(root, 'settings-close-btn')!;
      expect(closeSettingsBtn.disabled).toBe(true);
      host.dispatchEvent(closeSettingsBtn, 'click');
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: ',', code: 'Comma', metaKey: true }),
      );
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'settings-drawer')).not.toBeNull();
      expect(host.findByTestId(root, 'repo-identity-panel')).not.toBeNull();

      // 保存完成：结果完整呈现且恢复可关闭
      identityA = {
        ...identityA,
        configVersion: 'cfg-v1-sha256:r2-a-2',
        userName: { localValue: 'Saved Alice A', effectiveValue: 'Saved Alice A', origin: 'Local' },
      };
      saveDeferred.resolve({
        repoId: repoAId,
        operationId: 'op-b09-r2-save-a',
        allSucceeded: true,
        results: [
          {
            field: 'userName',
            gitConfigKey: 'user.name',
            requestedOp: 'set',
            succeeded: true,
            error: null,
          },
          {
            field: 'userEmail',
            gitConfigKey: 'user.email',
            requestedOp: 'keep',
            succeeded: true,
            error: null,
          },
          {
            field: 'gpgSign',
            gitConfigKey: 'commit.gpgSign',
            requestedOp: 'keep',
            succeeded: true,
            error: null,
          },
        ],
        snapshot: structuredClone(identityA),
      });
      await flushAsyncTicks(10);

      expect(host.findByTestId(root, 'repo-identity-success')).not.toBeNull();
      expect(host.findByTestId(root, 'settings-close-btn')!.disabled).toBe(false);

      // 2) 打开 repoB 时后端分配独立窗口 'repo-2'：main 窗口保持 repoA 不被串改，同时验证重开设置回读 repoA 身份一致
      await sleepMs(95);
      await openRepoThroughToolbar(host, root, repoBPath);
      await flushAsyncTicks(10);

      expect(focusResponses.some((r) => r.repoId === repoBId && r.windowLabel === 'repo-2')).toBe(
        true,
      );
      expect(repoStore.activeRepoId).toBe(repoAId);

      // 关闭并重新打开设置，确认回读的 repoA 身份仍为刚保存的 'Saved Alice A'
      host.dispatchEvent(host.findByTestId(root, 'settings-close-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'settings-drawer')).toBeNull();

      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: ',', code: 'Comma', metaKey: true }),
      );
      await flushAsyncTicks(10);
      expect(
        host.getTextContent(host.findByTestId(root, 'repo-identity-userName-effective')!),
      ).toContain('Saved Alice A');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});
