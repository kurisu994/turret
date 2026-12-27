// M1.1 · 波次 11I 端到端 UI 集成验收套件（R2 定向收口强化版）
//
// 严格挂载真实生产 `src/App.svelte`，基于冻结 IPC 契约与内存渲染宿主端到端串联 11I 全部交互闭环：
// 1. Bookmarks 慢速 Clone 传输中断（取消清树、无假书签、迟到帧忽略）-> 同路径物理交付漂移拦截（纯净 requestId）-> 同源完整重克、唯一 recent 与分组登记；
// 2. 真实双窗口归属隔离（'main' 请求打开 repoB 返回独立 'repo-win-b' 不覆盖 'main' 状态与草稿；冷启动独立挂载 'repo-win-b' 通过 window.bound_repo_snapshot 绑定 repoB），
//    分别校验两仓 REPO_SET_IDENTITY 与 REPO_COMMIT 完整出站载荷；
// 3. 符合真实后端的 Amend & Publish 基线（已推送 main 验风险提示与原稿可逆；单击 feat/preview 不改 HEAD；双击无上游 feat/11i-work 无虚假已推送警告、仅改说明 Amend 并 Publish）；
// 4. 生产事件名 'turret:repo-snapshot-updated' 同仓正例生效 + 异仓高版本与旧版本过滤；Pull Merge / Pull --rebase 完整冲突 -> Stage All 暂存解决 -> Continue 正式 ACTION_DISPATCH 与 refs 三方一致。

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
  DEFAULT_DIFF_THRESHOLDS,
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX,
  emitLocalIpcEvent,
  getActiveIpcChannelCount,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type CommandError,
  type DiffRequest,
  type DiffResponse,
  type IpcTransportAdapter,
  type LayoutSnapshot,
  type PingRequest,
  type PingResponse,
  type RepoSnapshot,
  type WindowKind,
} from '$lib/ipc';
import type {
  AmendBaselineResponse,
  BookmarkMutationRequest,
  BookmarkStoreSnapshot,
  BranchOperationResponse,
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
  ListRefsRequest,
  PullRequest,
  PushRequest,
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
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  createMockKeyboardEvent,
  flushMicrotasks,
  flushSync,
  makeSnapshot,
  mount,
  unmount,
  type TestElementNode,
} from './a-shared';

interface AppMountProps extends Record<string, unknown> {
  windowLabel?: string;
}

interface Deferred<T> {
  promise: Promise<T>;
  resolve: (value: T) => void;
  reject: (reason?: unknown) => void;
}

interface RecordedCommitRequest {
  repoId: string;
  subject: string;
  body: string;
  amend: boolean;
  noVerify: boolean;
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

interface RecordedStageRequest {
  repoId: string;
  paths: string[];
  expectedStateVersion: number;
  expectedIndexVersion: number;
}

interface RecordedActionDispatch {
  actionId: string;
  repoId: string | null;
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

function readArgString(
  args: Record<string, unknown> | undefined,
  key: string,
): string | null {
  const raw: unknown = args ? Reflect.get(args, key) : undefined;
  return typeof raw === 'string' ? raw : null;
}

function readSyncChannelEmit(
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

function readCloneChannelEmit(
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

/** 可控单调逻辑时钟（I-R1-P2-01：彻底替代真实 setTimeout 睡眠，稳定跨过工具栏 80ms 去重窗口） */
let logicalDateNowMs = 1_766_400_000_000;
let logicalPerfNowMs = 1_000;

function installLogicalClock(): void {
  logicalDateNowMs = 1_766_400_000_000;
  logicalPerfNowMs = 1_000;
  vi.spyOn(Date, 'now').mockImplementation(() => logicalDateNowMs);
  if (typeof performance !== 'undefined' && typeof performance.now === 'function') {
    vi.spyOn(performance, 'now').mockImplementation(() => logicalPerfNowMs);
  }
}

function advanceLogicalClockMs(deltaMs: number): void {
  logicalDateNowMs += deltaMs;
  logicalPerfNowMs += deltaMs;
}

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, '0');
}

function makeBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-ui-11i-app-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.49.0',
    diffThresholds: { ...DEFAULT_DIFF_THRESHOLDS },
  };
}

function makeRepoSnap(
  repoId: string,
  overrides: Partial<RepoSnapshot> = {},
): RepoSnapshot {
  const worktreePath = overrides.worktreePath ?? `/tmp/turret-11i/${repoId}`;
  const gitDirPath = overrides.gitDirPath ?? `${worktreePath}/.git`;
  return makeSnapshot({
    repoId,
    worktreePath,
    gitDirPath,
    stateVersion: 1,
    indexVersion: 1,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: makeOid(101),
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [],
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

function makeRefEntry(
  shortName: string,
  oid: string,
  opts: Partial<RefEntry> = {},
): RefEntry {
  return {
    fullName: opts.fullName ?? `refs/heads/${shortName}`,
    shortName,
    kind: opts.kind ?? 'LocalBranch',
    targetOid: oid,
    isHead: opts.isHead ?? false,
    upstreamFullName: opts.upstreamFullName ?? null,
    aheadBehind: opts.aheadBehind ?? null,
    remoteName: opts.remoteName ?? null,
  };
}

function makeCommitEntry(
  oid: string,
  subject: string,
  authorName: string,
  authorEmail: string,
  isHead: boolean,
  parentOids: string[] = [makeOid(1)],
): CommitSummaryEntry {
  return {
    oid,
    shortOid: oid.slice(0, 7),
    parentOids,
    subject,
    authorName,
    authorEmail,
    authorTimestampSec: 1_766_400_000,
    committerTimestampSec: 1_766_400_000,
    refBadges: [],
    isHead,
    isMerge: parentOids.length > 1,
    isRoot: parentOids.length === 0,
  };
}

function makeCommitDetail(
  repoId: string,
  requestId: string,
  entry: CommitSummaryEntry,
): CommitDetailResponse {
  return {
    repoId,
    requestId,
    commitOid: entry.oid,
    selectedParentOid: entry.parentOids[0] ?? null,
    parentOids: [...entry.parentOids],
    parents: entry.parentOids.map((pid) => ({
      oid: pid,
      shortOid: pid.slice(0, 7),
      subject: 'parent commit',
    })),
    subject: entry.subject,
    body: '',
    authorName: entry.authorName,
    authorEmail: entry.authorEmail,
    authorTimestampSec: entry.authorTimestampSec,
    committerName: entry.authorName,
    committerEmail: entry.authorEmail,
    committerTimestampSec: entry.committerTimestampSec,
    refBadges: [...entry.refBadges],
    files: [],
  };
}

function makeSimpleDiff(req: DiffRequest): DiffResponse {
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
    sourceFingerprint: `fp-11i-${req.repoPath}`,
    totalLines: 0,
    totalBytes: 0,
    maxLineChars: 0,
    summaryOnly: false,
    truncatedReasons: [],
    oldMode: null,
    newMode: null,
    oldPath: null,
    newPath: null,
    hunkCount: 0,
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

function create11ITransport(
  handlers: Partial<
    Record<string, (args: Record<string, unknown> | undefined) => unknown | Promise<unknown>>
  >,
): IpcTransportAdapter {
  return {
    async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
      const custom = handlers[command];
      if (custom !== undefined) {
        return asIpcResult<T>(await custom(args));
      }
      if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
        return asIpcResult<T>(makeBootstrap());
      }
      if (command === IPC_COMMANDS.PING) {
        const req = readRequestArg<PingRequest>(args);
        if (typeof req?.nonce !== 'string' || req.nonce.length === 0) {
          throw new Error('PING command in tests/ui/11i.test.ts must receive { request: { nonce } }');
        }
        const pingResp: PingResponse = {
          pong: 'pong',
          nonce: req.nonce,
          serverTimeMs: logicalDateNowMs,
          platform: 'macos',
        };
        return asIpcResult<T>(pingResp);
      }
      if (command === IPC_COMMANDS.LAYOUT_LOAD) {
        const reqRepoId = readArgString(args, 'repoId');
        const rawKind = readArgString(args, 'windowKind');
        const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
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
        return asIpcResult<T>({
          schemaVersion: 1,
          folders: [],
          bookmarks: [],
          recents: [],
        });
      }
      if (command === IPC_COMMANDS.REPO_GET_DIFF) {
        return asIpcResult<T>(makeSimpleDiff(readRequestArg<DiffRequest>(args)));
      }
      if (command === IPC_COMMANDS.ACTION_DISPATCH) {
        const actionId = readArgString(args, 'actionId') ?? '';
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
        return asIpcResult<T>(null);
      }
      throw new Error(`Unhandled IPC command in tests/ui/11i.test.ts: ${command}`);
    },
  };
}

async function openRepoInToolbar(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  repoPath: string,
): Promise<void> {
  advanceLogicalClockMs(120);
  const openBtn = host.findByTestId(root, 'toolbar-btn-open-repo');
  expect(openBtn).not.toBeNull();
  host.dispatchEvent(openBtn!, 'click');
  await flushAsyncTicks(6);
  const pathInput = host.findByTestId(root, 'toolbar-open-repo-input')!;
  const pathForm = host.findByTestId(root, 'toolbar-open-repo-prompt')!;
  pathInput.value = repoPath;
  host.dispatchEvent(pathInput, 'input');
  flushSync();
  advanceLogicalClockMs(120);
  host.dispatchEvent(pathForm, 'submit');
  await flushAsyncTicks(14);
}

beforeEach(() => {
  installLogicalClock();
});

afterEach(() => {
  vi.restoreAllMocks();
  if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
    Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
  }
  setIpcTransportAdapter(null);
  repoStore.reset();
  draftStore.reset();
  layoutStore.reset();
  actionsStore.setFocusState('working_copy', false);
});

describe('M1.1 Wave 11I · Full End-to-End UI Integration Acceptance', () => {
  // --------------------------------------------------------------------------
  // Part 1: Bookmarks 慢速 Clone 取消清树 -> 同路径物理交付漂移拦截（纯净 requestId）-> 同源重克登记
  //         -> 真实双窗口归属隔离（'main' vs 'repo-win-b'）与双仓身份/提交出站载荷核验
  // --------------------------------------------------------------------------
  it('11I E2E Part 1: Bookmarks slow clone cancel -> same-path physical drift guard (pure requestId) -> same-source re-clone & register -> two-window isolation & dual-repo identity/commit payloads', async () => {
    const repoAId = 'repo-11i-ui-a';
    const repoAPath = '/tmp/turret-11i/repo-a';
    const repoBId = 'repo-11i-ui-b';
    const repoBPath = '/tmp/turret-11i/repo-b';

    let bookmarkStore: BookmarkStoreSnapshot = {
      schemaVersion: 1,
      folders: [{ id: 'folder-11i', name: 'Wave 11I', parentId: null, sortOrder: 0 }],
      bookmarks: [],
      recents: [],
    };

    const snapMap = new Map<string, RepoSnapshot>([
      [
        repoAId,
        makeRepoSnap(repoAId, {
          stateVersion: 2,
          indexVersion: 2,
          worktreePath: repoAPath,
          headOid: makeOid(201),
          files: [
            {
              repoPath: 'signed_a.txt',
              displayPath: 'signed_a.txt',
              indexStatus: 'Added',
              worktreeStatus: 'Unmodified',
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
        }),
      ],
      [
        repoBId,
        makeRepoSnap(repoBId, {
          stateVersion: 3,
          indexVersion: 3,
          worktreePath: repoBPath,
          headOid: makeOid(301),
          files: [
            {
              repoPath: 'unsigned_b.txt',
              displayPath: 'unsigned_b.txt',
              indexStatus: 'Added',
              worktreeStatus: 'Unmodified',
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
        }),
      ],
    ]);

    const identityMap = new Map<string, RepoIdentitySnapshot>([
      [
        repoAId,
        {
          repoId: repoAId,
          gitDirPath: `${repoAPath}/.git`,
          commonGitDirPath: `${repoAPath}/.git`,
          sharesGitDir: false,
          configVersion: 'cfg-v1-sha256:11i-a-1',
          userName: { localValue: null, effectiveValue: 'Global 11I', origin: 'Global' },
          userEmail: { localValue: null, effectiveValue: 'global@turret.example', origin: 'Global' },
          gpgSign: { localSetting: 'Inherit', effectiveEnabled: false, origin: 'Global' },
        },
      ],
      [
        repoBId,
        {
          repoId: repoBId,
          gitDirPath: `${repoBPath}/.git`,
          commonGitDirPath: `${repoBPath}/.git`,
          sharesGitDir: false,
          configVersion: 'cfg-v1-sha256:11i-b-1',
          userName: { localValue: null, effectiveValue: 'Global 11I', origin: 'Global' },
          userEmail: { localValue: null, effectiveValue: 'global@turret.example', origin: 'Global' },
          gpgSign: { localSetting: 'Inherit', effectiveEnabled: true, origin: 'Global' },
        },
      ],
    ]);

    const historyMap = new Map<string, CommitSummaryEntry[]>([
      [repoAId, [makeCommitEntry(makeOid(201), 'init A', 'Seed', 'seed@turret.local', false, [])]],
      [repoBId, [makeCommitEntry(makeOid(301), 'init B', 'Seed', 'seed@turret.local', false, [])]],
    ]);

    const clones: Array<{
      request: CloneRepoRequest;
      emit: (frame: CloneStreamFrame) => void;
      deferred: Deferred<CloneRepoResponse>;
    }> = [];
    const cloneCancels: CloneCancelRequest[] = [];
    const focusRequests: WindowFocusRequest[] = [];
    const identityUpdates: RepoIdentityUpdateRequest[] = [];
    const commitRequests: RecordedCommitRequest[] = [];
    const recordedCommits: Array<{
      repoId: string;
      subject: string;
      authorName: string;
      authorEmail: string;
      gpgSignEnabled: boolean;
    }> = [];
    let bootstrapCalls = 0;
    const pendingFocusDriftErrors: CommandError[] = [];
    let repoBWindowOpened = false;

    const transport = create11ITransport({
      [IPC_COMMANDS.APP_BOOTSTRAP]: () => {
        bootstrapCalls += 1;
        return makeBootstrap();
      },
      [IPC_COMMANDS.BOOKMARKS_LIST]: () => structuredClone(bookmarkStore),
      [IPC_COMMANDS.BOOKMARKS_MUTATE]: (args) => {
        const req = readRequestArg<BookmarkMutationRequest>(args);
        if (req.kind === 'addBookmark') {
          bookmarkStore = {
            ...bookmarkStore,
            bookmarks: [
              ...bookmarkStore.bookmarks,
              {
                id: `bm-${bookmarkStore.bookmarks.length + 1}`,
                name: req.name,
                worktreePath: req.worktreePath,
                canonicalGitDirPath: `${req.worktreePath}/.git`,
                folderId: req.folderId,
                sortOrder: bookmarkStore.bookmarks.length,
                addedAtMs: 1_766_400_000_000,
                summary: null,
              },
            ],
          };
        }
        return structuredClone(bookmarkStore);
      },
      [IPC_COMMANDS.REPO_CLONE]: (args) => {
        const request = readRequestArg<CloneRepoRequest>(args);
        const emit = readCloneChannelEmit(args);
        expect(emit).not.toBeNull();
        const deferred = createDeferred<CloneRepoResponse>();
        clones.push({ request, emit: emit!, deferred });
        return deferred.promise;
      },
      [IPC_COMMANDS.REPO_CLONE_CANCEL]: (args): CloneCancelResponse => {
        const req = readRequestArg<CloneCancelRequest>(args);
        cloneCancels.push(req);
        return {
          operationId: req.operationId,
          accepted: true,
          alreadyTerminal: false,
          cleanupStatus: 'Cleaned',
          retainedTempPath: null,
        };
      },
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (args): WindowFocusResponse => {
        const req = readRequestArg<WindowFocusRequest>(args);
        focusRequests.push(req);
        if (pendingFocusDriftErrors.length > 0) {
          const driftErr = pendingFocusDriftErrors.shift()!;
          throw driftErr;
        }
        if (req.path === repoBPath) {
          const outcome = repoBWindowOpened ? 'FocusedExisting' : 'OpenedNew';
          repoBWindowOpened = true;
          const snapB = snapMap.get(repoBId)!;
          return {
            outcome,
            windowLabel: 'repo-win-b',
            repoId: repoBId,
            canonicalWorktreePath: snapB.worktreePath,
            canonicalGitDirPath: snapB.gitDirPath,
            snapshot: structuredClone(snapB),
          };
        }
        const snapA = snapMap.get(repoAId)!;
        return {
          outcome: 'OpenedNew',
          windowLabel: 'main',
          repoId: repoAId,
          canonicalWorktreePath: snapA.worktreePath,
          canonicalGitDirPath: snapA.gitDirPath,
          snapshot: structuredClone(snapA),
        };
      },
      [IPC_COMMANDS.ACTION_DISPATCH]: (args): unknown => {
        const actionId = readArgString(args, 'actionId') ?? '';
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
        if (actionId === `${WINDOW_BOUND_REPO_SNAPSHOT_ACTION_PREFIX}:repo-win-b`) {
          return {
            windowLabel: 'repo-win-b',
            repoId: repoBId,
            snapshot: structuredClone(snapMap.get(repoBId)!),
          };
        }
        return null;
      },
      [IPC_COMMANDS.REPO_LIST_REFS]: (args): RefTreeSnapshot => {
        const req = readRequestArg<ListRefsRequest>(args);
        const snap = snapMap.get(req.repoId)!;
        return {
          repoId: req.repoId,
          stateVersion: snap.stateVersion,
          headRef: 'refs/heads/main',
          headOid: snap.headOid,
          localBranches: [makeRefEntry('main', snap.headOid!, { isHead: true })],
          remoteBranches: [],
          tags: [],
          dirty: snap.files.length > 0,
          lastFetchTimestampMs: null,
        };
      },
      [IPC_COMMANDS.REPO_GET_IDENTITY]: (args): RepoIdentitySnapshot => {
        const req = readRequestArg<RepoIdentityRequest>(args);
        return structuredClone(identityMap.get(req.repoId)!);
      },
      [IPC_COMMANDS.REPO_SET_IDENTITY]: (args): RepoIdentityUpdateResponse => {
        const req = readRequestArg<RepoIdentityUpdateRequest>(args);
        identityUpdates.push(structuredClone(req));
        const prev = identityMap.get(req.repoId)!;
        const next: RepoIdentitySnapshot = {
          ...structuredClone(prev),
          configVersion: `${prev.configVersion}-saved`,
          userName:
            req.userName.op === 'set'
              ? { localValue: req.userName.value, effectiveValue: req.userName.value, origin: 'Local' }
              : prev.userName,
          userEmail:
            req.userEmail.op === 'set'
              ? { localValue: req.userEmail.value, effectiveValue: req.userEmail.value, origin: 'Local' }
              : prev.userEmail,
          gpgSign:
            req.gpgSign.op === 'set'
              ? {
                  localSetting: req.gpgSign.value,
                  effectiveEnabled: req.gpgSign.value === 'Enabled',
                  origin: 'Local',
                }
              : prev.gpgSign,
        };
        identityMap.set(req.repoId, next);
        return {
          repoId: req.repoId,
          operationId: req.operationId,
          allSucceeded: true,
          results: [
            { field: 'userName', gitConfigKey: 'user.name', requestedOp: req.userName.op, succeeded: true, error: null },
            { field: 'userEmail', gitConfigKey: 'user.email', requestedOp: req.userEmail.op, succeeded: true, error: null },
            { field: 'gpgSign', gitConfigKey: 'commit.gpgSign', requestedOp: req.gpgSign.op, succeeded: true, error: null },
          ],
          snapshot: structuredClone(next),
        };
      },
      [IPC_COMMANDS.REPO_COMMIT]: (args): RepoSnapshot => {
        const req = readRequestArg<RecordedCommitRequest>(args);
        commitRequests.push({
          repoId: req.repoId,
          subject: req.subject,
          body: req.body,
          amend: req.amend,
          noVerify: req.noVerify,
          expectedStateVersion: req.expectedStateVersion,
          expectedIndexVersion: req.expectedIndexVersion,
        });
        const curSnap = snapMap.get(req.repoId)!;
        const curId = identityMap.get(req.repoId)!;
        const newOid = makeOid(req.repoId === repoAId ? 202 : 302);
        const nextSnap: RepoSnapshot = {
          ...curSnap,
          stateVersion: curSnap.stateVersion + 1,
          indexVersion: curSnap.indexVersion + 1,
          headOid: newOid,
          files: [],
          allowedActions: {
            ...curSnap.allowedActions,
            hasStagedChanges: false,
            canCommit: false,
            canUnstage: false,
          },
        };
        snapMap.set(req.repoId, nextSnap);
        const authorName = curId.userName.effectiveValue ?? 'Unknown';
        const authorEmail = curId.userEmail.effectiveValue ?? 'unknown@local';
        recordedCommits.push({
          repoId: req.repoId,
          subject: req.subject,
          authorName,
          authorEmail,
          gpgSignEnabled: curId.gpgSign.effectiveEnabled === true,
        });
        const prevList = historyMap.get(req.repoId) ?? [];
        historyMap.set(req.repoId, [
          makeCommitEntry(
            newOid,
            req.subject,
            authorName,
            authorEmail,
            true,
            curSnap.headOid ? [curSnap.headOid] : [],
          ),
          ...prevList.map((entry) => ({ ...entry, isHead: false })),
        ]);
        return structuredClone(nextSnap);
      },
      [IPC_COMMANDS.REPO_LIST_HISTORY]: (args): CommitHistoryPage => {
        const req = readRequestArg<CommitHistoryRequest>(args);
        const snap = snapMap.get(req.repoId)!;
        return {
          repoId: req.repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: snap.stateVersion,
          entries: structuredClone(historyMap.get(req.repoId) ?? []),
          nextCursor: null,
          hasMore: false,
        };
      },
      [IPC_COMMANDS.REPO_GET_COMMIT_DETAIL]: (args): CommitDetailResponse => {
        const req = readRequestArg<CommitDetailRequest>(args);
        const entry = (historyMap.get(req.repoId) ?? []).find((e) => e.oid === req.commitOid)!;
        return makeCommitDetail(req.repoId, req.requestId, entry);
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
        props: { windowLabel: 'main' },
      });
      await flushAsyncTicks(12);
      // I-R2-P1-14：严格校验冻结 PING 协议握手成功并完成了 APP_BOOTSTRAP 引导，无握手错误
      expect(repoStore.pingResponse?.pong).toBe('pong');
      expect(repoStore.pingResponse?.platform).toBe('macos');
      expect(repoStore.bootstrap).not.toBeNull();
      expect(repoStore.lastError).toBeNull();
      expect(bootstrapCalls).toBe(1);

      // 1a. Bookmarks 慢速 Clone -> 接收未完成进度 -> 取消并等待清理终态 -> 迟到帧忽略、无假书签、未开窗
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-bookmarks')!, 'click');
      await flushAsyncTicks(8);
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-clone-btn')!, 'click');
      await flushAsyncTicks(6);

      const urlIn1 = host.findByTestId(root, 'clone-remote-url-input')!;
      const targetIn1 = host.findByTestId(root, 'clone-target-path-input')!;
      urlIn1.value = 'file:///tmp/turret-11i/origin-a.git';
      host.dispatchEvent(urlIn1, 'input');
      targetIn1.value = repoAPath;
      host.dispatchEvent(targetIn1, 'input');
      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(clones).toHaveLength(1);

      clones[0].emit({
        kind: 'progress',
        operationId: clones[0].request.operationId,
        seq: 1,
        phase: 'Receiving',
        percent: 38,
        received: 38,
        total: 100,
        message: 'Receiving objects: 38% (38/100)',
      });
      flushSync();
      expect(host.getTextContent(host.findByTestId(root, 'clone-progress-percent')!)).toBe('38%');

      host.dispatchEvent(host.findByTestId(root, 'clone-cancel-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(cloneCancels).toHaveLength(1);
      clones[0].emit({
        kind: 'progress',
        operationId: clones[0].request.operationId,
        seq: 2,
        phase: 'CleaningUp',
        percent: null,
        received: null,
        total: null,
        message: 'Cleaning up',
      });
      clones[0].emit({
        kind: 'cancelled',
        operationId: clones[0].request.operationId,
        seq: 3,
        cleanupStatus: 'Cleaned',
        retainedTempPath: null,
      });
      // 终态后迟到进度帧必须被严格忽略，不得覆盖 cancelled 终态
      clones[0].emit({
        kind: 'progress',
        operationId: clones[0].request.operationId,
        seq: 4,
        phase: 'Receiving',
        percent: 99,
        received: 99,
        total: 100,
        message: 'late frame must be ignored',
      });
      clones[0].deferred.resolve({
        operationId: clones[0].request.operationId,
        terminalKind: 'cancelled',
        repoId: null,
        worktreePath: null,
        cleanupStatus: 'Cleaned',
        retainedTempPath: null,
      });
      await flushAsyncTicks(10);

      expect(host.findByTestId(root, 'clone-dialog')!.getAttribute('data-status')).toBe('cancelled');
      expect(focusRequests).toHaveLength(0);
      expect(bookmarkStore.bookmarks).toHaveLength(0);
      expect(bookmarkStore.recents).toHaveLength(0);
      expect(repoStore.activeRepoId).toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'clone-close-btn')!, 'click');
      await flushAsyncTicks(6);

      // 1b-1. I-R2-P1-09（断言恢复）：符号链接解析至另一 repoId（异 ID：repo-impostor）的漂移拒绝拦截（纯净 requestId）
      pendingFocusDriftErrors.push(
        {
          code: 'StaleState',
          message: `Clone 交付目录 '${repoAPath}' 已被解析为另一仓库 'repo-impostor'，已中止自动开窗。`,
          retryable: true,
          details: {
            reason: 'clone_delivery_repo_id_mismatch',
            expectedRepoId: repoAId,
            actualRepoId: 'repo-impostor',
          },
        },
        {
          code: 'StaleState',
          message: `Clone 交付目录 '${repoAPath}' 的底层物理仓库身份已变更，已中止自动开窗。`,
          retryable: true,
          details: {
            reason: 'clone_delivery_repo_id_mismatch',
            physicalIdentityDrifted: true,
            expectedRepoId: repoAId,
            actualRepoId: repoAId,
          },
        },
      );
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-clone-btn')!, 'click');
      await flushAsyncTicks(6);
      const urlInDriftId = host.findByTestId(root, 'clone-remote-url-input')!;
      const targetInDriftId = host.findByTestId(root, 'clone-target-path-input')!;
      const folderDriftId = host.findByTestId(root, 'clone-folder-select')!;
      urlInDriftId.value = 'file:///tmp/turret-11i/origin-a.git';
      host.dispatchEvent(urlInDriftId, 'input');
      targetInDriftId.value = repoAPath;
      host.dispatchEvent(targetInDriftId, 'input');
      folderDriftId.value = 'folder-11i';
      host.dispatchEvent(folderDriftId, 'change');
      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushAsyncTicks(8);

      clones[1].emit({
        kind: 'completed',
        operationId: clones[1].request.operationId,
        seq: 1,
        repoId: repoAId,
        worktreePath: repoAPath,
        canonicalGitDirPath: `${repoAPath}/.git`,
        stateVersion: 2,
      });
      clones[1].deferred.resolve({
        operationId: clones[1].request.operationId,
        terminalKind: 'completed',
        repoId: repoAId,
        worktreePath: repoAPath,
        cleanupStatus: 'NotNeeded',
        retainedTempPath: null,
      });
      await flushAsyncTicks(12);
      expect(focusRequests).toHaveLength(1);
      expect(focusRequests[0].requestId).not.toContain(':expected-repo=');
      expect(repoStore.activeRepoId).toBeNull();
      expect(bookmarkStore.bookmarks).toHaveLength(0);
      expect(host.getTextContent(root)).toContain('repo-impostor');
      expect(host.getTextContent(root)).toContain('已中止原生开窗与书签分组登记');

      // 1b-2. I-R1-P1-04 / I-R2-P1-09：同 repoId 物理目录替换漂移拒绝拦截（同样使用纯净 requestId）
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-clone-btn')!, 'click');
      await flushAsyncTicks(6);
      const urlInDrift = host.findByTestId(root, 'clone-remote-url-input')!;
      const targetInDrift = host.findByTestId(root, 'clone-target-path-input')!;
      const folderDrift = host.findByTestId(root, 'clone-folder-select')!;
      urlInDrift.value = 'file:///tmp/turret-11i/origin-a.git';
      host.dispatchEvent(urlInDrift, 'input');
      targetInDrift.value = repoAPath;
      host.dispatchEvent(targetInDrift, 'input');
      folderDrift.value = 'folder-11i';
      host.dispatchEvent(folderDrift, 'change');
      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushAsyncTicks(8);

      clones[2].emit({
        kind: 'completed',
        operationId: clones[2].request.operationId,
        seq: 1,
        repoId: repoAId,
        worktreePath: repoAPath,
        canonicalGitDirPath: `${repoAPath}/.git`,
        stateVersion: 2,
      });
      clones[2].deferred.resolve({
        operationId: clones[2].request.operationId,
        terminalKind: 'completed',
        repoId: repoAId,
        worktreePath: repoAPath,
        cleanupStatus: 'NotNeeded',
        retainedTempPath: null,
      });
      await flushAsyncTicks(12);
      expect(focusRequests).toHaveLength(2);
      expect(focusRequests[1].requestId).not.toContain(':expected-repo=');
      expect(repoStore.activeRepoId).toBeNull();
      expect(bookmarkStore.bookmarks).toHaveLength(0);
      expect(host.getTextContent(root)).toContain('底层物理目录已发生替换漂移');
      expect(host.getTextContent(root)).toContain('已中止原生开窗与书签分组登记');

      // 1c. 同源完整重克 -> 后端落盘唯一 recent -> 终态后迟到帧忽略 -> 纯净 requestId 打开 repo A 并登记进 Wave 11I 分组
      host.dispatchEvent(host.findByTestId(root, 'bookmarks-clone-btn')!, 'click');
      await flushAsyncTicks(6);
      const urlIn2 = host.findByTestId(root, 'clone-remote-url-input')!;
      const targetIn2 = host.findByTestId(root, 'clone-target-path-input')!;
      const folderIn2 = host.findByTestId(root, 'clone-folder-select')!;
      urlIn2.value = 'file:///tmp/turret-11i/origin-a.git';
      host.dispatchEvent(urlIn2, 'input');
      targetIn2.value = repoAPath;
      host.dispatchEvent(targetIn2, 'input');
      folderIn2.value = 'folder-11i';
      host.dispatchEvent(folderIn2, 'change');
      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushAsyncTicks(8);

      bookmarkStore = {
        ...bookmarkStore,
        recents: [
          {
            worktreePath: repoAPath,
            canonicalGitDirPath: `${repoAPath}/.git`,
            displayName: 'repo-a',
            lastOpenedAtMs: 1_766_400_000_500,
          },
        ],
      };
      clones[3].emit({
        kind: 'progress',
        operationId: clones[3].request.operationId,
        seq: 1,
        phase: 'Receiving',
        percent: 55,
        received: 55,
        total: 100,
        message: 'Receiving objects: 55% (55/100)',
      });
      clones[3].emit({
        kind: 'completed',
        operationId: clones[3].request.operationId,
        seq: 2,
        repoId: repoAId,
        worktreePath: repoAPath,
        canonicalGitDirPath: `${repoAPath}/.git`,
        stateVersion: 2,
      });
      // 终态后迟到帧必须被忽略
      clones[3].emit({
        kind: 'progress',
        operationId: clones[3].request.operationId,
        seq: 3,
        phase: 'CheckingOut',
        percent: 10,
        received: 1,
        total: 10,
        message: 'late post-complete frame',
      });
      clones[3].deferred.resolve({
        operationId: clones[3].request.operationId,
        terminalKind: 'completed',
        repoId: repoAId,
        worktreePath: repoAPath,
        cleanupStatus: 'NotNeeded',
        retainedTempPath: null,
      });
      await flushAsyncTicks(14);

      expect(focusRequests).toHaveLength(3);
      expect(focusRequests[2].requestId).not.toContain(':expected-repo=');
      expect(repoStore.activeRepoId).toBe(repoAId);
      expect(bookmarkStore.bookmarks).toHaveLength(1);
      expect(bookmarkStore.bookmarks[0].folderId).toBe('folder-11i');
      expect(bookmarkStore.bookmarks[0].worktreePath).toBe(repoAPath);
      expect(bookmarkStore.recents).toHaveLength(1);
      expect(bookmarkStore.recents[0].worktreePath).toBe(repoAPath);

      // 2a. 在 'main' 窗口中为 repo A 设置单仓身份（Hyacine RepoA + 启用签名）并提交
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: ',', code: 'Comma', metaKey: true }),
      );
      await flushAsyncTicks(8);
      host.dispatchEvent(host.findByTestId(root, 'settings-tab-identity')!, 'click');
      await flushAsyncTicks(10);

      const nameA = host.findByTestId(root, 'repo-identity-userName-input')!;
      const emailA = host.findByTestId(root, 'repo-identity-userEmail-input')!;
      const gpgA = host.findByTestId(root, 'repo-identity-gpgSign-select')!;
      nameA.value = 'Hyacine RepoA';
      host.dispatchEvent(nameA, 'input');
      emailA.value = 'hyacine-a@turret.local';
      host.dispatchEvent(emailA, 'input');
      gpgA.value = 'Enabled';
      host.dispatchEvent(gpgA, 'change');
      flushSync();
      host.dispatchEvent(host.findByTestId(root, 'repo-identity-save-btn')!, 'click');
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'repo-identity-success')).not.toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'settings-close-btn')!, 'click');
      await flushAsyncTicks(6);

      const subjA = host.findByTestId(root, 'composer-subject-input')!;
      subjA.value = 'feat(a): signed commit 11I';
      host.dispatchEvent(subjA, 'input');
      flushSync();
      const formA = host.findByTestId(root, 'composer-slot')!.querySelector('form')!;
      host.dispatchEvent(formA, 'submit');
      await flushAsyncTicks(12);

      // 切换至 History 核对主窗口渲染出的最新提交作者确为 Hyacine RepoA，再切回工作区保留后续草稿验证
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(10);
      expect(host.getTextContent(root)).toContain('Hyacine RepoA');
      expect(host.getTextContent(root)).toContain('feat(a): signed commit 11I');
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-working-copy')!, 'click');
      await flushAsyncTicks(8);

      // 在 'main' 输入未提交草稿后请求打开 repo B：后端为 repo B 分配独立窗口 'repo-win-b'，
      // 'main' 必须保持 repo A 与本地草稿完全不被覆盖（OpenedNew 与 FocusedExisting 两种场景均验证）
      const draftA = host.findByTestId(root, 'composer-subject-input')!;
      draftA.value = 'repo-a-unsent-draft';
      host.dispatchEvent(draftA, 'input');
      flushSync();

      await openRepoInToolbar(host, root, repoBPath);
      expect(repoStore.activeRepoId).toBe(repoAId);
      expect(host.findByTestId(root, 'composer-subject-input')!.value).toBe('repo-a-unsent-draft');
      expect(host.getTextContent(root)).toContain('repo-win-b');

      await openRepoInToolbar(host, root, repoBPath);
      expect(repoStore.activeRepoId).toBe(repoAId);
      expect(host.findByTestId(root, 'composer-subject-input')!.value).toBe('repo-a-unsent-draft');

      // 2b. 卸载 'main' 并独立挂载新窗口 'repo-win-b'，验证经 window.bound_repo_snapshot:repo-win-b
      //     自动绑定 repo B 后，在独立窗口中设置不同单仓身份（Aglaea RepoB + 禁用签名）并提交
      await unmount(mounted);
      mounted = null;
      repoStore.reset();
      draftStore.reset();
      layoutStore.reset();

      const rootB = host.createHostRoot();
      mounted = mount(ClientApp, {
        target: rootB,
        renderer: host.renderer,
        props: { windowLabel: 'repo-win-b' },
      });
      await flushAsyncTicks(14);
      expect(repoStore.activeRepoId).toBe(repoBId);

      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: ',', code: 'Comma', metaKey: true }),
      );
      await flushAsyncTicks(8);
      host.dispatchEvent(host.findByTestId(rootB, 'settings-tab-identity')!, 'click');
      await flushAsyncTicks(10);
      expect(
        host.getTextContent(host.findByTestId(rootB, 'repo-identity-userName-effective')!),
      ).toContain('Global 11I');

      const nameB = host.findByTestId(rootB, 'repo-identity-userName-input')!;
      const emailB = host.findByTestId(rootB, 'repo-identity-userEmail-input')!;
      const gpgB = host.findByTestId(rootB, 'repo-identity-gpgSign-select')!;
      nameB.value = 'Aglaea RepoB';
      host.dispatchEvent(nameB, 'input');
      emailB.value = 'aglaea-b@turret.local';
      host.dispatchEvent(emailB, 'input');
      gpgB.value = 'Disabled';
      host.dispatchEvent(gpgB, 'change');
      flushSync();
      host.dispatchEvent(host.findByTestId(rootB, 'repo-identity-save-btn')!, 'click');
      await flushAsyncTicks(10);
      host.dispatchEvent(host.findByTestId(rootB, 'settings-close-btn')!, 'click');
      await flushAsyncTicks(6);

      const subjB = host.findByTestId(rootB, 'composer-subject-input')!;
      subjB.value = 'feat(b): unsigned commit 11I';
      host.dispatchEvent(subjB, 'input');
      flushSync();
      const formB = host.findByTestId(rootB, 'composer-slot')!.querySelector('form')!;
      host.dispatchEvent(formB, 'submit');
      await flushAsyncTicks(12);

      // 切换至 History 核对独立窗口 repo-win-b 渲染出的最新提交作者确为 Aglaea RepoB
      host.dispatchEvent(host.findByTestId(rootB, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(10);
      expect(host.getTextContent(rootB)).toContain('Aglaea RepoB');
      expect(host.getTextContent(rootB)).toContain('feat(b): unsigned commit 11I');
      expect(repoStore.pingResponse?.pong).toBe('pong');
      expect(repoStore.bootstrap).not.toBeNull();
      expect(repoStore.lastError).toBeNull();
      expect(bootstrapCalls).toBe(2);

      // 严格核验两仓出站 REPO_SET_IDENTITY 与 REPO_COMMIT 请求参数真实且完整，并完整恢复 I-R2-P1-07 既有断言
      expect(identityUpdates).toHaveLength(2);
      expect(identityUpdates[0].repoId).toBe(repoAId);
      expect(identityUpdates[0].gpgSign).toEqual({ op: 'set', value: 'Enabled' });
      expect(identityUpdates[0]).toMatchObject({
        repoId: repoAId,
        expectedConfigVersion: 'cfg-v1-sha256:11i-a-1',
        expectedCommonGitDirPath: `${repoAPath}/.git`,
        userName: { op: 'set', value: 'Hyacine RepoA' },
        userEmail: { op: 'set', value: 'hyacine-a@turret.local' },
      });
      expect(identityUpdates[1].repoId).toBe(repoBId);
      expect(identityUpdates[1].gpgSign).toEqual({ op: 'set', value: 'Disabled' });
      expect(identityUpdates[1]).toMatchObject({
        repoId: repoBId,
        expectedConfigVersion: 'cfg-v1-sha256:11i-b-1',
        expectedCommonGitDirPath: `${repoBPath}/.git`,
        userName: { op: 'set', value: 'Aglaea RepoB' },
        userEmail: { op: 'set', value: 'aglaea-b@turret.local' },
      });

      expect(recordedCommits).toEqual([
        {
          repoId: repoAId,
          subject: 'feat(a): signed commit 11I',
          authorName: 'Hyacine RepoA',
          authorEmail: 'hyacine-a@turret.local',
          gpgSignEnabled: true,
        },
        {
          repoId: repoBId,
          subject: 'feat(b): unsigned commit 11I',
          authorName: 'Aglaea RepoB',
          authorEmail: 'aglaea-b@turret.local',
          gpgSignEnabled: false,
        },
      ]);
      expect(historyMap.get(repoAId)![0].authorName).toBe('Hyacine RepoA');
      expect(historyMap.get(repoAId)![0].authorEmail).toBe('hyacine-a@turret.local');
      expect(historyMap.get(repoBId)![0].authorName).toBe('Aglaea RepoB');
      expect(historyMap.get(repoBId)![0].authorEmail).toBe('aglaea-b@turret.local');

      expect(commitRequests).toEqual([
        {
          repoId: repoAId,
          subject: 'feat(a): signed commit 11I',
          body: '',
          amend: false,
          noVerify: false,
          expectedStateVersion: 2,
          expectedIndexVersion: 2,
        },
        {
          repoId: repoBId,
          subject: 'feat(b): unsigned commit 11I',
          body: '',
          amend: false,
          noVerify: false,
          expectedStateVersion: 3,
          expectedIndexVersion: 3,
        },
      ]);
      expect(getActiveIpcChannelCount()).toBe(0);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // Part 2: 已推送 main Amend 提示与原稿可逆 -> 浏览非当前分支不改 HEAD -> Checkout 无上游分支
  //         -> 无上游 Amend（无虚假已推送警告）& Publish 完整请求核验
  //         -> 生产事件 'turret:repo-snapshot-updated' 正反向过滤
  //         -> Pull Merge 冲突 Abort + Pull --rebase 未解决冲突 -> Stage All 暂存解决 -> Continue 正式 ACTION_DISPATCH 与 refs 三方一致
  // --------------------------------------------------------------------------
  it('11I E2E Part 2: Realistic pushed/unpushed Amend & Publish -> real snapshot event filter -> Pull Merge Abort & Pull Rebase conflict->stage->Continue with consistent refs', async () => {
    const repoId = 'repo-11i-ui-sync';
    const repoPath = '/tmp/turret-11i/sync-repo';
    let currentSnap = makeRepoSnap(repoId, {
      stateVersion: 10,
      indexVersion: 10,
      worktreePath: repoPath,
      headBranch: 'main',
      headOid: makeOid(401),
    });
    let currentRefs: RefTreeSnapshot = {
      repoId,
      stateVersion: 10,
      headRef: 'refs/heads/main',
      headOid: makeOid(401),
      localBranches: [
        makeRefEntry('main', makeOid(401), {
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 0, behind: 0, diverged: false },
          remoteName: 'origin',
        }),
        makeRefEntry('feat/preview', makeOid(402), { isHead: false }),
        makeRefEntry('feat/11i-work', makeOid(403), {
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: null,
        }),
      ],
      remoteBranches: [
        makeRefEntry('origin/main', makeOid(401), {
          fullName: 'refs/remotes/origin/main',
          kind: 'RemoteBranch',
          remoteName: 'origin',
        }),
      ],
      tags: [],
      dirty: false,
      lastFetchTimestampMs: 1_766_400_000_000,
    };

    const checkoutCalls: CheckoutRefRequest[] = [];
    const commitCalls: RecordedCommitRequest[] = [];
    const pushCalls: PushRequest[] = [];
    const pullCalls: PullRequest[] = [];
    const stageCalls: RecordedStageRequest[] = [];
    const exitDispatches: RecordedActionDispatch[] = [];
    let listRefsCount = 0;
    let bootstrapCalls = 0;

    let pendingPullDeferred: Deferred<SyncOperationResponse> | null = null;
    let pendingPullEmit: ((f: SyncStreamFrame) => void) | null = null;
    let pendingPullReq: PullRequest | null = null;

    const transport = create11ITransport({
      [IPC_COMMANDS.APP_BOOTSTRAP]: () => {
        bootstrapCalls += 1;
        return makeBootstrap();
      },
      [IPC_COMMANDS.BOOKMARKS_LIST]: (): BookmarkStoreSnapshot => ({
        schemaVersion: 1,
        folders: [],
        bookmarks: [],
        recents: [],
      }),
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
        outcome: 'OpenedNew',
        windowLabel: 'main',
        repoId,
        canonicalWorktreePath: repoPath,
        canonicalGitDirPath: `${repoPath}/.git`,
        snapshot: structuredClone(currentSnap),
      }),
      [IPC_COMMANDS.REPO_LIST_REFS]: () => {
        listRefsCount += 1;
        return structuredClone(currentRefs);
      },
      [IPC_COMMANDS.REPO_GET_SNAPSHOT]: () => structuredClone(currentSnap),
      [IPC_COMMANDS.REPO_LIST_HISTORY]: (args): CommitHistoryPage => {
        const req = readRequestArg<CommitHistoryRequest>(args);
        const matchedBranch = req.refName
          ? currentRefs.localBranches.find(
              (b) => b.fullName === req.refName || b.shortName === req.refName,
            )
          : undefined;
        const oid = req.refName?.includes('preview')
          ? makeOid(402)
          : (matchedBranch?.targetOid ?? currentSnap.headOid!);
        const subj = req.refName?.includes('preview')
          ? 'feat(preview): non-HEAD history entry'
          : `feat(work): commit ${oid.slice(0, 7)}`;
        return {
          repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: currentSnap.stateVersion,
          entries: [makeCommitEntry(oid, subj, 'Hyacine', 'hyacine@turret.local', true)],
          nextCursor: null,
          hasMore: false,
        };
      },
      [IPC_COMMANDS.REPO_GET_COMMIT_DETAIL]: (args): CommitDetailResponse => {
        const req = readRequestArg<CommitDetailRequest>(args);
        return makeCommitDetail(
          repoId,
          req.requestId,
          makeCommitEntry(req.commitOid, 'detail subject', 'Hyacine', 'hyacine@turret.local', true),
        );
      },
      [IPC_COMMANDS.REPO_CHECKOUT_REF]: (args): BranchOperationResponse => {
        const req = readRequestArg<CheckoutRefRequest>(args);
        checkoutCalls.push(req);
        const shortName = req.targetRef.replace(/^refs\/heads\//, '');
        const nextVer = currentSnap.stateVersion + 1;
        const targetOid = shortName === 'feat/11i-work' ? makeOid(403) : makeOid(401);
        currentSnap = makeRepoSnap(repoId, {
          stateVersion: nextVer,
          indexVersion: currentSnap.indexVersion,
          worktreePath: repoPath,
          headBranch: shortName,
          headOid: targetOid,
        });
        currentRefs = {
          ...currentRefs,
          stateVersion: nextVer,
          headRef: `refs/heads/${shortName}`,
          headOid: targetOid,
          localBranches: currentRefs.localBranches.map((b) => ({
            ...b,
            isHead: b.shortName === shortName,
          })),
        };
        return {
          operationId: req.operationId,
          snapshot: structuredClone(currentSnap),
          refs: structuredClone(currentRefs),
        };
      },
      // 严格遵循真实后端 reader.rs 语义：仅在有远程上游且已推送（main）时返回 isPushedToUpstream=true + upstreamRef；
      // 无上游分支（feat/11i-work）必返回 isPushedToUpstream=false + upstreamRef=null
      [IPC_COMMANDS.REPO_GET_AMEND_BASELINE]: (): AmendBaselineResponse => {
        const isMainPushed = currentSnap.headBranch === 'main';
        return {
          repoId,
          headOid: currentSnap.headOid!,
          parentOids: [makeOid(400)],
          isRootCommit: false,
          isMergeCommit: false,
          subject: isMainPushed ? 'feat(main): already pushed commit' : 'feat(work): previous unpushed subject',
          body: isMainPushed ? 'main pushed body' : 'previous unpushed body',
          isPushedToUpstream: isMainPushed,
          upstreamRef: isMainPushed ? 'refs/remotes/origin/main' : null,
          canAmendMessageOnly: true,
          stateVersion: currentSnap.stateVersion,
          indexVersion: currentSnap.indexVersion,
        };
      },
      [IPC_COMMANDS.REPO_COMMIT]: (args): RepoSnapshot => {
        const req = readRequestArg<RecordedCommitRequest>(args);
        commitCalls.push({
          repoId: req.repoId,
          subject: req.subject,
          body: req.body,
          amend: req.amend,
          noVerify: req.noVerify,
          expectedStateVersion: req.expectedStateVersion,
          expectedIndexVersion: req.expectedIndexVersion,
        });
        const nextVer = currentSnap.stateVersion + 1;
        currentSnap = makeRepoSnap(repoId, {
          stateVersion: nextVer,
          indexVersion: currentSnap.indexVersion,
          worktreePath: repoPath,
          headBranch: currentSnap.headBranch,
          headOid: makeOid(404),
        });
        currentRefs = {
          ...currentRefs,
          stateVersion: nextVer,
          headOid: makeOid(404),
          localBranches: currentRefs.localBranches.map((b) =>
            b.isHead ? { ...b, targetOid: makeOid(404) } : b,
          ),
        };
        return structuredClone(currentSnap);
      },
      [IPC_COMMANDS.REPO_PUSH]: (args): SyncOperationResponse => {
        const req = readRequestArg<PushRequest>(args);
        const emit = readSyncChannelEmit(args);
        pushCalls.push(structuredClone(req));
        const nextVer = currentSnap.stateVersion + 1;
        const pushedOid = currentSnap.headOid!;
        currentSnap = { ...currentSnap, stateVersion: nextVer };
        currentRefs = {
          ...currentRefs,
          stateVersion: nextVer,
          headOid: pushedOid,
          localBranches: currentRefs.localBranches.map((b) =>
            b.shortName === 'feat/11i-work'
              ? {
                  ...b,
                  targetOid: pushedOid,
                  upstreamFullName: 'refs/remotes/origin/feat/11i-work',
                  aheadBehind: { ahead: 0, behind: 0, diverged: false },
                  remoteName: 'origin',
                }
              : b,
          ),
          remoteBranches: [
            ...currentRefs.remoteBranches,
            makeRefEntry('origin/feat/11i-work', pushedOid, {
              fullName: 'refs/remotes/origin/feat/11i-work',
              kind: 'RemoteBranch',
              remoteName: 'origin',
            }),
          ],
        };
        emit?.({ kind: 'completed', operationId: req.operationId, seq: 1, stateVersion: nextVer });
        return {
          operationId: req.operationId,
          snapshot: structuredClone(currentSnap),
          refs: structuredClone(currentRefs),
          hasConflicts: false,
          rejectedNonFastForward: false,
          diagnosticOutput: 'published',
        };
      },
      [IPC_COMMANDS.REPO_PULL]: (args) => {
        const req = readRequestArg<PullRequest>(args);
        pullCalls.push(structuredClone(req));
        pendingPullReq = req;
        pendingPullEmit = readSyncChannelEmit(args);
        pendingPullDeferred = createDeferred<SyncOperationResponse>();
        return pendingPullDeferred.promise;
      },
      [IPC_COMMANDS.REPO_STAGE_PATHS]: (args): RepoSnapshot => {
        const req = readRequestArg<RecordedStageRequest>(args);
        stageCalls.push({
          repoId: req.repoId,
          paths: [...req.paths],
          expectedStateVersion: req.expectedStateVersion,
          expectedIndexVersion: req.expectedIndexVersion,
        });
        const nextVer = currentSnap.stateVersion + 1;
        const nextIdx = currentSnap.indexVersion + 1;
        currentSnap = makeRepoSnap(repoId, {
          stateVersion: nextVer,
          indexVersion: nextIdx,
          worktreePath: repoPath,
          headKind: currentSnap.headKind,
          headBranch: currentSnap.headBranch,
          headOid: currentSnap.headOid,
          operationKind: currentSnap.operationKind,
          conflictCount: 0,
          conflictedPaths: [],
          allowedActions: {
            hasStagedChanges: true,
            canCommit: true,
            canStage: false,
            canUnstage: true,
            canContinueOperation: true,
            canSkipOperation: currentSnap.operationKind === 'Rebasing',
            canAbortOperation: true,
            canCreateBranchAtHead: true,
          },
          files: [
            {
              repoPath: 'shared.txt',
              displayPath: 'shared.txt',
              indexStatus: 'Modified',
              worktreeStatus: 'Unmodified',
              oldPath: null,
              isConflicted: false,
            },
          ],
        });
        currentRefs = { ...currentRefs, stateVersion: nextVer, dirty: true };
        return structuredClone(currentSnap);
      },
      [IPC_COMMANDS.ACTION_DISPATCH]: (args): unknown => {
        const actionId = readArgString(args, 'actionId') ?? '';
        const dispatchedRepoId = readArgString(args, 'repoId');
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
        if (actionId.startsWith('operation.exit:')) {
          exitDispatches.push({ actionId, repoId: dispatchedRepoId });
          const actionPart = actionId.split(':')[1] ?? '';
          const newHeadOid = actionPart === 'continue' ? makeOid(409) : makeOid(404);
          const nextVer = currentSnap.stateVersion + 1;
          currentSnap = makeRepoSnap(repoId, {
            stateVersion: nextVer,
            indexVersion: currentSnap.indexVersion + 1,
            worktreePath: repoPath,
            headKind: 'Normal',
            headBranch: 'feat/11i-work',
            headOid: newHeadOid,
            operationKind: 'None',
            conflictCount: 0,
            conflictedPaths: [],
            files: [],
          });
          // 同步更新后端返回的 refs 样本：恢复 Branch 态、清除 dirty、同步新 HEAD 与分支 targetOid
          currentRefs = {
            ...currentRefs,
            stateVersion: nextVer,
            headRef: 'refs/heads/feat/11i-work',
            headOid: newHeadOid,
            dirty: false,
            localBranches: currentRefs.localBranches.map((b) =>
              b.shortName === 'feat/11i-work'
                ? { ...b, isHead: true, targetOid: newHeadOid }
                : { ...b, isHead: false },
            ),
          };
          return null;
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
        props: { windowLabel: 'main' },
      });
      await flushAsyncTicks(12);
      // I-R2-P1-14：严格校验冻结 PING 协议握手成功并完成了 APP_BOOTSTRAP 引导，无握手错误
      expect(repoStore.pingResponse?.pong).toBe('pong');
      expect(repoStore.pingResponse?.platform).toBe('macos');
      expect(repoStore.bootstrap).not.toBeNull();
      expect(repoStore.lastError).toBeNull();
      expect(bootstrapCalls).toBe(1);
      await openRepoInToolbar(host, root, repoPath);

      // 1. 先在已跟踪且已推送的 main 分支验证 Amend 已推送风险提示（isPushedToUpstream=true）与原稿可逆恢复
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-working-copy')!, 'click');
      await flushAsyncTicks(8);
      const mainSubj = host.findByTestId(root, 'composer-subject-input')!;
      const mainBody = host.findByTestId(root, 'composer-body-input')!;
      mainSubj.value = 'original hand-typed draft';
      host.dispatchEvent(mainSubj, 'input');
      mainBody.value = 'draft body kept safely';
      host.dispatchEvent(mainBody, 'input');
      flushSync();

      const mainAmendBox = host.findByTestId(root, 'composer-amend-checkbox')!;
      mainAmendBox.checked = true;
      host.dispatchEvent(mainAmendBox, 'change');
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'composer-amend-pushed-warning')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-amend-message-only-note')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-subject-input')!.value).toBe(
        'feat(main): already pushed commit',
      );

      // 取消勾选 Amend 必须完整还原原手写草稿
      mainAmendBox.checked = false;
      host.dispatchEvent(mainAmendBox, 'change');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'composer-subject-input')!.value).toBe(
        'original hand-typed draft',
      );
      expect(host.findByTestId(root, 'composer-body-input')!.value).toBe('draft body kept safely');

      // 2. 单击非当前分支 feat/preview -> 浏览 History 但绝不触发 Checkout，HEAD 保持 main
      if (host.findByTestId(root, 'branches-tree-branch-feat/preview') === null) {
        const featFolder = host.findByTestId(root, 'branches-tree-folder-feat');
        if (featFolder !== null) {
          host.dispatchEvent(featFolder, 'click');
          await flushAsyncTicks(6);
        }
      }
      host.dispatchEvent(host.findByTestId(root, 'branches-tree-branch-feat/preview')!, 'click');
      await flushAsyncTicks(10);
      expect(checkoutCalls).toHaveLength(0);
      expect(repoStore.snapshot?.headBranch).toBe('main');
      expect(host.getTextContent(host.findByTestId(root, 'history-active-ref-pill')!)).toContain(
        'feat/preview',
      );

      // 3. 双击无上游分支 feat/11i-work 显式 Checkout -> 发送 intent='Checkout' 并切换 HEAD
      host.dispatchEvent(
        host.findByTestId(root, 'branches-tree-branch-feat/11i-work')!,
        'dblclick',
      );
      await flushAsyncTicks(10);
      expect(checkoutCalls).toHaveLength(1);
      expect(checkoutCalls[0].intent).toBe('Checkout');
      expect(repoStore.snapshot?.headBranch).toBe('feat/11i-work');

      // 4. 在无上游分支 feat/11i-work 上 Amend：绝不展示虚假已推送警告，提交核验完整字段
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-working-copy')!, 'click');
      await flushAsyncTicks(8);
      const workAmendBox = host.findByTestId(root, 'composer-amend-checkbox')!;
      workAmendBox.checked = true;
      host.dispatchEvent(workAmendBox, 'change');
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'composer-amend-pushed-warning')).toBeNull();
      expect(host.findByTestId(root, 'composer-amend-message-only-note')).not.toBeNull();
      expect(host.findByTestId(root, 'composer-subject-input')!.value).toBe(
        'feat(work): previous unpushed subject',
      );

      const expectedVerBeforeAmend = currentSnap.stateVersion;
      const expectedIdxBeforeAmend = currentSnap.indexVersion;
      const amendSubj = host.findByTestId(root, 'composer-subject-input')!;
      const amendBody = host.findByTestId(root, 'composer-body-input')!;
      amendSubj.value = 'feat(work): amended message only 11I';
      host.dispatchEvent(amendSubj, 'input');
      amendBody.value = 'updated unpushed amend body';
      host.dispatchEvent(amendBody, 'input');
      flushSync();
      const amendForm = host.findByTestId(root, 'composer-slot')!.querySelector('form')!;
      host.dispatchEvent(amendForm, 'submit');
      await flushAsyncTicks(10);
      expect(commitCalls).toEqual([
        {
          repoId,
          subject: 'feat(work): amended message only 11I',
          body: 'updated unpushed amend body',
          amend: true,
          noVerify: false,
          expectedStateVersion: expectedVerBeforeAmend,
          expectedIndexVersion: expectedIdxBeforeAmend,
        },
      ]);

      // 5. 无上游分支显示 Publish，点击后精确校验 publish/setUpstream/branchName/authMode/expectedStateVersion
      const expectedVerBeforePublish = currentSnap.stateVersion;
      expect(host.getTextContent(host.findByTestId(root, 'push-btn-label')!).trim()).toBe(
        'Publish',
      );
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(pushCalls).toHaveLength(1);
      expect(pushCalls[0]).toMatchObject({
        repoId,
        branchName: 'feat/11i-work',
        setUpstream: true,
        publish: true,
        authMode: 'foregroundInteractive',
        expectedStateVersion: expectedVerBeforePublish,
      });
      expect(host.getTextContent(host.findByTestId(root, 'push-btn-label')!).trim()).toBe('Push');

      // 6. I-R1-P1-09：使用真实生产事件名 'turret:repo-snapshot-updated' 先正面验证同仓新版本生效，
      //    再注入异仓高版本与同仓旧版本验证被生产监听器严格过滤
      const broadcastVer = currentSnap.stateVersion + 1;
      currentSnap = makeRepoSnap(repoId, {
        ...currentSnap,
        stateVersion: broadcastVer,
        headBranch: 'feat/11i-work',
        headOid: makeOid(404),
      });
      currentRefs = { ...currentRefs, stateVersion: broadcastVer };
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId,
        stateVersion: broadcastVer,
        seq: 1,
        payload: {
          repoId,
          stateVersion: broadcastVer,
          indexVersion: currentSnap.indexVersion,
          snapshot: structuredClone(currentSnap),
        },
      });
      await flushAsyncTicks(8);
      expect(repoStore.snapshot?.stateVersion).toBe(broadcastVer);

      // 注入异仓高版本广播（生产事件名）-> 必须完全忽略
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId: 'foreign-repo-999',
        stateVersion: 999,
        seq: 2,
        payload: {
          repoId: 'foreign-repo-999',
          stateVersion: 999,
          indexVersion: 999,
          snapshot: makeRepoSnap('foreign-repo-999', { stateVersion: 999, headBranch: 'rogue' }),
        },
      });
      // 注入同仓旧版本广播（生产事件名）-> 必须忽略不回退版本
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId,
        stateVersion: 1,
        seq: 3,
        payload: {
          repoId,
          stateVersion: 1,
          indexVersion: 1,
          snapshot: makeRepoSnap(repoId, { stateVersion: 1, headBranch: 'stale-branch' }),
        },
      });
      await flushAsyncTicks(8);
      expect(repoStore.activeRepoId).toBe(repoId);
      expect(repoStore.snapshot?.headBranch).toBe('feat/11i-work');
      expect(repoStore.snapshot?.stateVersion).toBe(broadcastVer);

      // 7. Pull Merge：前台认证等待可达 + 异 opId 过滤 + 冲突横幅展示 + 正式 ACTION_DISPATCH Abort 恢复
      advanceLogicalClockMs(120);
      host.dispatchEvent(host.findByTestId(root, 'sync-pull-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(pullCalls).toHaveLength(1);
      expect(pullCalls[0].strategy).toBe('merge');
      expect(pullCalls[0].authMode).toBe('foregroundInteractive');

      pendingPullEmit!({
        kind: 'progress',
        operationId: 'foreign-sync-op',
        seq: 99,
        phase: 'Receiving',
        percent: 99,
        message: 'foreign stream must be ignored',
      });
      pendingPullEmit!({
        kind: 'authWaiting',
        operationId: pendingPullReq!.operationId,
        seq: 1,
        promptHint: 'Waiting for Askpass credentials',
      });
      flushSync();
      expect(host.findByTestId(root, 'sync-auth-waiting')).not.toBeNull();

      const mergeConfVer = currentSnap.stateVersion + 1;
      const mergeConfIdx = currentSnap.indexVersion + 1;
      currentSnap = makeRepoSnap(repoId, {
        stateVersion: mergeConfVer,
        indexVersion: mergeConfIdx,
        worktreePath: repoPath,
        headBranch: 'feat/11i-work',
        headOid: makeOid(404),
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
          canCreateBranchAtHead: true,
        },
        files: [
          {
            repoPath: 'shared.txt',
            displayPath: 'shared.txt',
            indexStatus: 'Conflicted',
            worktreeStatus: 'Conflicted',
            oldPath: null,
            isConflicted: true,
          },
        ],
      });
      currentRefs = { ...currentRefs, stateVersion: mergeConfVer, dirty: true };
      pendingPullEmit!({
        kind: 'completed',
        operationId: pendingPullReq!.operationId,
        seq: 2,
        stateVersion: mergeConfVer,
      });
      pendingPullDeferred!.resolve({
        operationId: pendingPullReq!.operationId,
        snapshot: structuredClone(currentSnap),
        refs: structuredClone(currentRefs),
        hasConflicts: true,
        rejectedNonFastForward: false,
        diagnosticOutput: 'CONFLICT (content): Merge conflict in shared.txt',
      });
      await flushAsyncTicks(12);

      expect(host.findByTestId(root, 'status-banner-operation')).not.toBeNull();
      expect(host.findByTestId(root, 'status-banner-action-continue')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'branches-tree')!.getAttribute('data-dirty')).toBe('true');
      expect(host.findByTestId(root, 'toolbar-branch-root')!.getAttribute('data-dirty')).toBe(
        'true',
      );
      expect(host.findByTestId(root, 'toolbar-branch-dirty-indicator')).not.toBeNull();
      const abortBtn = host.findByTestId(root, 'status-banner-action-abort')!;
      expect(abortBtn.disabled).toBe(false);
      host.dispatchEvent(abortBtn, 'click');
      await flushAsyncTicks(12);
      expect(exitDispatches).toHaveLength(1);
      expect(exitDispatches[0].repoId).toBe(repoId);
      expect(exitDispatches[0].actionId).toMatch(
        new RegExp(`^operation\\.exit:abort:[^:]+:${mergeConfVer}:${mergeConfIdx}$`),
      );
      expect(host.findByTestId(root, 'status-banner-operation')).toBeNull();
      expect(host.findByTestId(root, 'branches-tree')!.getAttribute('data-dirty')).toBe('false');
      expect(host.findByTestId(root, 'toolbar-branch-root')!.getAttribute('data-dirty')).toBe(
        'false',
      );
      expect(host.findByTestId(root, 'toolbar-branch-dirty-indicator')).toBeNull();

      // 8. Pull --rebase 完整闭环（I-R2-P1-12）：严格对齐真实后端 Rebase Detached 中间态样本
      //    （headKind='Detached', headBranch=null, headRef=null, dirty=true, canSkipOperation=true, 原分支 targetOid 保持 404 不提前改写）
      //    -> Stage All 解决冲突 -> Continue 正式 ACTION_DISPATCH -> 核验生产组件 DOM 与 repoStore 实际消费的分支目标、HEAD 与脏状态
      host.dispatchEvent(host.findByTestId(root, 'sync-pull-strategy-toggle')!, 'click');
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'sync-pull-strategy-rebase')!, 'click');
      await flushAsyncTicks(4);
      expect(host.findByTestId(root, 'sync-pull-btn')!.getAttribute('data-pull-strategy')).toBe(
        'rebase',
      );

      advanceLogicalClockMs(120);
      host.dispatchEvent(host.findByTestId(root, 'sync-pull-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(pullCalls).toHaveLength(2);
      expect(pullCalls[1].strategy).toBe('rebase');

      // 8a. 进入与真实后端快照一致的未解决 Rebase 冲突中间态（Detached HEAD + dirty=true + 分支引用尚未推进）
      const rbConfVer = currentSnap.stateVersion + 1;
      const rbConfIdx = currentSnap.indexVersion + 1;
      currentSnap = makeRepoSnap(repoId, {
        stateVersion: rbConfVer,
        indexVersion: rbConfIdx,
        worktreePath: repoPath,
        headKind: 'Detached',
        headBranch: null,
        headOid: makeOid(408),
        operationKind: 'Rebasing',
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
          canCreateBranchAtHead: true,
        },
        files: [
          {
            repoPath: 'shared.txt',
            displayPath: 'shared.txt',
            indexStatus: 'Conflicted',
            worktreeStatus: 'Conflicted',
            oldPath: null,
            isConflicted: true,
          },
        ],
      });
      currentRefs = {
        ...currentRefs,
        stateVersion: rbConfVer,
        headRef: null,
        headOid: makeOid(408),
        dirty: true,
        localBranches: currentRefs.localBranches.map((b) => ({
          ...b,
          isHead: false,
          targetOid: b.shortName === 'feat/11i-work' ? makeOid(404) : b.targetOid,
        })),
      };
      pendingPullEmit!({
        kind: 'completed',
        operationId: pendingPullReq!.operationId,
        seq: 1,
        stateVersion: rbConfVer,
      });
      pendingPullDeferred!.resolve({
        operationId: pendingPullReq!.operationId,
        snapshot: structuredClone(currentSnap),
        refs: structuredClone(currentRefs),
        hasConflicts: true,
        rejectedNonFastForward: false,
        diagnosticOutput: 'CONFLICT (content): Merge conflict in shared.txt during rebase',
      });
      await flushAsyncTicks(12);

      expect(host.findByTestId(root, 'status-banner-operation')).not.toBeNull();
      expect(host.findByTestId(root, 'status-banner-action-continue')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'status-banner-action-skip')).not.toBeNull();
      expect(host.findByTestId(root, 'status-banner-action-skip')!.disabled).toBe(false);
      expect(repoStore.snapshot?.headKind).toBe('Detached');
      expect(repoStore.snapshot?.headBranch).toBeNull();
      expect(repoStore.snapshot?.headOid).toBe(makeOid(408));
      expect(host.findByTestId(root, 'branches-tree')!.getAttribute('data-dirty')).toBe('true');
      expect(host.findByTestId(root, 'toolbar-branch-root')!.getAttribute('data-dirty')).toBe(
        'true',
      );
      expect(host.findByTestId(root, 'toolbar-branch-dirty-indicator')).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'toolbar-branch-current-label')!),
      ).toContain(makeOid(408).slice(0, 7));
      expect(
        host.findByTestId(root, 'branches-tree-branch-feat/11i-work')!.getAttribute('data-head'),
      ).toBeNull();
      // 点击侧栏分支预览其在 Rebase 中间态尚未推进的目标提交（404），再切回工作区执行 Stage All
      host.dispatchEvent(host.findByTestId(root, 'branches-tree-branch-feat/11i-work')!, 'click');
      await flushAsyncTicks(10);
      expect(host.getTextContent(root)).toContain(makeOid(404).slice(0, 7));
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-working-copy')!, 'click');
      await flushAsyncTicks(8);

      // 8b. 通过工作区 Stage All 触发 REPO_STAGE_PATHS 标记冲突已解决，确认 Continue 按钮解禁且仍保持 Rebase 中间脏态
      const stageAllBtn = host.findByTestId(root, 'file-list-stage-all')!;
      expect(stageAllBtn.disabled).toBe(false);
      host.dispatchEvent(stageAllBtn, 'click');
      await flushAsyncTicks(12);

      expect(stageCalls).toEqual([
        {
          repoId,
          paths: ['shared.txt'],
          expectedStateVersion: rbConfVer,
          expectedIndexVersion: rbConfIdx,
        },
      ]);
      const resolvedVer = currentSnap.stateVersion;
      const resolvedIdx = currentSnap.indexVersion;
      const continueBtn = host.findByTestId(root, 'status-banner-action-continue')!;
      expect(continueBtn.disabled).toBe(false);
      expect(host.findByTestId(root, 'branches-tree')!.getAttribute('data-dirty')).toBe('true');

      // 8c. 点击 Continue 触发正式 ACTION_DISPATCH，核验真实组件 DOM 与 repoStore 消费到的分支目标、HEAD 和脏状态
      const refsCountBeforeContinue = listRefsCount;
      host.dispatchEvent(continueBtn, 'click');
      await flushAsyncTicks(14);

      expect(exitDispatches).toHaveLength(2);
      expect(exitDispatches[1].repoId).toBe(repoId);
      expect(exitDispatches[1].actionId).toMatch(
        new RegExp(`^operation\\.exit:continue:[^:]+:${resolvedVer}:${resolvedIdx}$`),
      );
      expect(host.findByTestId(root, 'status-banner-operation')).toBeNull();
      expect(repoStore.snapshot?.headKind).toBe('Normal');
      expect(repoStore.snapshot?.headBranch).toBe('feat/11i-work');
      expect(repoStore.snapshot?.headOid).toBe(makeOid(409));
      expect(currentRefs.headOid).toBe(makeOid(409));
      expect(
        currentRefs.localBranches.find((b) => b.shortName === 'feat/11i-work')?.targetOid,
      ).toBe(makeOid(409));
      expect(listRefsCount).toBeGreaterThan(refsCountBeforeContinue);
      expect(host.findByTestId(root, 'branches-tree')!.getAttribute('data-dirty')).toBe('false');
      expect(host.findByTestId(root, 'toolbar-branch-root')!.getAttribute('data-dirty')).toBe(
        'false',
      );
      expect(host.findByTestId(root, 'toolbar-branch-dirty-indicator')).toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'toolbar-branch-current-label')!),
      ).toContain('feat/11i-work');
      const featBranchRowAfterContinue = host.findByTestId(
        root,
        'branches-tree-branch-feat/11i-work',
      )!;
      expect(featBranchRowAfterContinue.getAttribute('data-head')).toBe('true');
      host.dispatchEvent(featBranchRowAfterContinue, 'click');
      await flushAsyncTicks(10);
      expect(host.getTextContent(root)).toContain(makeOid(409).slice(0, 7));
      expect(getActiveIpcChannelCount()).toBe(0);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // I-R2-P1-14: 独立握手失败路径验收（PING 返回不匹配 nonce 时拒绝执行 APP_BOOTSTRAP 并暴露 InvalidInput 错误）
  // --------------------------------------------------------------------------
  it('11I Handshake Guard (I-R2-P1-14): rejects mismatched PING nonce and aborts APP_BOOTSTRAP hydration', async () => {
    let bootstrapCalls = 0;
    const seenNonces: string[] = [];
    const transport = create11ITransport({
      [IPC_COMMANDS.PING]: (args): PingResponse => {
        const req = readRequestArg<PingRequest>(args);
        seenNonces.push(req.nonce);
        return {
          pong: 'pong',
          nonce: `${req.nonce}-tampered`,
          serverTimeMs: logicalDateNowMs,
          platform: 'macos',
        };
      },
      [IPC_COMMANDS.APP_BOOTSTRAP]: () => {
        bootstrapCalls += 1;
        return makeBootstrap();
      },
      [IPC_COMMANDS.BOOKMARKS_LIST]: (): BookmarkStoreSnapshot => ({
        schemaVersion: 1,
        folders: [],
        bookmarks: [],
        recents: [],
      }),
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
        props: { windowLabel: 'main' },
      });
      await flushAsyncTicks(12);

      expect(seenNonces.length).toBeGreaterThanOrEqual(1);
      expect(bootstrapCalls).toBe(0);
      expect(repoStore.pingResponse).toBeNull();
      expect(repoStore.bootstrap).toBeNull();
      expect(repoStore.lastError?.code).toBe('InvalidInput');
      expect(repoStore.lastError?.message).toContain('handshake');
      expect(getActiveIpcChannelCount()).toBe(0);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // RES-R1-P1-07: 使用前缀明确可区分的 40 位 OID 验证生产 App.svelte 对 refs 完整 OID 的消费与脏分支目标拦截
  // --------------------------------------------------------------------------
  it('RES-R1-P1-07: verifies distinct-prefix 40-char OID consumption and rejects mismatched localBranch targetOid', async () => {
    const repoId = 'repo-res-p1-07-distinct-oid';
    const repoPath = '/tmp/turret-ui-11i/distinct-oid-repo';
    const oidBefore = 'a110404000000000000000000000000000000404';
    const oidDetached = 'b220408000000000000000000000000000000408';
    const oidAfter = 'c330409000000000000000000000000000000409';

    let currentSnap = makeRepoSnap(repoId, {
      stateVersion: 1,
      indexVersion: 1,
      worktreePath: repoPath,
      headKind: 'Detached',
      headBranch: null,
      headOid: oidDetached,
      operationKind: 'Rebasing',
      conflictCount: 0,
      conflictedPaths: [],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: true,
        canStage: false,
        canUnstage: true,
        canContinueOperation: true,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
      files: [
        {
          repoPath: 'shared.txt',
          displayPath: 'shared.txt',
          indexStatus: 'Modified',
          worktreeStatus: 'Unmodified',
          oldPath: null,
          isConflicted: false,
        },
      ],
    });

    let currentRefs: RefTreeSnapshot = {
      repoId,
      stateVersion: 1,
      headRef: null,
      headOid: oidDetached,
      dirty: true,
      localBranches: [
        makeRefEntry('feat/11i-work', oidBefore, {
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
        }),
      ],
      remoteBranches: [],
      tags: [],
      lastFetchTimestampMs: null,
    };

    const transport = create11ITransport({
      [IPC_COMMANDS.APP_BOOTSTRAP]: () => makeBootstrap(),
      [IPC_COMMANDS.BOOKMARKS_LIST]: (): BookmarkStoreSnapshot => ({
        schemaVersion: 1,
        folders: [],
        bookmarks: [],
        recents: [],
      }),
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
        outcome: 'OpenedNew',
        windowLabel: 'main',
        repoId,
        canonicalWorktreePath: repoPath,
        canonicalGitDirPath: `${repoPath}/.git`,
        snapshot: structuredClone(currentSnap),
      }),
      [IPC_COMMANDS.REPO_LIST_REFS]: () => structuredClone(currentRefs),
      [IPC_COMMANDS.REPO_GET_SNAPSHOT]: () => structuredClone(currentSnap),
      [IPC_COMMANDS.REPO_LIST_HISTORY]: (args): CommitHistoryPage => {
        const req = readRequestArg<CommitHistoryRequest>(args);
        const matchedBranch = req.refName
          ? currentRefs.localBranches.find(
              (b) => b.fullName === req.refName || b.shortName === req.refName,
            )
          : undefined;
        const oid = matchedBranch?.targetOid ?? currentSnap.headOid!;
        return {
          repoId,
          refName: req.refName,
          requestId: req.requestId,
          stateVersion: currentSnap.stateVersion,
          entries: [
            makeCommitEntry(
              oid,
              `distinct-commit-${oid.slice(0, 7)}`,
              'Hyacine',
              'hyacine@turret.local',
              true,
            ),
          ],
          nextCursor: null,
          hasMore: false,
        };
      },
      [IPC_COMMANDS.REPO_GET_COMMIT_DETAIL]: (args): CommitDetailResponse => {
        const req = readRequestArg<CommitDetailRequest>(args);
        return makeCommitDetail(
          repoId,
          req.requestId,
          makeCommitEntry(
            req.commitOid,
            `distinct-commit-${req.commitOid.slice(0, 7)}`,
            'Hyacine',
            'hyacine@turret.local',
            false,
          ),
        );
      },
      [IPC_COMMANDS.ACTION_DISPATCH]: (args): unknown => {
        const actionId = readArgString(args, 'actionId') ?? '';
        if (actionId.startsWith('operation.exit:continue:')) {
          const nextVer = currentSnap.stateVersion + 1;
          currentSnap = makeRepoSnap(repoId, {
            stateVersion: nextVer,
            indexVersion: currentSnap.indexVersion + 1,
            worktreePath: repoPath,
            headKind: 'Normal',
            headBranch: 'feat/11i-work',
            headOid: oidAfter,
            operationKind: 'None',
            conflictCount: 0,
            conflictedPaths: [],
            files: [],
          });
          currentRefs = {
            ...currentRefs,
            stateVersion: nextVer,
            headRef: 'refs/heads/feat/11i-work',
            headOid: oidAfter,
            dirty: false,
            localBranches: [
              makeRefEntry('feat/11i-work', oidAfter, {
                isHead: true,
                upstreamFullName: null,
                aheadBehind: null,
              }),
            ],
          };
          return null;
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
        props: { windowLabel: 'main' },
      });
      await flushAsyncTicks(12);

      // 打开仓库进入 Rebase Detached 中间态，验证明确不同前缀的 7 位短 OID 可精准区分
      await openRepoInToolbar(host, root, repoPath);
      await flushAsyncTicks(14);

      const toolbarBranchText = host.getTextContent(
        host.findByTestId(root, 'toolbar-branch-current-label')!,
      );
      expect(toolbarBranchText).toContain('b220408');
      expect(toolbarBranchText).not.toContain('a110404');
      expect(toolbarBranchText).not.toContain('c330409');

      // 点击侧栏 feat/11i-work 确认中间态引用目标仍是 a110404（区别于 b220408 / c330409）
      host.dispatchEvent(host.findByTestId(root, 'branches-tree-branch-feat/11i-work')!, 'click');
      await flushAsyncTicks(10);
      expect(host.getTextContent(root)).toContain('distinct-commit-a110404');
      expect(host.getTextContent(root)).not.toContain('distinct-commit-c330409');
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-working-copy')!, 'click');
      await flushAsyncTicks(8);

      // 触发 Continue 后，验证后端推送的 40 位 OID（c330409...）被生产组件真正消费
      const continueBtn = host.findByTestId(root, 'status-banner-action-continue')!;
      expect(continueBtn.disabled).toBe(false);
      host.dispatchEvent(continueBtn, 'click');
      await flushAsyncTicks(14);

      expect(repoStore.snapshot?.headOid).toBe(oidAfter);
      expect(currentRefs.headOid).toBe(oidAfter);
      expect(
        currentRefs.localBranches.find((b) => b.shortName === 'feat/11i-work')?.targetOid,
      ).toBe(oidAfter);

      const branchRowAfter = host.findByTestId(root, 'branches-tree-branch-feat/11i-work')!;
      expect(branchRowAfter.getAttribute('data-head')).toBe('true');
      host.dispatchEvent(branchRowAfter, 'click');
      await flushAsyncTicks(10);
      const commitListEl = host.findByTestId(root, 'commit-list-root')!;
      expect(host.getTextContent(commitListEl)).toContain('distinct-commit-c330409');
      expect(host.getTextContent(commitListEl)).not.toContain('distinct-commit-a110404');

      // 反向核验：生产 `shouldAcceptTransactionalRefs` 必须拒绝 `localBranch.targetOid` 与 `snapshot.headOid` 不一致的脏引用树
      const appMod: object = await import('../../src/App.svelte');
      const rawAcceptFn: unknown = Reflect.get(appMod, 'shouldAcceptTransactionalRefs');
      expect(typeof rawAcceptFn).toBe('function');
      const shouldAccept = rawAcceptFn as (params: {
        snapshotApplied: boolean;
        expectedRepoId: string;
        incomingSnapshot: RepoSnapshot;
        incomingRefs: RefTreeSnapshot;
        currentRefs: RefTreeSnapshot | null;
        refreshFailed?: boolean;
      }) => boolean;
      const mismatchedRefs: RefTreeSnapshot = {
        ...structuredClone(currentRefs),
        stateVersion: currentSnap.stateVersion + 1,
        headOid: oidAfter,
        localBranches: [
          makeRefEntry('feat/11i-work', oidBefore, {
            isHead: true,
            upstreamFullName: null,
            aheadBehind: null,
          }),
        ],
      };
      const snapForCheck = { ...structuredClone(currentSnap), stateVersion: currentSnap.stateVersion + 1 };
      expect(
        shouldAccept({
          snapshotApplied: true,
          expectedRepoId: repoId,
          incomingSnapshot: snapForCheck,
          incomingRefs: mismatchedRefs,
          currentRefs,
          refreshFailed: false,
        }),
      ).toBe(false);
      expect(
        shouldAccept({
          snapshotApplied: true,
          expectedRepoId: repoId,
          incomingSnapshot: snapForCheck,
          incomingRefs: {
            ...mismatchedRefs,
            localBranches: [
              makeRefEntry('feat/11i-work', oidAfter, {
                isHead: true,
                upstreamFullName: null,
                aheadBehind: null,
              }),
            ],
          },
          currentRefs,
          refreshFailed: false,
        }),
      ).toBe(true);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // RES-R1-P1-01: RepoIdentity 在不确定写入/需要恢复重扫时禁用保存，且点击恢复先真正执行仓库恢复重扫再重读身份
  // --------------------------------------------------------------------------
  it('RES-R1-P1-01: RepoIdentity blocks saves when needsRecovery is active and runs real repo recovery before reloading identity', async () => {
    const repoId = 'repo-res-p1-01-recovery-ui';
    const callOrder: string[] = [];
    let recoverShouldFail = true;

    const initialIdentity: RepoIdentitySnapshot = {
      repoId,
      gitDirPath: '/tmp/turret-ui-11i/recovery-repo/.git',
      commonGitDirPath: '/tmp/turret-ui-11i/recovery-repo/.git',
      sharesGitDir: false,
      configVersion: 'cfg-ver-1',
      userName: { localValue: 'Before', effectiveValue: 'Before', origin: 'Local' },
      userEmail: { localValue: 'before@turret.local', effectiveValue: 'before@turret.local', origin: 'Local' },
      gpgSign: { localSetting: 'Inherit', effectiveEnabled: false, origin: 'Unset' },
    };
    const recoveredIdentity: RepoIdentitySnapshot = {
      ...initialIdentity,
      configVersion: 'cfg-ver-2',
      userName: { localValue: 'Recovered', effectiveValue: 'Recovered', origin: 'Local' },
    };

    let identityLoads = 0;
    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const RepoIdentityComp = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/settings/RepoIdentity.svelte',
        host.renderer,
      );
      mounted = mount(RepoIdentityComp, {
        target: root,
        renderer: host.renderer,
        props: {
          repoId,
          repoLabel: 'recovery-repo',
          getIdentity: async () => {
            identityLoads += 1;
            callOrder.push(`getIdentity#${identityLoads}`);
            return identityLoads === 1 ? structuredClone(initialIdentity) : structuredClone(recoveredIdentity);
          },
          setIdentity: async () => {
            callOrder.push('setIdentity');
            const err: CommandError = {
              code: 'IoError',
              message: 'post-write rescan failed with uncertain outcome',
              retryable: false,
              details: {
                reason: 'identity_post_write_failure',
                needsRecovery: true,
                writeOutcomeUncertain: true,
                mutatedFields: ['user.name'],
                uncertainFields: ['user.email'],
                failedFields: ['user.email'],
                recoveryHint: '请先执行仓库恢复重扫',
              },
              operationId: 'op-ui-recover',
              latestStateVersion: 1,
              latestIndexVersion: 1,
            };
            throw err;
          },
          recoverRepo: async (targetId: string) => {
            callOrder.push(`recoverRepo:${targetId}`);
            if (recoverShouldFail) {
              throw {
                code: 'IoError',
                message: 'HEAD still broken during first recovery attempt',
                retryable: false,
              };
            }
          },
        },
      });
      await flushAsyncTicks(12);

      // 发起保存，触发后端不确定结果 + needsRecovery
      const nameInput = host.findByTestId(root, 'repo-identity-userName-input')!;
      nameInput.value = 'After';
      host.dispatchEvent(nameInput, 'input');
      await flushAsyncTicks(4);

      const saveBtn = host.findByTestId(root, 'repo-identity-save-btn')!;
      expect(saveBtn.disabled).toBe(false);
      host.dispatchEvent(saveBtn, 'click');
      await flushAsyncTicks(12);

      const panel = host.findByTestId(root, 'repo-identity-panel')!;
      expect(panel.getAttribute('data-needs-recovery')).toBe('true');
      expect(host.findByTestId(root, 'repo-identity-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'repo-identity-save-btn')!.disabled).toBe(true);

      // 首次恢复失败：必须保持 needsRecovery = true，绝不放行保存
      const recoverBtn = host.findByTestId(root, 'repo-identity-recover-btn')!;
      host.dispatchEvent(recoverBtn, 'click');
      await flushAsyncTicks(12);
      expect(panel.getAttribute('data-needs-recovery')).toBe('true');
      expect(host.findByTestId(root, 'repo-identity-save-btn')!.disabled).toBe(true);
      expect(identityLoads).toBe(1);

      // 修复磁盘后再次点击恢复：必须先执行 recoverRepo 再执行 getIdentity，随后解除 needsRecovery
      recoverShouldFail = false;
      host.dispatchEvent(host.findByTestId(root, 'repo-identity-recover-btn')!, 'click');
      await flushAsyncTicks(12);

      expect(panel.getAttribute('data-needs-recovery')).toBe('false');
      expect(host.findByTestId(root, 'repo-identity-recovery-banner')).toBeNull();
      expect(callOrder).toEqual([
        'getIdentity#1',
        'setIdentity',
        `recoverRepo:${repoId}`,
        `recoverRepo:${repoId}`,
        'getIdentity#2',
      ]);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  // --------------------------------------------------------------------------
  // RES-R1-P1-02: Clone 交付开窗返回 ReservedConcurrent 时，绝不提前调用 bookmarksMutate 登记书签分组
  // --------------------------------------------------------------------------
  it('RES-R1-P1-02: App does not mutate bookmark folder when clone delivery window open returns ReservedConcurrent', async () => {
    const repoId = 'repo-res-p1-02-concurrent-clone';
    const worktreePath = '/tmp/turret-ui-11i/clone-reserved-concurrent';
    const folderId = 'folder-res-p1-02';
    const bookmarkMutations: BookmarkMutationRequest[] = [];
    let pendingCloneEmit: ((frame: CloneStreamFrame) => void) | null = null;
    let pendingCloneDeferred: Deferred<CloneRepoResponse> | null = null;

    const transport = create11ITransport({
      [IPC_COMMANDS.APP_BOOTSTRAP]: () => makeBootstrap(),
      [IPC_COMMANDS.BOOKMARKS_LIST]: (): BookmarkStoreSnapshot => ({
        schemaVersion: 1,
        folders: [{ id: folderId, name: 'Workspaces', parentId: null, sortOrder: 0 }],
        bookmarks: [],
        recents: [],
      }),
      [IPC_COMMANDS.BOOKMARKS_MUTATE]: (args): BookmarkStoreSnapshot => {
        const req = readRequestArg<BookmarkMutationRequest>(args);
        bookmarkMutations.push(req);
        return {
          schemaVersion: 1,
          folders: [{ id: folderId, name: 'Workspaces', parentId: null, sortOrder: 0 }],
          bookmarks: [],
          recents: [],
        };
      },
      [IPC_COMMANDS.REPO_CLONE]: (args): Promise<CloneRepoResponse> => {
        pendingCloneEmit = readCloneChannelEmit(args);
        pendingCloneDeferred = createDeferred<CloneRepoResponse>();
        return pendingCloneDeferred.promise;
      },
      [IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO]: (): WindowFocusResponse => ({
        outcome: 'ReservedConcurrent',
        windowLabel: 'repo-win-other',
        repoId,
        canonicalWorktreePath: worktreePath,
        canonicalGitDirPath: `${worktreePath}/.git`,
        snapshot: null,
      }),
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
        props: { windowLabel: 'main' },
      });
      await flushAsyncTicks(12);

      // 切换到书签页，打开克隆弹窗并选择分组执行克隆
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-bookmarks')!, 'click');
      await flushAsyncTicks(8);
      const openCloneBtn = host.findByTestId(root, 'bookmarks-clone-btn')!;
      host.dispatchEvent(openCloneBtn, 'click');
      await flushAsyncTicks(8);

      const urlInput = host.findByTestId(root, 'clone-remote-url-input')!;
      urlInput.value = 'https://example.invalid/turret/demo.git';
      host.dispatchEvent(urlInput, 'input');

      const targetInput = host.findByTestId(root, 'clone-target-path-input')!;
      targetInput.value = worktreePath;
      host.dispatchEvent(targetInput, 'input');

      const folderSelect = host.findByTestId(root, 'clone-folder-select')!;
      folderSelect.value = folderId;
      host.dispatchEvent(folderSelect, 'change');
      await flushAsyncTicks(4);

      host.dispatchEvent(host.findByTestId(root, 'clone-submit-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(pendingCloneDeferred).not.toBeNull();

      pendingCloneEmit!({
        kind: 'completed',
        operationId: 'op-clone-reserved-concurrent',
        seq: 1,
        repoId,
        worktreePath,
        canonicalGitDirPath: `${worktreePath}/.git`,
        stateVersion: 1,
      });
      pendingCloneDeferred!.resolve({
        operationId: 'op-clone-reserved-concurrent',
        terminalKind: 'completed',
        repoId,
        worktreePath,
        cleanupStatus: 'NotNeeded',
        retainedTempPath: null,
      });
      await flushAsyncTicks(14);

      expect(bookmarkMutations).toEqual([]);
      expect(getActiveIpcChannelCount()).toBe(0);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});
