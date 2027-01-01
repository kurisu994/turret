// M1.2 Wave 3B 真实 App.svelte 端到端 UI 测试：
// 1. 12B.4 Stash：保存 Stash、侧栏切入 Stashes、Worktree/IndexOnly 切换、Pop dropError 显眼告警、Drop 二次确认与切仓隔离；
// 2. 12C.2 History：右键菜单零 Cherry-pick 发起入口、合并提交 Revert mainline 冲突进入 Reverting、顶栏 Continue/Abort（含确认）与 Reset Hard 高危确认；
// 3. 12C.3 Force-Push with Lease：工具栏下拉独立入口、高危确认弹窗、stale-lease 拒绝、在途取消触发 Wave 2B 恢复锁与手动刷新原子解锁。
import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  emitLocalIpcEvent,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type CommandError,
  type DiffResponse,
  type FetchRequest,
  type ForcePushWithLeaseRequest,
  type NativeWindowBridge,
  type PrepareDiscardFilesResponse,
  type PullRequest,
  type PushRequest,
  type RepoSnapshot,
  type ResetCommitRequest,
  type ResetCommitResponse,
  type RevertAbortRequest,
  type RevertCommitRequest,
  type RevertCommitResponse,
  type StashDetailRequest,
  type StashDetailResponse,
  type StashDropRequest,
  type StashEntry,
  type StashListRequest,
  type StashListResponse,
  type StashMutationResponse,
  type StashPopRequest,
  type StashSaveRequest,
  type StashSaveResponse,
  type WindowKind,
} from '$lib/ipc';
import { TAURI_ACTION_EVENT_NAME } from '$lib/actions';
import type {
  BookmarkStoreSnapshot,
  CommitHistoryPage,
  CommitHistoryRequest,
  CommitSummaryEntry,
  ListRefsRequest,
  RefTreeSnapshot,
  SyncOperationResponse,
  WindowFocusRequest,
  WindowFocusResponse,
} from '$lib/ipc_m11';
import { draftStore } from '$stores/draft.svelte';
import { layoutStore } from '$stores/layout.svelte';
import { repoStore } from '$stores/repo.svelte';
import {
  compileClientSvelteComponent,
  createInMemorySvelteRenderer,
  createMockKeyboardEvent,
  flushMicrotasks,
  flushSync,
  mount,
  unmount,
  type TestElementNode,
} from './a-shared';

interface AppMountProps extends Record<string, unknown> {
  windowLabel?: string;
  windowBridge?: NativeWindowBridge | null;
}

function asIpcResult<T>(value: unknown): T {
  return value as T;
}

function readArgString(
  args: Record<string, unknown> | undefined,
  key: string,
): string | null {
  const val = args?.[key];
  return typeof val === 'string' ? val : null;
}

function readRequestArg<T>(args: Record<string, unknown> | undefined): T {
  return args?.request as T;
}

async function flushAsyncTicks(rounds = 14): Promise<void> {
  await flushMicrotasks(rounds);
  flushSync();
}

function sleepMs(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

function makeOid(seed: number): string {
  return seed.toString(16).padStart(40, 'a');
}

function makeMockBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-w3b-ui-app-data',
    defaultLayout: { ...DEFAULT_MAIN_LAYOUT },
    gitAvailable: true,
    gitVersion: 'git version 2.54.0',
    diffThresholds: {
      maxDiffLines: 10_000,
      maxDiffBytes: 2_000_000,
      maxDiffLineChars: 2_000,
      diffChunkMaxLines: 500,
      diffChunkMaxBytes: 262_144,
    },
  };
}

function makeEmptyBookmarks(): BookmarkStoreSnapshot {
  return {
    schemaVersion: 1,
    folders: [],
    bookmarks: [],
    recents: [],
  };
}

function makeSnapshot(overrides: Partial<RepoSnapshot> = {}): RepoSnapshot {
  return {
    repoId: 'repo-w3b',
    worktreePath: '/tmp/repo-w3b',
    gitDirPath: '/tmp/repo-w3b/.git',
    stateVersion: 10,
    indexVersion: 3,
    headKind: 'Normal',
    headBranch: 'main',
    headOid: makeOid(100),
    operationKind: 'None',
    operationStep: null,
    operationTotal: null,
    conflictCount: 0,
    conflictedPaths: [],
    files: [
      {
        repoPath: 'src/index.ts',
        displayPath: 'src/index.ts',
        indexStatus: 'Modified',
        worktreeStatus: 'Modified',
        isConflicted: false,
        oldPath: null,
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
    ...overrides,
  };
}

function makeRefs(
  repoId: string,
  localOid: string,
  remoteOid: string,
  stateVersion: number,
  branchName = 'main',
): RefTreeSnapshot {
  return {
    repoId,
    stateVersion,
    headRef: `refs/heads/${branchName}`,
    headOid: localOid,
    dirty: false,
    lastFetchTimestampMs: 1_710_000_000_000,
    localBranches: [
      {
        fullName: `refs/heads/${branchName}`,
        shortName: branchName,
        kind: 'LocalBranch',
        targetOid: localOid,
        isHead: true,
        upstreamFullName: `refs/remotes/origin/${branchName}`,
        aheadBehind: { ahead: 2, behind: 1, diverged: true },
        remoteName: 'origin',
      },
    ],
    remoteBranches: [
      {
        fullName: `refs/remotes/origin/${branchName}`,
        shortName: `origin/${branchName}`,
        kind: 'RemoteBranch',
        targetOid: remoteOid,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: 'origin',
        trackableBranchName: branchName,
      },
    ],
    tags: [],
  };
}

async function openRepoThroughToolbar(
  host: ReturnType<typeof createInMemorySvelteRenderer>,
  root: TestElementNode,
  repoPath: string,
): Promise<void> {
  await sleepMs(95);
  host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-open-repo')!, 'click');
  await flushAsyncTicks(6);
  const input = host.findByTestId(root, 'toolbar-open-repo-input')!;
  input.value = repoPath;
  host.dispatchEvent(input, 'input');
  await sleepMs(95);
  host.dispatchEvent(host.findByTestId(root, 'toolbar-open-repo-prompt')!, 'submit');
  await flushAsyncTicks(16);
}

afterEach(() => {
  if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
    Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
  }
  if (typeof document !== 'undefined' && document.documentElement?.dataset) {
    delete document.documentElement.dataset.theme;
  }
  setIpcTransportAdapter(null);
  repoStore.reset();
  draftStore.reset();
  layoutStore.reset();
});

describe('M1.2 Wave 3B 真实 App.svelte 端到端 UI 验收', () => {
  it('12B.4 真实 App.svelte：工具栏 Save Stash、侧栏 Stashes 视图、Worktree/IndexOnly 切换、Pop dropError 告警与 Drop 二次确认', async () => {
    const repoId = 'repo-w3b-stash';
    const repoPath = `/tmp/${repoId}`;
    const oidHead = makeOid(201);
    const oidStash = makeOid(202);
    let currentSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 10,
      headOid: oidHead,
    });
    const refs = makeRefs(repoId, oidHead, oidHead, 10);
    const stashEntry: StashEntry = {
      stashOid: oidStash,
      index: 0,
      refName: 'stash@{0}',
      branchName: 'main',
      message: '保存首页重构',
      timestampMs: 1_710_000_000_000,
      baseCommitOid: oidHead,
      hasUntracked: true,
      hasIndexChanges: true,
      fileCount: 2,
    };

    const saveReqs: StashSaveRequest[] = [];
    const detailReqs: StashDetailRequest[] = [];
    const popReqs: StashPopRequest[] = [];
    const dropReqs: StashDropRequest[] = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          if (readArgString(args, 'actionId') === 'ai.secret.status') {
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
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId,
            canonicalWorktreePath: repoPath,
            canonicalGitDirPath: `${repoPath}/.git`,
            snapshot: structuredClone(currentSnap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<ListRefsRequest>(args);
          expect(req.repoId).toBe(repoId);
          return asIpcResult<T>(structuredClone(refs));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(structuredClone(currentSnap));
        }
        if (command === IPC_COMMANDS.REPO_STASH_SAVE) {
          const req = readRequestArg<StashSaveRequest>(args);
          saveReqs.push(req);
          currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1, files: [] };
          const resp: StashSaveResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(currentSnap),
            createdEntry: stashEntry,
            identityUncertain: false,
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_LIST_STASHES) {
          const req = readRequestArg<StashListRequest>(args);
          const resp: StashListResponse = {
            repoId: req.repoId,
            stateVersion: currentSnap.stateVersion,
            stashes: dropReqs.length > 0 ? [] : [stashEntry],
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_GET_STASH_DETAIL) {
          const req = readRequestArg<StashDetailRequest>(args);
          detailReqs.push(req);
          const src = req.previewSource ?? 'Worktree';
          const resp: StashDetailResponse = {
            repoId: req.repoId,
            stateVersion: currentSnap.stateVersion,
            entry: stashEntry,
            files: [
              {
                repoPath: 'src/index.ts',
                displayPath: 'src/index.ts',
                status: 'Modified',
                oldPath: null,
                source: 'Worktree',
                isUntracked: false,
                isIndexOnly: false,
                additions: 2,
                deletions: 1,
              },
              {
                repoPath: 'src/index.ts',
                displayPath: 'src/index.ts',
                status: 'Modified',
                oldPath: null,
                source: 'IndexOnly',
                isUntracked: false,
                isIndexOnly: true,
                additions: 1,
                deletions: 0,
              },
            ],
            preview: {
              repoPath: 'src/index.ts',
              displayPath: 'src/index.ts',
              source: src,
              isUntracked: false,
              isIndexOnly: src === 'IndexOnly',
              isBinary: false,
              truncated: false,
              truncatedReasons: [],
              diffText:
                src === 'IndexOnly'
                  ? '@@ -1 +1 @@\n+from-index-only\n'
                  : '@@ -1 +1 @@\n+from-worktree\n',
              totalLines: 2,
            },
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_STASH_POP) {
          const req = readRequestArg<StashPopRequest>(args);
          popReqs.push(req);
          currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
          const resp: StashMutationResponse = {
            operationId: req.operationId,
            targetStashOid: req.expectedStashOid,
            snapshot: structuredClone(currentSnap),
            hasConflicts: false,
            stashPreserved: true,
            stashDropped: false,
            dropStatus: 'Preserved',
            preservationUncertain: false,
            dropError: {
              code: 'ExternalLock',
              message: 'refs/stash.lock 冲突',
              retryable: true,
              details: null,
            },
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_STASH_DROP) {
          const req = readRequestArg<StashDropRequest>(args);
          dropReqs.push(req);
          currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
          const resp: StashMutationResponse = {
            operationId: req.operationId,
            targetStashOid: req.expectedStashOid,
            snapshot: structuredClone(currentSnap),
            hasConflicts: false,
            stashPreserved: false,
            stashDropped: true,
            dropStatus: 'Dropped',
            preservationUncertain: false,
            dropError: null,
          };
          return asIpcResult<T>(resp);
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await openRepoThroughToolbar(host, root, repoPath);

      // 1. 点击工具栏 Stash 按钮打开 Save Stash 对话框并保存
      await sleepMs(95);
      const toolbarStashBtn = host.findByTestId(root, 'toolbar-btn-stash')!;
      expect(toolbarStashBtn.disabled).toBe(false);
      host.dispatchEvent(toolbarStashBtn, 'click');
      await flushAsyncTicks(8);

      expect(host.findByTestId(root, 'stash-save-dialog')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'stash-save-message-input')!, 'input', {
        currentTarget: { value: '保存首页重构' },
        target: { value: '保存首页重构' },
      });
      host.dispatchEvent(host.findByTestId(root, 'stash-save-include-untracked')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      host.dispatchEvent(host.findByTestId(root, 'stash-save-form')!, 'submit');
      await flushAsyncTicks(12);
      expect(saveReqs).toHaveLength(1);
      expect(saveReqs[0]?.message).toBe('保存首页重构');
      expect(saveReqs[0]?.includeUntracked).toBe(true);
      expect(host.findByTestId(root, 'stash-save-dialog')).toBeNull();

      // 2. 点击侧边栏 Stashes 切入 Stashes 视图，加载列表和详情并切换 IndexOnly 预览
      const sidebarStashes = host.findByTestId(root, 'sidebar-item-stashes')!;
      expect(sidebarStashes).not.toBeNull();
      host.dispatchEvent(sidebarStashes, 'click');
      await flushAsyncTicks(14);

      expect(host.findByTestId(root, 'stash-list-root')).not.toBeNull();
      expect(host.findByTestId(root, 'stash-details-root')).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'stash-preview-diff-content')!),
      ).toContain('from-worktree');

      host.dispatchEvent(host.findByTestId(root, 'stash-preview-source-index-only')!, 'click');
      await flushAsyncTicks(12);
      expect(detailReqs[detailReqs.length - 1]?.previewSource).toBe('IndexOnly');
      expect(
        host.getTextContent(host.findByTestId(root, 'stash-preview-diff-content')!),
      ).toContain('from-index-only');

      // 3. 点击 Pop -> 返回 dropError -> 展示显眼告警，绝不误报成功
      host.dispatchEvent(host.findByTestId(root, 'stash-pop-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(popReqs).toHaveLength(1);
      expect(host.findByTestId(root, 'stash-pop-drop-error-banner')).not.toBeNull();

      // 4. 点击 Drop -> 弹出二次确认框 -> 取消零调用 -> 确认后才调用 repo_stash_drop
      host.dispatchEvent(host.findByTestId(root, 'stash-drop-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'stash-drop-dialog')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'stash-drop-cancel-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(dropReqs).toHaveLength(0);

      host.dispatchEvent(host.findByTestId(root, 'stash-drop-btn')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'stash-drop-confirm-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(dropReqs).toHaveLength(1);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('12C.2 真实 App.svelte：History 右键菜单零 Cherry-pick、合并提交 Revert mainline 冲突进入 Reverting、横幅 Abort 二次确认与 Reset Hard 高危门禁', async () => {
    const repoId = 'repo-w3b-history';
    const repoPath = `/tmp/${repoId}`;
    const oidHead = makeOid(301);
    const oidMerge = makeOid(302);
    const oidParent1 = makeOid(303);
    const oidParent2 = makeOid(304);

    let currentSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 20,
      headOid: oidHead,
    });
    const refs = makeRefs(repoId, oidHead, oidHead, 20);
    const mergeCommit: CommitSummaryEntry = {
      oid: oidMerge,
      shortOid: oidMerge.slice(0, 7),
      subject: 'Merge branch feature/pay into main',
      authorName: 'Bob',
      authorEmail: 'bob@example.com',
      authorTimestampSec: 1_710_000_000,
      committerTimestampSec: 1_710_000_000,
      parentOids: [oidParent1, oidParent2],
      refBadges: ['main'],
      isHead: true,
      isMerge: true,
      isRoot: false,
    };

    const revertReqs: RevertCommitRequest[] = [];
    const abortReqs: RevertAbortRequest[] = [];
    const resetRawReqs: Array<Record<string, unknown>> = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          if (readArgString(args, 'actionId') === 'ai.secret.status') {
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
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId,
            canonicalWorktreePath: repoPath,
            canonicalGitDirPath: `${repoPath}/.git`,
            snapshot: structuredClone(currentSnap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>({
            ...structuredClone(refs),
            stateVersion: currentSnap.stateVersion,
          });
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(structuredClone(currentSnap));
        }
        if (command === IPC_COMMANDS.REPO_LIST_HISTORY) {
          const req = readRequestArg<CommitHistoryRequest>(args);
          const page: CommitHistoryPage = {
            repoId,
            refName: req.refName,
            requestId: req.requestId,
            stateVersion: currentSnap.stateVersion,
            entries: [mergeCommit],
            nextCursor: null,
            hasMore: false,
          };
          return asIpcResult<T>(page);
        }
        if (command === IPC_COMMANDS.REPO_GET_COMMIT_DETAIL) {
          return asIpcResult<T>({
            repoId,
            stateVersion: currentSnap.stateVersion,
            oid: oidMerge,
            shortOid: oidMerge.slice(0, 7),
            subject: mergeCommit.subject,
            body: '',
            authorName: 'Bob',
            authorEmail: 'bob@example.com',
            authorTimestampSec: 1_710_000_000,
            committerName: 'Bob',
            committerEmail: 'bob@example.com',
            committerTimestampSec: 1_710_000_000,
            parentOids: [oidParent1, oidParent2],
            refBadges: ['main'],
            files: [],
            diffTargetParentOid: oidParent1,
          });
        }
        if (command === IPC_COMMANDS.REPO_REVERT_COMMIT) {
          const req = readRequestArg<RevertCommitRequest>(args);
          revertReqs.push(req);
          currentSnap = {
            ...currentSnap,
            stateVersion: currentSnap.stateVersion + 1,
            operationKind: 'Reverting',
            conflictCount: 1,
            conflictedPaths: ['src/pay.ts'],
            allowedActions: {
              ...currentSnap.allowedActions,
              canContinueOperation: false,
              canAbortOperation: true,
            },
          };
          const resp: RevertCommitResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(currentSnap),
            hasConflicts: true,
            createdCommitOid: null,
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_REVERT_ABORT) {
          const req = readRequestArg<RevertAbortRequest>(args);
          abortReqs.push(req);
          currentSnap = {
            ...currentSnap,
            stateVersion: currentSnap.stateVersion + 1,
            operationKind: 'None',
            conflictCount: 0,
            conflictedPaths: [],
          };
          const resp: RevertCommitResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(currentSnap),
            hasConflicts: false,
            createdCommitOid: null,
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_RESET_COMMIT) {
          const raw = args?.request as Record<string, unknown>;
          const req = readRequestArg<ResetCommitRequest>(args);
          resetRawReqs.push(raw);
          currentSnap = {
            ...currentSnap,
            stateVersion: currentSnap.stateVersion + 1,
            headOid: req.targetCommitOid,
          };
          const resp: ResetCommitResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(currentSnap),
            previousHeadOid: oidHead,
            newHeadOid: req.targetCommitOid,
            mode: req.mode,
          };
          return asIpcResult<T>(resp);
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await openRepoThroughToolbar(host, root, repoPath);

      // 1. 切到 History 视图并右键合并提交行打开 HistoryMenu
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(14);

      const commitRow = host.findByTestId(root, 'commit-list-row')!;
      expect(commitRow).not.toBeNull();
      host.dispatchEvent(commitRow, 'contextmenu', { clientX: 200, clientY: 180 });
      await flushAsyncTicks(6);

      const menu = host.findByTestId(root, 'history-context-menu')!;
      expect(menu).not.toBeNull();
      // 严禁出现任何 Cherry-pick 发起入口
      expect(host.getTextContent(menu).toLowerCase()).not.toContain('cherry');

      // 2. 点击 Revert 打开 RevertDialog，选择 mainline=2 提交并触发 Reverting 冲突横幅
      host.dispatchEvent(host.findByTestId(root, 'history-menu-action-revert_commit')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'revert-dialog')).not.toBeNull();
      expect(host.findByTestId(root, 'revert-mainline-group')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'revert-mainline-radio-2')!, 'change');
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'revert-dialog')!, 'submit');
      await flushAsyncTicks(12);

      expect(revertReqs).toHaveLength(1);
      expect(revertReqs[0]?.mainline).toBe(2);

      // 3. 顶部出现进行中 Revert 横幅：冲突 > 0 时禁用 Continue，点击 Abort 弹确认框
      const revertBanner = host.findByTestId(root, 'revert-in-progress-banner');
      expect(revertBanner).not.toBeNull();
      expect(
        host.findByTestId(root, 'revert-banner-continue-btn')!.disabled,
      ).toBe(true);

      host.dispatchEvent(host.findByTestId(root, 'revert-banner-abort-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'revert-abort-dialog')).not.toBeNull();
      expect(abortReqs).toHaveLength(0);
      host.dispatchEvent(host.findByTestId(root, 'revert-abort-confirm-btn')!, 'click');
      await flushAsyncTicks(12);

      expect(abortReqs).toHaveLength(1);
      expect(host.findByTestId(root, 'revert-in-progress-banner')).toBeNull();

      // 4. 返回 History 右键打开 ResetDialog，切 Hard 校验高危确认并发送纯净 7 字段请求
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(12);
      host.dispatchEvent(host.findByTestId(root, 'commit-list-row')!, 'contextmenu', {
        clientX: 200,
        clientY: 180,
      });
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'history-menu-action-reset_to_commit')!, 'click');
      await flushAsyncTicks(6);

      host.dispatchEvent(host.findByTestId(root, 'reset-mode-hard')!, 'change');
      await flushAsyncTicks(4);
      expect(host.findByTestId(root, 'reset-confirm-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'reset-hard-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      expect(host.findByTestId(root, 'reset-confirm-btn')!.disabled).toBe(false);
      host.dispatchEvent(host.findByTestId(root, 'reset-dialog')!, 'submit');
      await flushAsyncTicks(12);

      expect(resetRawReqs).toHaveLength(1);
      expect(resetRawReqs[0]?.mode).toBe('Hard');
      expect('confirmHardReset' in resetRawReqs[0]).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('12C.3 真实 App.svelte：工具栏 Force-Push with Lease 弹窗、stale-lease 拒绝、在途取消触发恢复锁与顶部刷新恢复解锁', async () => {
    const repoId = 'repo-w3b-fp';
    const repoPath = `/tmp/${repoId}`;
    const oidLocal = makeOid(401);
    const oidRemote = makeOid(402);

    let currentSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 30,
      headOid: oidLocal,
    });
    const refs = makeRefs(repoId, oidLocal, oidRemote, 30);

    const fpReqs: ForcePushWithLeaseRequest[] = [];
    let fpMode: 'stale_lease' | 'cancelled_uncertain' = 'stale_lease';

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          if (readArgString(args, 'actionId') === 'ai.secret.status') {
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
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId,
            canonicalWorktreePath: repoPath,
            canonicalGitDirPath: `${repoPath}/.git`,
            snapshot: structuredClone(currentSnap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>({
            ...structuredClone(refs),
            stateVersion: currentSnap.stateVersion,
          });
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
          return asIpcResult<T>(structuredClone(currentSnap));
        }
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          const req = readRequestArg<ForcePushWithLeaseRequest>(args);
          fpReqs.push(req);
          if (fpMode === 'stale_lease') {
            const resp: SyncOperationResponse = {
              operationId: req.operationId,
              snapshot: structuredClone(currentSnap),
              refs: structuredClone(refs),
              hasConflicts: false,
              rejectedNonFastForward: true,
              diagnosticOutput: '! [rejected] main -> main (stale info)',
            };
            return asIpcResult<T>(resp);
          }
          const err: CommandError = {
            code: 'Cancelled',
            message: '在途取消，远端提交状态不确定',
            retryable: false,
            details: {
              remoteWritePossible: true,
              clientProcessState: 'exit_unconfirmed',
            },
          };
          throw err;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await openRepoThroughToolbar(host, root, repoPath);

      // 1. 展开工具栏 Push 下拉并打开安全强制推送弹窗
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(8);

      expect(host.findByTestId(root, 'force-push-lease-dialog')).not.toBeNull();
      expect(
        host.getTextContent(host.findByTestId(root, 'force-push-expected-remote-oid')!),
      ).toContain(oidRemote);

      // 填入无凭据 pushUrl 并勾选确认
      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/repo.git' },
        target: { value: 'https://github.com/org/repo.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(6);

      // 2. 首次提交命中 stale-lease 拒绝
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(12);
      expect(fpReqs).toHaveLength(1);
      expect(fpReqs[0]?.expectedRemoteOid).toBe(oidRemote);
      expect(host.findByTestId(root, 'force-push-stale-lease-banner')).not.toBeNull();

      // 3. 重新勾选并模拟在途取消不确定状态 -> 触发顶部恢复阻断横幅（Wave 2B 恢复锁）
      fpMode = 'cancelled_uncertain';
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(14);

      expect(host.findByTestId(root, 'force-push-uncertain-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();

      // 关闭弹窗后，顶部恢复锁依然生效，工具栏 Stash 写入口被锁定
      host.dispatchEvent(host.findByTestId(root, 'force-push-dismiss-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      // 4. 点击顶部「刷新恢复」执行合法手动刷新 -> 原子解除恢复锁，写入口恢复
      host.dispatchEvent(host.findByTestId(root, 'branch-recovery-refresh-btn')!, 'click');
      await flushAsyncTicks(16);
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

function createDeferredBarrier<T>() {
  let resolve!: (value: T | PromiseLike<T>) => void;
  let reject!: (reason?: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

describe('M1.2 Wave 3B Round 2 真实 App.svelte 端到端回归（可控 Promise 屏障，零固定盲等）', () => {
  it('W3B-R1-P0-01 & P1-09 真实 App.svelte：Hard Reset 确认后同仓切分支/升版立即撤销确认零 IPC，恢复锁建立后弹窗按钮同步禁用', async () => {
    const repoId = 'repo-w3b-r2-reset';
    const repoPath = `/tmp/${repoId}`;
    const oidHeadA = makeOid(501);
    const oidHeadB = makeOid(502);
    const oidTarget = makeOid(503);

    const currentSnapA = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 40,
      indexVersion: 10,
      headBranch: 'branch-a',
      headOid: oidHeadA,
    });
    const refs = makeRefs(repoId, oidHeadA, oidHeadA, 40, 'branch-a');
    const targetCommit: CommitSummaryEntry = {
      oid: oidTarget,
      shortOid: oidTarget.slice(0, 7),
      subject: 'fix: 目标回滚提交',
      authorName: 'Alice',
      authorEmail: 'alice@example.com',
      authorTimestampSec: 1_710_000_000,
      committerTimestampSec: 1_710_000_000,
      parentOids: [makeOid(500)],
      refBadges: [],
      isHead: false,
      isMerge: false,
      isRoot: false,
    };

    const sentResetReqs: ResetCommitRequest[] = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId: currentSnapA.repoId,
              snapshot: structuredClone(currentSnapA),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(refs));
        }
        if (command === IPC_COMMANDS.REPO_LIST_HISTORY) {
          const req = readRequestArg<CommitHistoryRequest>(args);
          return asIpcResult<T>({
            repoId,
            refName: req.refName,
            requestId: req.requestId,
            stateVersion: repoStore.stateVersion,
            entries: [targetCommit],
            nextCursor: null,
            hasMore: false,
          } satisfies CommitHistoryPage);
        }
        if (command === IPC_COMMANDS.REPO_GET_COMMIT_DETAIL) {
          return asIpcResult<T>({
            repoId,
            stateVersion: repoStore.stateVersion,
            oid: oidTarget,
            shortOid: oidTarget.slice(0, 7),
            subject: targetCommit.subject,
            body: '',
            authorName: 'Alice',
            authorEmail: 'alice@example.com',
            authorTimestampSec: 1_710_000_000,
            committerName: 'Alice',
            committerEmail: 'alice@example.com',
            committerTimestampSec: 1_710_000_000,
            parentOids: targetCommit.parentOids,
            refBadges: [],
            files: [],
            diffTargetParentOid: targetCommit.parentOids[0] ?? null,
          });
        }
        if (command === IPC_COMMANDS.REPO_RESET_COMMIT) {
          const req = readRequestArg<ResetCommitRequest>(args);
          sentResetReqs.push(req);
          // 模拟 Reset 返回 writeOutcomeUncertain 触发恢复锁，弹窗保持打开
          const uncertainErr: CommandError = {
            code: 'GitCliFailed',
            message: 'Reset 进程退出状态未确认',
            retryable: true,
            details: { writeOutcomeUncertain: true },
          };
          throw uncertainErr;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);

      // 1. 切入 History -> 右键打开 ResetDialog -> 切至 Hard 并勾选高危确认
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(14);
      host.dispatchEvent(host.findByTestId(root, 'commit-list-row')!, 'contextmenu', {
        clientX: 160,
        clientY: 160,
      });
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'history-menu-action-reset_to_commit')!,
        'click',
      );
      await flushAsyncTicks(6);

      host.dispatchEvent(host.findByTestId(root, 'reset-mode-hard')!, 'change');
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'reset-hard-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      expect(host.findByTestId(root, 'reset-confirm-btn')!.disabled).toBe(false);

      // 2. 同仓选择代次不变，注入外部切分支至 branch-b + 新 HEAD + 递增双版本快照
      const driftedSnapB = makeSnapshot({
        repoId,
        worktreePath: repoPath,
        gitDirPath: `${repoPath}/.git`,
        stateVersion: 41,
        indexVersion: 11,
        headBranch: 'branch-b',
        headOid: oidHeadB,
      });
      expect(
        repoStore.applySnapshot(driftedSnapB, {
          generation: repoStore.selectionGeneration,
        }),
      ).toBe(true);
      await flushAsyncTicks(8);

      // P0-01：Hard 确认必须立即被撤销、提示需重新确认、按钮禁用且强行提交零 IPC
      expect(host.findByTestId(root, 'reset-confirm-btn')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'reset-hard-stale-notice')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'reset-dialog')!, 'submit');
      await flushAsyncTicks(8);
      expect(sentResetReqs).toHaveLength(0);

      // 3. 重新勾选基于最新 branch-b 的确认后提交 -> 后端返回 writeOutcomeUncertain 建立恢复锁
      host.dispatchEvent(host.findByTestId(root, 'reset-hard-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'reset-dialog')!, 'submit');
      await flushAsyncTicks(12);
      expect(sentResetReqs).toHaveLength(1);
      expect(sentResetReqs[0]?.expectedHeadOid).toBe(oidHeadB);

      // P1-09：恢复横幅出现且仍打开的 ResetDialog 同步进入禁用态、展示恢复锁警示、不可再次提交
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'reset-recovery-blocked')).not.toBeNull();
      expect(host.findByTestId(root, 'reset-confirm-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'reset-dialog')!, 'submit');
      await flushAsyncTicks(8);
      expect(sentResetReqs).toHaveLength(1);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W3B-R1-P1-01 & P1-10 真实 App.svelte：Stash 切至 B 延迟/失败绝不误 Pop A，且 Drop 确认框打开期间切视图卸载自动释放写锁', async () => {
    const repoId = 'repo-w3b-r2-stash';
    const repoPath = `/tmp/${repoId}`;
    const oidHead = makeOid(601);
    const oidA = makeOid(602);
    const oidB = makeOid(603);
    const snap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 50,
      headOid: oidHead,
    });
    const refs = makeRefs(repoId, oidHead, oidHead, 50);
    const entryA: StashEntry = {
      stashOid: oidA,
      index: 0,
      refName: 'stash@{0}',
      branchName: 'main',
      message: '第一条 A',
      timestampMs: 1_710_000_000_000,
      baseCommitOid: oidHead,
      hasUntracked: false,
      hasIndexChanges: false,
      fileCount: 1,
    };
    const entryB: StashEntry = {
      stashOid: oidB,
      index: 1,
      refName: 'stash@{1}',
      branchName: 'main',
      message: '第二条 B',
      timestampMs: 1_710_000_001_000,
      baseCommitOid: oidHead,
      hasUntracked: false,
      hasIndexChanges: false,
      fileCount: 1,
    };

    const detailBBarrier = createDeferredBarrier<StashDetailResponse>();
    const popReqs: StashPopRequest[] = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId: snap.repoId,
              snapshot: structuredClone(snap),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(refs));
        }
        if (command === IPC_COMMANDS.REPO_LIST_STASHES) {
          return asIpcResult<T>({
            repoId,
            stateVersion: snap.stateVersion,
            stashes: [entryA, entryB],
          } satisfies StashListResponse);
        }
        if (command === IPC_COMMANDS.REPO_GET_STASH_DETAIL) {
          const req = readRequestArg<StashDetailRequest>(args);
          if (req.expectedStashOid === oidB) {
            return asIpcResult<T>(await detailBBarrier.promise);
          }
          return asIpcResult<T>({
            repoId,
            stateVersion: snap.stateVersion,
            entry: entryA,
            files: [],
            preview: null,
          } satisfies StashDetailResponse);
        }
        if (command === IPC_COMMANDS.REPO_STASH_POP) {
          popReqs.push(readRequestArg<StashPopRequest>(args));
          throw new Error('不应触发误 Pop A');
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);

      // 1. 切入 Stashes，默认选中并加载完 A 详情
      host.dispatchEvent(host.findByTestId(root, 'sidebar-item-stashes')!, 'click');
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'stash-pop-btn')!.disabled).toBe(false);

      // 2. 点击选中 B（B 详情由可控屏障挂起）：Pop 立即禁用，强行点击零 IPC（绝不误 Pop A）
      const rows = host.findAllByTestId(root, 'stash-list-row');
      expect(rows).toHaveLength(2);
      host.dispatchEvent(rows[1]!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'stash-pop-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'stash-pop-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(popReqs).toHaveLength(0);

      // 3. B 详情加载失败：Pop 依然禁用且零 IPC
      detailBBarrier.reject({
        code: 'IoError',
        message: '读取 B 失败',
        retryable: true,
        details: null,
      });
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'stash-detail-error')).not.toBeNull();
      expect(host.findByTestId(root, 'stash-pop-btn')!.disabled).toBe(true);
      host.dispatchEvent(host.findByTestId(root, 'stash-pop-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(popReqs).toHaveLength(0);

      // 4. 切回 A 并打开 Drop 确认框 -> 切至 Working Copy 卸载 StashWorkspacePane -> 全局写入口立即恢复可用
      host.dispatchEvent(rows[0]!, 'click');
      await flushAsyncTicks(12);
      expect(host.findByTestId(root, 'stash-drop-btn')!.disabled).toBe(false);
      host.dispatchEvent(host.findByTestId(root, 'stash-drop-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'stash-drop-dialog')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      // 模拟切换视图离开 Stashes（卸载 StashWorkspacePane）
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-working-copy')!, 'click');
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'stash-drop-dialog')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W3B-R1-P1-05 真实 App.svelte：强推不确定态引用树挂起/失败不提前解锁，且恢复期 Fetch 核验可用并双阶段原子解锁', async () => {
    const repoId = 'repo-w3b-r2-fp-lock';
    const repoPath = `/tmp/${repoId}`;
    const oidLocal = makeOid(701);
    const oidRemote = makeOid(702);

    let currentSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 60,
      headOid: oidLocal,
    });
    const baseRefs = makeRefs(repoId, oidLocal, oidRemote, 60);

    let refsCallCount = 0;
    const refsBarrier = createDeferredBarrier<RefTreeSnapshot>();
    const fetchReqs: FetchRequest[] = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId: currentSnap.repoId,
              snapshot: structuredClone(currentSnap),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          refsCallCount += 1;
          if (refsCallCount === 1) {
            return asIpcResult<T>(structuredClone(baseRefs));
          }
          return asIpcResult<T>(await refsBarrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
          return asIpcResult<T>(structuredClone(currentSnap));
        }
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          const err: CommandError = {
            code: 'GitCliFailed',
            message: '远端写入部分完成，无法确认最终状态',
            retryable: false,
            details: {
              reason: 'partial_force_push_outcome',
              partialWrite: true,
              autoRetryAllowed: false,
            },
          };
          throw err;
        }
        if (command === IPC_COMMANDS.REPO_FETCH) {
          const req = readRequestArg<FetchRequest>(args);
          fetchReqs.push(req);
          currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
          const latestRefs = makeRefs(
            repoId,
            oidLocal,
            oidLocal,
            currentSnap.stateVersion,
          );
          const resp: SyncOperationResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(currentSnap),
            refs: latestRefs,
            hasConflicts: false,
            rejectedNonFastForward: false,
            diagnosticOutput: '',
          };
          return asIpcResult<T>(resp);
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);

      // 1. 发起安全强推 -> 命中 partial_force_push_outcome -> 立即建立双阶段恢复锁
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(6);

      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/repo.git' },
        target: { value: 'https://github.com/org/repo.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(14);

      expect(host.findByTestId(root, 'force-push-uncertain-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();

      // 关闭弹窗后核查恢复期权限：Stash 禁用、Pull/Push 禁用，但 Fetch 核验入口与工具栏 Fetch 可用
      host.dispatchEvent(host.findByTestId(root, 'force-push-dismiss-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);
      expect(host.findByTestId(root, 'recovery-fetch-verify-btn')).not.toBeNull();
      expect(host.findByTestId(root, 'recovery-fetch-verify-btn')!.disabled).toBe(false);
      expect(host.findByTestId(root, 'sync-fetch-btn')!.disabled).toBe(false);

      // 2. 点击「刷新恢复」：REPO_GET_SNAPSHOT 已返回，但 REPO_LIST_REFS 仍在等待中 -> 恢复锁绝不提前解除！
      host.dispatchEvent(host.findByTestId(root, 'branch-recovery-refresh-btn')!, 'click');
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      // 3. 让 REPO_LIST_REFS 失败 -> 恢复锁仍保持不解除！
      refsBarrier.reject({
        code: 'IoError',
        message: '读取引用树失败',
        retryable: true,
        details: null,
      });
      await flushAsyncTicks(12);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      // 4. 点击恢复横幅「Fetch 核对远端」-> 发起针对 origin 的 REPO_FETCH -> 事务双确认原子解锁！
      host.dispatchEvent(host.findByTestId(root, 'recovery-fetch-verify-btn')!, 'click');
      await flushAsyncTicks(16);
      expect(fetchReqs).toHaveLength(1);
      expect(fetchReqs[0]?.remoteName).toBe('origin');
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W3B-R1-P1-10 & P1-11 真实 App.svelte：冲突清零后打开 Abort 确认框，背景 Continue 禁用、背景施加 inert 且弹窗准确展示暂存区损失统计', async () => {
    const repoId = 'repo-w3b-r2-abort-modal';
    const repoPath = `/tmp/${repoId}`;
    const oidHead = makeOid(801);
    const revertingSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 70,
      headOid: oidHead,
      operationKind: 'Reverting',
      conflictCount: 0,
      conflictedPaths: [],
      files: [
        {
          repoPath: 'src/extra-staged-1.ts',
          displayPath: 'src/extra-staged-1.ts',
          indexStatus: 'Modified',
          worktreeStatus: 'Unmodified',
          isConflicted: false,
          oldPath: null,
        },
        {
          repoPath: 'src/extra-staged-2.ts',
          displayPath: 'src/extra-staged-2.ts',
          indexStatus: 'Added',
          worktreeStatus: 'Unmodified',
          isConflicted: false,
          oldPath: null,
        },
      ],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: false,
        canStage: false,
        canUnstage: true,
        canContinueOperation: true,
        canSkipOperation: false,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    const refs = makeRefs(repoId, oidHead, oidHead, 70);
    let continueCalls = 0;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId: revertingSnap.repoId,
              snapshot: structuredClone(revertingSnap),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(refs));
        }
        if (command === IPC_COMMANDS.REPO_REVERT_CONTINUE) {
          continueCalls += 1;
          throw new Error('Abort 确认框打开期间绝不可调用 REPO_REVERT_CONTINUE');
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);

      // 冲突为 0 时 Continue 最初可用
      const continueBtnBefore = host.findByTestId(root, 'revert-banner-continue-btn')!;
      expect(continueBtnBefore.disabled).toBe(false);

      // 点击 Abort 打开确认框 -> 背景 Continue 立即禁用、背景区带 inert、弹窗准确提示 2 个额外已暂存文件风险
      host.dispatchEvent(host.findByTestId(root, 'revert-banner-abort-btn')!, 'click');
      await flushAsyncTicks(6);

      const abortDialog = host.findByTestId(root, 'revert-abort-dialog')!;
      expect(abortDialog).not.toBeNull();
      const abortText = host.getTextContent(abortDialog);
      expect(abortText).toContain('整个暂存区');
      expect(abortText).toContain('2 个额外已暂存变更文件');

      expect(host.findByTestId(root, 'revert-banner-continue-btn')!.disabled).toBe(true);
      expect(
        host.findByTestId(root, 'workspace-columns')!.getAttribute('aria-hidden'),
      ).toBe('true');

      // 强行点击背景 Continue 按钮 -> 零 REPO_REVERT_CONTINUE IPC
      host.dispatchEvent(host.findByTestId(root, 'revert-banner-continue-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(continueCalls).toBe(0);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W3B-R1-P1-08 真实 App.svelte：A 仓发起安全强推后切仓到 B 仓并打开新强推弹窗，A 仓迟到成功回包绝不关闭 B 仓弹窗', async () => {
    const repoA = 'repo-w3b-r2-a';
    const repoB = 'repo-w3b-r2-b';
    const oidA = makeOid(901);
    const oidRemoteA = makeOid(902);
    const oidB = makeOid(903);
    const oidRemoteB = makeOid(904);

    const snapA = makeSnapshot({
      repoId: repoA,
      worktreePath: `/tmp/${repoA}`,
      gitDirPath: `/tmp/${repoA}/.git`,
      stateVersion: 80,
      headOid: oidA,
    });
    const snapB = makeSnapshot({
      repoId: repoB,
      worktreePath: `/tmp/${repoB}`,
      gitDirPath: `/tmp/${repoB}/.git`,
      stateVersion: 80,
      headOid: oidB,
    });
    const refsA = makeRefs(repoA, oidA, oidRemoteA, 80);
    const refsB = makeRefs(repoB, oidB, oidRemoteB, 80);

    const fpABarrier = createDeferredBarrier<SyncOperationResponse>();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId: snapA.repoId,
              snapshot: structuredClone(snapA),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<ListRefsRequest>(args);
          return asIpcResult<T>(
            structuredClone(req.repoId === repoB ? refsB : refsA),
          );
        }
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          return asIpcResult<T>(await fpABarrier.promise);
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);

      // 1. A 仓打开强推弹窗并提交（挂起于 fpABarrier）
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(6);

      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/repo-a.git' },
        target: { value: 'https://github.com/org/repo-a.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(8);

      // 2. 切换至 B 仓并打开 B 仓的安全强推弹窗
      const genB = repoStore.selectRepo(repoB);
      expect(repoStore.applySnapshot(snapB, { generation: genB })).toBe(true);
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'force-push-lease-dialog')).toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'force-push-lease-dialog')).not.toBeNull();

      // 3. 放行 A 仓迟到的成功回包 -> B 仓强推弹窗绝不被关闭，且 B 仓 HEAD 保持不变
      fpABarrier.resolve({
        operationId: 'op-fp-a-stale',
        snapshot: { ...snapA, stateVersion: 81 },
        refs: { ...refsA, stateVersion: 81 },
        hasConflicts: false,
        rejectedNonFastForward: false,
        diagnosticOutput: '',
      });
      await flushAsyncTicks(14);

      expect(host.findByTestId(root, 'force-push-lease-dialog')).not.toBeNull();
      expect(repoStore.activeRepoId).toBe(repoB);
      expect(repoStore.snapshot?.headOid).toBe(oidB);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

/** 显式核查活动弹窗及其内部控件的完整 DOM 祖先链绝不包含 inert 或 aria-hidden="true"（W3B-R2-P1-01） */
function expectNoInertOrAriaHiddenAncestor(
  node: TestElementNode,
  stopAt: TestElementNode,
): void {
  let cursor: TestElementNode | null = node;
  while (cursor !== null) {
    const label = cursor.getAttribute('data-testid') ?? cursor.tag;
    expect(
      cursor.getAttribute('inert'),
      `活动弹窗祖先节点 "${label}" 绝不得包含 inert 属性`,
    ).toBeNull();
    expect(
      cursor.getAttribute('aria-hidden'),
      `活动弹窗祖先节点 "${label}" 绝不得包含 aria-hidden="true"`,
    ).not.toBe('true');
    if (cursor === stopAt) {
      break;
    }
    cursor =
      cursor.parent !== null && cursor.parent.kind === 'element'
        ? cursor.parent
        : null;
  }
}

describe('M1.2 Wave 3B Round 3 最终收口真实 App.svelte 端到端回归（全部 7 项 P1，零固定盲等）', () => {
  it('W3B-R1-P1-05 (路径 A) 真实 App.svelte：强推 fork 不确定态后工具栏 Fetch 必须核验 fork 而非上游 origin；弹窗改远端后核验按钮仍以原强推远端为准', async () => {
    const repoId = 'repo-w3b-r3-p105-remote';
    const repoPath = `/tmp/${repoId}`;
    const oidLocal = makeOid(1001);
    const oidOrigin = makeOid(1002);
    const oidFork = makeOid(1003);

    let currentSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 60,
      headOid: oidLocal,
    });
    const buildDualRemoteRefs = (stateVersion: number): RefTreeSnapshot => ({
      repoId,
      stateVersion,
      headRef: 'refs/heads/main',
      headOid: oidLocal,
      dirty: false,
      lastFetchTimestampMs: 1_710_000_000_000,
      localBranches: [
        {
          fullName: 'refs/heads/main',
          shortName: 'main',
          kind: 'LocalBranch',
          targetOid: oidLocal,
          isHead: true,
          upstreamFullName: 'refs/remotes/origin/main',
          aheadBehind: { ahead: 1, behind: 0, diverged: false },
          remoteName: 'origin',
        },
      ],
      remoteBranches: [
        {
          fullName: 'refs/remotes/origin/main',
          shortName: 'origin/main',
          kind: 'RemoteBranch',
          targetOid: oidOrigin,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'origin',
          trackableBranchName: 'main',
        },
        {
          fullName: 'refs/remotes/fork/main',
          shortName: 'fork/main',
          kind: 'RemoteBranch',
          targetOid: oidFork,
          isHead: false,
          upstreamFullName: null,
          aheadBehind: null,
          remoteName: 'fork',
          trackableBranchName: 'main',
        },
      ],
      tags: [],
    });

    const fetchReqs: FetchRequest[] = [];
    const fpReqs: ForcePushWithLeaseRequest[] = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId: currentSnap.repoId,
              snapshot: structuredClone(currentSnap),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(buildDualRemoteRefs(currentSnap.stateVersion));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
          return asIpcResult<T>(structuredClone(currentSnap));
        }
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          const req = readRequestArg<ForcePushWithLeaseRequest>(args);
          fpReqs.push(req);
          const err: CommandError = {
            code: 'GitCliFailed',
            message: '远端写入部分完成，状态不确定',
            retryable: false,
            details: {
              reason: 'partial_force_push_outcome',
              partialWrite: true,
              autoRetryAllowed: false,
            },
          };
          throw err;
        }
        if (command === IPC_COMMANDS.REPO_FETCH) {
          const req = readRequestArg<FetchRequest>(args);
          fetchReqs.push(req);
          currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
          const resp: SyncOperationResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(currentSnap),
            refs: buildDualRemoteRefs(currentSnap.stateVersion),
            hasConflicts: false,
            rejectedNonFastForward: false,
            diagnosticOutput: '',
          };
          return asIpcResult<T>(resp);
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);

      // 场景 A-1：上游是 origin/main，用户显式选择 fork/main 强推并进入不确定态
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(6);

      host.dispatchEvent(host.findByTestId(root, 'force-push-candidate-select')!, 'change', {
        currentTarget: { value: 'fork:main' },
        target: { value: 'fork:main' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/fork.git' },
        target: { value: 'https://github.com/org/fork.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(14);

      expect(fpReqs[0]?.remoteName).toBe('fork');
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();

      // 关闭弹窗后点击工具栏 Fetch 按钮 -> 实际请求必须是原强推目标 fork（绝非上游 origin），完成后原子解锁
      host.dispatchEvent(host.findByTestId(root, 'force-push-dismiss-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(16);
      expect(fetchReqs).toHaveLength(1);
      expect(fetchReqs[0]?.remoteName).toBe('fork');
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(false);

      // 场景 A-2：强推 origin 进入不确定态后，在弹窗内把远端名改为 fork 再点击核验按钮 -> 仍必须核验原强推目标 origin
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(6);

      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/origin.git' },
        target: { value: 'https://github.com/org/origin.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(14);
      expect(fpReqs[1]?.remoteName).toBe('origin');
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();

      // 在弹窗输入框中篡改远端名为 fork 后点击核验按钮
      host.dispatchEvent(host.findByTestId(root, 'force-push-remote-input')!, 'input', {
        currentTarget: { value: 'fork' },
        target: { value: 'fork' },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(
        host.findByTestId(root, 'force-push-verify-remote-fetch-btn')!,
        'click',
      );
      await flushAsyncTicks(16);

      expect(fetchReqs).toHaveLength(2);
      expect(fetchReqs[1]?.remoteName).toBe('origin');
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W3B-R1-P1-05 (路径 B) 真实 App.svelte：工具栏手动 Refresh 推进版本时仅发起单次引用树加载，屏障放行后稳定原子解锁', async () => {
    const repoId = 'repo-w3b-r3-p105-refresh';
    const repoPath = `/tmp/${repoId}`;
    const oidLocal = makeOid(1011);
    const oidRemote = makeOid(1012);

    let currentSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 60,
      headOid: oidLocal,
    });
    let refsCallCount = 0;
    const manualRefsBarrier = createDeferredBarrier<RefTreeSnapshot>();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId: currentSnap.repoId,
              snapshot: structuredClone(currentSnap),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          refsCallCount += 1;
          if (refsCallCount === 1) {
            return asIpcResult<T>(makeRefs(repoId, oidLocal, oidRemote, 60));
          }
          return asIpcResult<T>(await manualRefsBarrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
          return asIpcResult<T>(structuredClone(currentSnap));
        }
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          const err: CommandError = {
            code: 'GitCliFailed',
            message: '强推部分写入，需手动刷新恢复',
            retryable: false,
            details: {
              reason: 'partial_force_push_outcome',
              partialWrite: true,
              autoRetryAllowed: false,
            },
          };
          throw err;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);
      expect(refsCallCount).toBe(1);

      // 1. 强推进入不确定态 -> 自动补扫推进至 v61，恢复锁保持
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/repo.git' },
        target: { value: 'https://github.com/org/repo.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(14);
      expect(currentSnap.stateVersion).toBe(61);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'force-push-dismiss-btn')!, 'click');
      await flushAsyncTicks(6);

      // 2. 点击工具栏 Refresh -> 快照推进至 v62，且仅发起 1 次引用树加载（总计 2 次，绝无重复加载引发 superseded）
      host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-refresh')!, 'click');
      await flushAsyncTicks(12);
      expect(currentSnap.stateVersion).toBe(62);
      expect(refsCallCount).toBe(2);
      // 引用树仍在挂起中 -> 恢复锁绝不提前解除
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      // 3. 放行 v62 引用树 -> 原子解锁恢复锁，Stash 按钮重新启用
      manualRefsBarrier.resolve(makeRefs(repoId, oidLocal, oidLocal, 62));
      await flushAsyncTicks(14);
      expect(refsCallCount).toBe(2);
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W3B-R1-P1-08 真实 App.svelte：仓库 A v50 发起 Pop 挂起、关仓重开接纳干净 v51 后，旧 Pop 返回带冲突 v52 绝不点亮工具栏 Activity 冲突徽标', async () => {
    const repoId = 'repo-w3b-r3-p108-reopen';
    const repoPath = `/tmp/${repoId}`;
    const oidHead = makeOid(1021);
    const oidStash = makeOid(1022);

    const snapV50 = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 50,
      headOid: oidHead,
      conflictCount: 0,
      conflictedPaths: [],
    });
    const cleanV51 = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 51,
      headOid: oidHead,
      conflictCount: 0,
      conflictedPaths: [],
    });
    const stashEntry: StashEntry = {
      stashOid: oidStash,
      index: 0,
      refName: 'stash@{0}',
      branchName: 'main',
      message: '待弹出旧 Stash',
      timestampMs: 1_710_000_000_000,
      baseCommitOid: oidHead,
      hasUntracked: false,
      hasIndexChanges: false,
      fileCount: 1,
    };
    const popBarrier = createDeferredBarrier<StashMutationResponse>();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId,
              snapshot: structuredClone(snapV50),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(
            makeRefs(repoId, oidHead, oidHead, repoStore.stateVersion || 50),
          );
        }
        if (command === IPC_COMMANDS.REPO_LIST_STASHES) {
          const resp: StashListResponse = {
            repoId,
            stateVersion: repoStore.stateVersion || 50,
            stashes: [stashEntry],
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_GET_STASH_DETAIL) {
          const resp: StashDetailResponse = {
            repoId,
            stateVersion: repoStore.stateVersion || 50,
            entry: stashEntry,
            files: [
              {
                repoPath: 'src/index.ts',
                displayPath: 'src/index.ts',
                status: 'Modified',
                oldPath: null,
                source: 'Worktree',
                isUntracked: false,
                isIndexOnly: false,
                additions: 1,
                deletions: 0,
              },
            ],
            preview: null,
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_STASH_POP) {
          return asIpcResult<T>(await popBarrier.promise);
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);

      // 1. 切入 Stashes 并对 v50 发起 Pop（挂起在 popBarrier）
      host.dispatchEvent(host.findByTestId(root, 'sidebar-item-stashes')!, 'click');
      await flushAsyncTicks(14);
      host.dispatchEvent(host.findByTestId(root, 'stash-pop-btn')!, 'click');
      await flushAsyncTicks(8);

      // 2. 关仓并重开同一仓库获得新 selectionGeneration，接纳干净 v51
      repoStore.selectRepo(null);
      await flushAsyncTicks(6);
      const gen2 = repoStore.selectRepo(repoId);
      expect(repoStore.applySnapshot(cleanV51, { generation: gen2 })).toBe(true);
      await flushAsyncTicks(12);
      expect(host.findByTestId(root, 'toolbar-activity-conflict-badge')).toBeNull();

      // 3. 放行旧 Pop 返回带冲突 v52 -> 新会话状态与 Activity 冲突徽标均绝不受污染
      popBarrier.resolve({
        operationId: 'op-old-pop-v52',
        targetStashOid: oidStash,
        snapshot: makeSnapshot({
          repoId,
          worktreePath: repoPath,
          gitDirPath: `${repoPath}/.git`,
          stateVersion: 52,
          headOid: oidHead,
          conflictCount: 1,
          conflictedPaths: ['src/index.ts'],
        }),
        hasConflicts: true,
        stashPreserved: true,
        stashDropped: false,
        dropStatus: 'Preserved',
        preservationUncertain: false,
        dropError: null,
        diagnosticOutput: null,
      });
      await flushAsyncTicks(14);

      expect(repoStore.stateVersion).toBe(51);
      expect(repoStore.snapshot?.conflictCount).toBe(0);
      expect(host.findByTestId(root, 'toolbar-activity-conflict-badge')).toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W3B-R2-P1-01 真实 App.svelte：Stash Drop、New Branch、文件丢弃、Hunk 丢弃与 ShellOverlays 弹窗的完整 DOM 祖先链绝不含 inert 或 aria-hidden="true"，且背景兄弟区正确隔离', async () => {
    const repoId = 'repo-w3b-r3-inert-audit';
    const repoPath = `/tmp/${repoId}`;
    const oidHead = makeOid(1031);
    const oidStash = makeOid(1032);

    const snap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 20,
      indexVersion: 4,
      headOid: oidHead,
      files: [
        {
          repoPath: 'src/demo.ts',
          displayPath: 'src/demo.ts',
          indexStatus: 'Unmodified',
          worktreeStatus: 'Modified',
          isConflicted: false,
          oldPath: null,
        },
      ],
    });
    const refs = makeRefs(repoId, oidHead, oidHead, 20);
    const stashEntry: StashEntry = {
      stashOid: oidStash,
      index: 0,
      refName: 'stash@{0}',
      branchName: 'main',
      message: '检验 inert 弹窗隔离',
      timestampMs: 1_710_000_000_000,
      baseCommitOid: oidHead,
      hasUntracked: false,
      hasIndexChanges: false,
      fileCount: 1,
    };

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId,
              snapshot: structuredClone(snap),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(refs));
        }
        if (command === IPC_COMMANDS.REPO_GET_DIFF) {
          const req = readRequestArg<{
            requestId: string;
            repoPath: string;
            basis: 'Unstaged' | 'Staged';
            ignoreWhitespace: boolean;
          }>(args);
          const diffResp: DiffResponse = {
            requestId: req.requestId,
            repoId,
            repoPath: req.repoPath,
            displayPath: req.repoPath,
            oldPath: null,
            newPath: null,
            oldMode: '100644',
            newMode: '100644',
            basis: req.basis,
            ignoreWhitespace: req.ignoreWhitespace,
            stateVersion: snap.stateVersion,
            indexVersion: snap.indexVersion,
            kind: 'Text',
            commitOid: null,
            parentOid: null,
            hunkCount: 1,
            summaryOnly: false,
            truncatedReasons: [],
            totalLines: 3,
            totalBytes: 60,
            maxLineChars: 24,
            chunkIndex: 0,
            totalChunks: 1,
            offsetLines: 0,
            offsetBytes: 0,
            lines: [
              {
                kind: 'Context',
                oldLineNumber: 1,
                newLineNumber: 1,
                content: 'export const x = 1;',
                hunkId: 'hunk-0',
              },
              {
                kind: 'Deletion',
                oldLineNumber: 2,
                newLineNumber: null,
                content: 'export const y = 1;',
                hunkId: 'hunk-0',
              },
              {
                kind: 'Addition',
                oldLineNumber: null,
                newLineNumber: 2,
                content: 'export const y = 2;',
                hunkId: 'hunk-0',
              },
            ],
            chunks: [
              {
                hunkIndex: 0,
                hunkId: 'hunk-0',
                chunkIndex: 0,
                totalChunks: 1,
                offsetLines: 0,
                offsetBytes: 0,
                lineCount: 3,
                byteSize: 60,
              },
            ],
            contentText: null,
            imageDiff: null,
            sourceFingerprint: 'sha256:fp-demo-1',
          };
          return asIpcResult<T>(diffResp);
        }
        if (command === IPC_COMMANDS.REPO_PREPARE_DISCARD_FILES) {
          const resp: PrepareDiscardFilesResponse = {
            repoId,
            stateVersion: snap.stateVersion,
            indexVersion: snap.indexVersion,
            expectedTargets: [
              {
                repoPath: 'src/demo.ts',
                kind: 'RegularFile',
                contentSha256: makeOid(1033),
                byteLen: 42,
                preparationToken: 'prep-token-demo-1',
              },
            ],
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_LIST_STASHES) {
          const resp: StashListResponse = {
            repoId,
            stateVersion: snap.stateVersion,
            stashes: [stashEntry],
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_GET_STASH_DETAIL) {
          const resp: StashDetailResponse = {
            repoId,
            stateVersion: snap.stateVersion,
            entry: stashEntry,
            files: [
              {
                repoPath: 'src/demo.ts',
                displayPath: 'src/demo.ts',
                status: 'Modified',
                oldPath: null,
                source: 'Worktree',
                isUntracked: false,
                isIndexOnly: false,
                additions: 1,
                deletions: 0,
              },
            ],
            preview: null,
          };
          return asIpcResult<T>(resp);
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(18);

      // 无弹窗打开时，主区绝不能残留 inert 属性
      expect(host.findByTestId(root, 'toolbar-slot')!.getAttribute('inert')).toBeNull();
      expect(host.findByTestId(root, 'workspace-columns')!.getAttribute('inert')).toBeNull();

      // 1. 工作副本 FileDiscardDialog：完整祖先链零 inert / aria-hidden="true"，兄弟背景区全部隔离
      const fileRow = host.findByTestId(root, 'file-list-file-row')!;
      host.dispatchEvent(fileRow, 'contextmenu', {
        clientX: 120,
        clientY: 120,
        preventDefault() {},
      });
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'file-menu-action-discard')!, 'click');
      await flushAsyncTicks(10);

      const fileDiscardDialog = host.findByTestId(root, 'file-discard-dialog')!;
      expect(fileDiscardDialog).not.toBeNull();
      expectNoInertOrAriaHiddenAncestor(fileDiscardDialog, root);
      expectNoInertOrAriaHiddenAncestor(
        host.findByTestId(root, 'file-discard-confirm-btn')!,
        root,
      );
      expect(host.findByTestId(root, 'toolbar-slot')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'sidebar-slot')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'right-slot')!.getAttribute('inert')).not.toBeNull();
      expect(
        host.findByTestId(root, 'working-copy-file-list')!.getAttribute('inert'),
      ).not.toBeNull();
      expect(host.findByTestId(root, 'statusbar-slot')!.getAttribute('inert')).not.toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'file-discard-cancel-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'file-discard-dialog')).toBeNull();

      // 2. 工作副本 HunkDiscardDialog：完整祖先链零 inert / aria-hidden="true"，兄弟背景区全部隔离
      host.dispatchEvent(host.findByTestId(root, 'hunk-action-discard-0')!, 'click');
      await flushAsyncTicks(8);

      const hunkDiscardDialog = host.findByTestId(root, 'hunk-discard-dialog')!;
      expect(hunkDiscardDialog).not.toBeNull();
      expectNoInertOrAriaHiddenAncestor(hunkDiscardDialog, root);
      expectNoInertOrAriaHiddenAncestor(
        host.findByTestId(root, 'hunk-discard-confirm-btn')!,
        root,
      );
      expect(host.findByTestId(root, 'toolbar-slot')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'center-slot')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'diff-viewer-root')!.getAttribute('inert')).not.toBeNull();

      host.dispatchEvent(host.findByTestId(root, 'hunk-discard-cancel-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'hunk-discard-dialog')).toBeNull();

      // 3. 工具栏 New Branch (BranchCreateDialog)：完整祖先链零 inert / aria-hidden="true"，非弹窗兄弟区全部隔离
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-trigger')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-new-entry')!, 'click');
      await flushAsyncTicks(8);

      const branchDialog = host.findByTestId(root, 'new-branch-dialog')!;
      expect(branchDialog).not.toBeNull();
      expectNoInertOrAriaHiddenAncestor(branchDialog, root);
      expect(host.findByTestId(root, 'workspace-columns')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-branch-root')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-view-nav-slot')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'statusbar-slot')!.getAttribute('inert')).not.toBeNull();

      host.dispatchWindowEvent('keydown', {
        key: 'Escape',
        preventDefault() {},
        stopPropagation() {},
      });
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();

      // 4. Stashes 视图 StashDropConfirmDialog：完整祖先链零 inert / aria-hidden="true"，Tab/Shift+Tab 循环与点击取消均正常
      host.dispatchEvent(host.findByTestId(root, 'sidebar-item-stashes')!, 'click');
      await flushAsyncTicks(14);
      host.dispatchEvent(host.findByTestId(root, 'stash-drop-btn')!, 'click');
      await flushAsyncTicks(8);

      const stashDropDialog = host.findByTestId(root, 'stash-drop-dialog')!;
      expect(stashDropDialog).not.toBeNull();
      expectNoInertOrAriaHiddenAncestor(stashDropDialog, root);
      expectNoInertOrAriaHiddenAncestor(
        host.findByTestId(root, 'stash-drop-confirm-btn')!,
        root,
      );
      expect(host.findByTestId(root, 'toolbar-slot')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'sidebar-slot')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'center-slot')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'stash-details-root')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'statusbar-slot')!.getAttribute('inert')).not.toBeNull();

      // 验证 Tab 与 Shift+Tab 焦点循环约束在 StashDropConfirmDialog 内
      const closeBtn = host.findByTestId(root, 'stash-drop-close-btn')!;
      const confirmBtn = host.findByTestId(root, 'stash-drop-confirm-btn')!;
      host.setActiveElement(confirmBtn);
      host.dispatchWindowEvent('keydown', {
        key: 'Tab',
        shiftKey: false,
        preventDefault() {},
        stopPropagation() {},
      });
      expect(document.activeElement).toBe(closeBtn);
      host.dispatchWindowEvent('keydown', {
        key: 'Tab',
        shiftKey: true,
        preventDefault() {},
        stopPropagation() {},
      });
      expect(document.activeElement).toBe(confirmBtn);

      host.dispatchEvent(host.findByTestId(root, 'stash-drop-cancel-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'stash-drop-dialog')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-slot')!.getAttribute('inert')).toBeNull();
      expect(host.findByTestId(root, 'stash-details-root')!.getAttribute('inert')).toBeNull();

      // 5. ShellOverlays 弹窗（ForcePushLeaseDialog）：完整祖先链零 inert，全部背景槽位带 inert
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(8);

      const fpDialog = host.findByTestId(root, 'force-push-lease-dialog')!;
      expect(fpDialog).not.toBeNull();
      expectNoInertOrAriaHiddenAncestor(fpDialog, root);
      expect(host.findByTestId(root, 'toolbar-slot')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'workspace-columns')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'activity-slot')!.getAttribute('inert')).not.toBeNull();
      expect(host.findByTestId(root, 'statusbar-slot')!.getAttribute('inert')).not.toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W3B-R2-P1-02 真实 App.svelte：Wave 3B 高危模态打开期间原生菜单 remote.push / remote.pull / remote.fetch 均禁用且零普通同步 IPC，同时保留弹窗自身已授权强推', async () => {
    const repoId = 'repo-w3b-r3-menu-guard';
    const repoPath = `/tmp/${repoId}`;
    const oidLocal = makeOid(1041);
    const oidRemote = makeOid(1042);

    let currentSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 30,
      headOid: oidLocal,
    });
    const refs = makeRefs(repoId, oidLocal, oidRemote, 30);

    const syncedMenuPayloads: Array<{
      items: Array<{ id: string; enabled: boolean }>;
    }> = [];
    const pushReqs: PushRequest[] = [];
    const pullReqs: PullRequest[] = [];
    const fetchReqs: FetchRequest[] = [];
    const forcePushReqs: ForcePushWithLeaseRequest[] = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId,
              snapshot: structuredClone(currentSnap),
            });
          }
          if (actionId?.startsWith('menu.sync:')) {
            syncedMenuPayloads.push(
              JSON.parse(actionId.slice('menu.sync:'.length)) as {
                items: Array<{ id: string; enabled: boolean }>;
              },
            );
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(refs));
        }
        if (command === IPC_COMMANDS.REPO_PUSH) {
          pushReqs.push(readRequestArg<PushRequest>(args));
          throw new Error('高危模态期间绝不允许发起普通 repo_push');
        }
        if (command === IPC_COMMANDS.REPO_PULL) {
          pullReqs.push(readRequestArg<PullRequest>(args));
          throw new Error('高危模态期间绝不允许发起普通 repo_pull');
        }
        if (command === IPC_COMMANDS.REPO_FETCH) {
          fetchReqs.push(readRequestArg<FetchRequest>(args));
          throw new Error('高危模态期间绝不允许经原生菜单绕过发起 repo_fetch');
        }
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          const req = readRequestArg<ForcePushWithLeaseRequest>(args);
          forcePushReqs.push(req);
          currentSnap = { ...currentSnap, stateVersion: currentSnap.stateVersion + 1 };
          const resp: SyncOperationResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(currentSnap),
            refs: makeRefs(repoId, oidLocal, oidLocal, currentSnap.stateVersion),
            hasConflicts: false,
            rejectedNonFastForward: false,
            diagnosticOutput: '',
          };
          return asIpcResult<T>(resp);
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);

      // 1. 打开安全强推确认框 -> 原生菜单同步态必须立即禁用 remote.push / remote.pull / remote.fetch
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'force-push-lease-dialog')).not.toBeNull();

      const latestSync = syncedMenuPayloads[syncedMenuPayloads.length - 1];
      expect(latestSync).toBeDefined();
      expect(
        latestSync!.items.find((item) => item.id === 'remote.push')?.enabled,
      ).toBe(false);
      expect(
        latestSync!.items.find((item) => item.id === 'remote.pull')?.enabled,
      ).toBe(false);
      expect(
        latestSync!.items.find((item) => item.id === 'remote.fetch')?.enabled,
      ).toBe(false);

      // 2. 向真实原生菜单通道强行发送符合当前窗口、仓库与代次的 remote.push / remote.pull / remote.fetch 事件 -> 零普通同步 IPC
      const currentGen = repoStore.selectionGeneration;
      for (const actionId of ['remote.push', 'remote.pull', 'remote.fetch']) {
        emitLocalIpcEvent({
          eventName: TAURI_ACTION_EVENT_NAME,
          repoId,
          stateVersion: currentSnap.stateVersion,
          seq: 1,
          payload: {
            actionId,
            windowLabel: 'main',
            repoId,
            selectionEpoch: currentGen,
            repoGeneration: currentGen,
          },
        });
      }
      await flushAsyncTicks(12);
      expect(pushReqs).toHaveLength(0);
      expect(pullReqs).toHaveLength(0);
      expect(fetchReqs).toHaveLength(0);

      // 3. 安全强推弹窗自身已授权提交仍畅通无阻
      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/repo.git' },
        target: { value: 'https://github.com/org/repo.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(14);
      expect(forcePushReqs).toHaveLength(1);
      expect(host.findByTestId(root, 'force-push-lease-dialog')).toBeNull();

      // 4. 打开 Save Stash 弹窗期间同样禁用原生菜单普通同步并零 IPC
      host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-stash')!, 'click');
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'stash-save-dialog')).not.toBeNull();
      const stashSync = syncedMenuPayloads[syncedMenuPayloads.length - 1];
      expect(
        stashSync!.items.find((item) => item.id === 'remote.push')?.enabled,
      ).toBe(false);
      expect(
        stashSync!.items.find((item) => item.id === 'remote.pull')?.enabled,
      ).toBe(false);
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: currentSnap.stateVersion,
        seq: 2,
        payload: {
          actionId: 'remote.push',
          windowLabel: 'main',
          repoId,
          selectionEpoch: currentGen,
          repoGeneration: currentGen,
        },
      });
      await flushAsyncTicks(8);
      expect(pushReqs).toHaveLength(0);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W3B-R2-P1-03 真实 App.svelte：旧 Revert Abort 弹窗在离开 Reverting 或同仓被另一新 Revert 替换时立即自动作废关闭且零 IPC', async () => {
    const repoId = 'repo-w3b-r3-abort-freeze';
    const repoPath = `/tmp/${repoId}`;
    const oidA = makeOid(1051);
    const oidB = makeOid(1052);

    const makeRevertingSnap = (
      stateVersion: number,
      indexVersion: number,
      headBranch: string,
      headOid: string,
      filePath: string,
    ): RepoSnapshot =>
      makeSnapshot({
        repoId,
        worktreePath: repoPath,
        gitDirPath: `${repoPath}/.git`,
        stateVersion,
        indexVersion,
        headBranch,
        headOid,
        operationKind: 'Reverting',
        conflictCount: 0,
        conflictedPaths: [],
        files: [
          {
            repoPath: filePath,
            displayPath: filePath,
            indexStatus: 'Modified',
            worktreeStatus: 'Unmodified',
            isConflicted: false,
            oldPath: null,
          },
        ],
        allowedActions: {
          hasStagedChanges: true,
          canCommit: false,
          canStage: false,
          canUnstage: true,
          canContinueOperation: true,
          canSkipOperation: false,
          canAbortOperation: true,
          canCreateBranchAtHead: true,
        },
      });

    const snapV70 = makeRevertingSnap(70, 3, 'main', oidA, 'src/old-a.ts');
    const abortReqs: RevertAbortRequest[] = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId,
              snapshot: structuredClone(snapV70),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(
            makeRefs(
              repoId,
              repoStore.snapshot?.headOid ?? oidA,
              oidA,
              repoStore.stateVersion || 70,
              repoStore.snapshot?.headBranch ?? 'main',
            ),
          );
        }
        if (command === IPC_COMMANDS.REPO_REVERT_ABORT) {
          const req = readRequestArg<RevertAbortRequest>(args);
          abortReqs.push(req);
          const resp: RevertCommitResponse = {
            operationId: req.operationId,
            snapshot: makeSnapshot({
              repoId,
              worktreePath: repoPath,
              gitDirPath: `${repoPath}/.git`,
              stateVersion: req.expectedStateVersion + 1,
              indexVersion: (req.expectedIndexVersion ?? 0) + 1,
              operationKind: 'None',
              headBranch: 'feature/new-revert',
              headOid: oidB,
            }),
            hasConflicts: false,
            createdCommitOid: null,
            diagnosticOutput: null,
          };
          return asIpcResult<T>(resp);
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);

      // 1. 在 v70 / index v3 打开 Abort 确认框
      host.dispatchEvent(host.findByTestId(root, 'revert-banner-abort-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'revert-abort-dialog')).not.toBeNull();

      // 2. 原流程结束离开 Reverting（广播 None v71 / index v4）-> 旧 Abort 弹窗必须立即自动关闭，零 IPC
      const snapNoneV71 = makeSnapshot({
        repoId,
        worktreePath: repoPath,
        gitDirPath: `${repoPath}/.git`,
        stateVersion: 71,
        indexVersion: 4,
        headBranch: 'main',
        headOid: oidA,
        operationKind: 'None',
      });
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId,
        stateVersion: 71,
        seq: 1,
        payload: {
          repoId,
          stateVersion: 71,
          indexVersion: 4,
          snapshot: structuredClone(snapNoneV71),
        },
      });
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'revert-abort-dialog')).toBeNull();
      expect(abortReqs).toHaveLength(0);

      // 3. 在同仓新建另一 Revert（v72 / index v5），打开确认框后再直接被另一分支新 Revert（v73 / index v6）替换 -> 旧确认框自动作废关闭，零 IPC
      const snapV72 = makeRevertingSnap(72, 5, 'main', oidA, 'src/revert-2.ts');
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId,
        stateVersion: 72,
        seq: 2,
        payload: {
          repoId,
          stateVersion: 72,
          indexVersion: 5,
          snapshot: structuredClone(snapV72),
        },
      });
      await flushAsyncTicks(10);
      host.dispatchEvent(host.findByTestId(root, 'revert-banner-abort-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'revert-abort-dialog')).not.toBeNull();

      const snapV73 = makeRevertingSnap(
        73,
        6,
        'feature/new-revert',
        oidB,
        'src/revert-3.ts',
      );
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId,
        stateVersion: 73,
        seq: 3,
        payload: {
          repoId,
          stateVersion: 73,
          indexVersion: 6,
          snapshot: structuredClone(snapV73),
        },
      });
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'revert-abort-dialog')).toBeNull();
      expect(abortReqs).toHaveLength(0);

      // 4. 在新流程 v73 中重新打开并确认 -> 此时才发送携带 v73 / index v6 的 REPO_REVERT_ABORT
      host.dispatchEvent(host.findByTestId(root, 'revert-banner-abort-btn')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'revert-abort-confirm-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(abortReqs).toHaveLength(1);
      expect(abortReqs[0]?.expectedStateVersion).toBe(73);
      expect(abortReqs[0]?.expectedIndexVersion).toBe(6);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

/** 断言目标背景元素或其祖先链中明确存在 inert 与 aria-hidden="true"（验证背景兄弟区域已被完整隔离） */
function expectHasInertAndAriaHiddenAncestor(
  node: TestElementNode,
  stopAt: TestElementNode,
): void {
  let cursor: TestElementNode | null = node;
  let foundInert = false;
  let foundAriaHidden = false;
  while (cursor !== null) {
    if (cursor.getAttribute('inert') !== null) {
      foundInert = true;
    }
    if (cursor.getAttribute('aria-hidden') === 'true') {
      foundAriaHidden = true;
    }
    if (cursor === stopAt) {
      break;
    }
    cursor =
      cursor.parent !== null && cursor.parent.kind === 'element'
        ? cursor.parent
        : null;
  }
  const label = node.getAttribute('data-testid') ?? node.tag;
  expect(
    foundInert,
    `背景节点 "${label}" 必须位于 inert 隔离祖先链内`,
  ).toBe(true);
  expect(
    foundAriaHidden,
    `背景节点 "${label}" 必须位于 aria-hidden="true" 隔离祖先链内`,
  ).toBe(true);
}

describe('M1.2 Wave 3B Round 4 收口真实 App.svelte 端到端回归（W3B-R1-P1-05 & W3B-R2-P1-01，确定性屏障零盲等）', () => {
  afterEach(() => {
    setIpcTransportAdapter(null);
    repoStore.reset();
    draftStore.reset();
    layoutStore.reset();
  });

  it('W3B-R1-P1-05 (Round 4 路径 A) 真实 App.svelte：同批次 v62 广播先于手动刷新 IPC 返回时统一接纳，仅发起唯一一次引用树加载（总计 2 次）并稳定原子解锁', async () => {
    const repoId = 'repo-w3b-r4-p105-broadcast-first';
    const repoPath = `/tmp/${repoId}`;
    const oidLocal = makeOid(1101);
    const oidRemote = makeOid(1102);

    const snapV60 = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 60,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV61 = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 61,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV62 = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 62,
      indexVersion: 3,
      headOid: oidLocal,
    });

    let getSnapshotCalls = 0;
    let refsCallCount = 0;
    const manualSnapshotBarrier = createDeferredBarrier<RepoSnapshot>();
    const manualRefsBarrier = createDeferredBarrier<RefTreeSnapshot>();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId,
              snapshot: structuredClone(snapV60),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          refsCallCount += 1;
          if (refsCallCount === 1) {
            return asIpcResult<T>(makeRefs(repoId, oidLocal, oidRemote, 60));
          }
          return asIpcResult<T>(await manualRefsBarrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          getSnapshotCalls += 1;
          if (getSnapshotCalls === 1) {
            // 强推不确定写入后的自动补扫推进至 v61
            return asIpcResult<T>(structuredClone(snapV61));
          }
          // 工具栏手动刷新：挂起在确定性屏障，待同批次 v62 广播先到达后再返回 v62
          return asIpcResult<T>(await manualSnapshotBarrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          const err: CommandError = {
            code: 'GitCliFailed',
            message: '强推部分写入，需手动刷新核对',
            retryable: false,
            details: {
              reason: 'partial_force_push_outcome',
              partialWrite: true,
              autoRetryAllowed: false,
            },
          };
          throw err;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);
      expect(refsCallCount).toBe(1);

      // 1. 强推进入不确定态，自动补扫至 v61，恢复锁建立且 Stash 禁用
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/repo.git' },
        target: { value: 'https://github.com/org/repo.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(14);

      expect(repoStore.stateVersion).toBe(61);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'force-push-dismiss-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      // 2. 点击工具栏 Refresh -> 挂起在 manualSnapshotBarrier（此时尚未返回 IPC）
      host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-refresh')!, 'click');
      await flushAsyncTicks(8);
      expect(getSnapshotCalls).toBe(2);
      expect(refsCallCount).toBe(1);

      // 3. 模拟后端先发射同批次 v62 广播（在手动刷新 IPC 返回之前）：
      //    快照落库 v62 并作废一次性 reloadToken，但绝不触发重复的普通引用树加载
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId,
        stateVersion: 62,
        seq: 1,
        payload: {
          repoId,
          stateVersion: 62,
          indexVersion: 3,
          snapshot: structuredClone(snapV62),
        },
      });
      await flushAsyncTicks(10);
      expect(repoStore.stateVersion).toBe(62);
      expect(refsCallCount).toBe(1);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      // 4. 放行同批次 v62 手动刷新 IPC 返回 -> 统一接纳并仅发起唯一一次引用树加载（总计 2 次）
      manualSnapshotBarrier.resolve(structuredClone(snapV62));
      await flushAsyncTicks(12);
      expect(refsCallCount).toBe(2);
      // 引用树仍在挂起中 -> 恢复锁保持
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      // 5. 放行 v62 引用树 -> 原子解锁恢复锁，Stash 恢复可用，引用树调用总数严格为 2 次
      manualRefsBarrier.resolve(makeRefs(repoId, oidLocal, oidLocal, 62));
      await flushAsyncTicks(14);
      expect(refsCallCount).toBe(2);
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W3B-R1-P1-05 (Round 4 路径 B) 真实 App.svelte：v62 手动刷新暂停 R1 期间收到无关 v63 广播并完成 R2，绝不继承旧批次资格提前解锁，R1 失败后仍锁定', async () => {
    const repoId = 'repo-w3b-r4-p105-unrelated-broadcast';
    const repoPath = `/tmp/${repoId}`;
    const oidLocal = makeOid(1111);
    const oidRemote = makeOid(1112);

    const snapV60 = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 60,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV61 = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 61,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV62 = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 62,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV63 = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 63,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV64 = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 64,
      indexVersion: 3,
      headOid: oidLocal,
    });

    let getSnapshotCalls = 0;
    let refsCallCount = 0;
    const r1V62Barrier = createDeferredBarrier<RefTreeSnapshot>();
    const r2V63Barrier = createDeferredBarrier<RefTreeSnapshot>();
    const r3V64Barrier = createDeferredBarrier<RefTreeSnapshot>();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId,
              snapshot: structuredClone(snapV60),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          refsCallCount += 1;
          if (refsCallCount === 1) {
            return asIpcResult<T>(makeRefs(repoId, oidLocal, oidRemote, 60));
          }
          if (refsCallCount === 2) {
            return asIpcResult<T>(await r1V62Barrier.promise);
          }
          if (refsCallCount === 3) {
            return asIpcResult<T>(await r2V63Barrier.promise);
          }
          return asIpcResult<T>(await r3V64Barrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          getSnapshotCalls += 1;
          if (getSnapshotCalls === 1) {
            return asIpcResult<T>(structuredClone(snapV61));
          }
          if (getSnapshotCalls === 2) {
            return asIpcResult<T>(structuredClone(snapV62));
          }
          return asIpcResult<T>(structuredClone(snapV64));
        }
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          const err: CommandError = {
            code: 'GitCliFailed',
            message: '强推部分写入，需手动刷新核对',
            retryable: false,
            details: {
              reason: 'partial_force_push_outcome',
              partialWrite: true,
              autoRetryAllowed: false,
            },
          };
          throw err;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);
      expect(refsCallCount).toBe(1);

      // 1. 强推进入不确定态，自动补扫至 v61，建立恢复锁
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/repo.git' },
        target: { value: 'https://github.com/org/repo.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(14);
      expect(repoStore.stateVersion).toBe(61);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'force-push-dismiss-btn')!, 'click');
      await flushAsyncTicks(6);

      // 2. 点击工具栏 Refresh -> 成功接纳 v62 快照，并暂停对应的 v62 引用树请求 R1
      host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-refresh')!, 'click');
      await flushAsyncTicks(12);
      expect(repoStore.stateVersion).toBe(62);
      expect(refsCallCount).toBe(2);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      // 3. 在 R1 尚未完成期间，收到无关的新 v63 广播，触发普通引用树请求 R2
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId,
        stateVersion: 63,
        seq: 1,
        payload: {
          repoId,
          stateVersion: 63,
          indexVersion: 3,
          snapshot: structuredClone(snapV63),
        },
      });
      await flushAsyncTicks(12);
      expect(repoStore.stateVersion).toBe(63);
      expect(refsCallCount).toBe(3);

      // 4. 放行 R2 返回匹配 v63 的引用树 -> 绝不可继承旧批次 v62 恢复资格提前解锁！
      r2V63Barrier.resolve(makeRefs(repoId, oidLocal, oidLocal, 63));
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      // 5. 随后令原 v62 引用树请求 R1 失败 -> 恢复锁必须继续保持生效
      r1V62Barrier.reject({
        code: 'GitCliFailed',
        message: 'v62 引用树读取失败',
        retryable: true,
        details: null,
      } satisfies CommandError);
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      // 6. 对照验证：通过恢复横幅重新发起新一轮同批次刷新恢复至 v64 + v64 引用树成功 -> 正常原子解锁（无死锁）
      host.dispatchEvent(
        host.findByTestId(root, 'branch-recovery-refresh-btn')!,
        'click',
      );
      await flushAsyncTicks(12);
      expect(repoStore.stateVersion).toBe(64);
      expect(refsCallCount).toBe(4);
      r3V64Barrier.resolve(makeRefs(repoId, oidLocal, oidLocal, 64));
      await flushAsyncTicks(14);
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W3B-R2-P1-01 (Round 4 路径 A) 真实 App.svelte：非快进拒推反馈与 New Branch 同时存在时，反馈条施加 inert/aria-hidden、「先 Pull 整合」禁用且零 repo_pull IPC，Tab/Shift+Tab 在弹窗内循环', async () => {
    const repoId = 'repo-w3b-r4-p101-nff-new-branch';
    const repoPath = `/tmp/${repoId}`;
    const oidLocal = makeOid(1121);
    const oidRemote = makeOid(1122);

    const snap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 40,
      indexVersion: 2,
      headOid: oidLocal,
    });
    const refs = makeRefs(repoId, oidLocal, oidRemote, 40);
    const pullReqs: PullRequest[] = [];
    const syncedMenuPayloads: Array<{
      items: Array<{ id: string; enabled: boolean }>;
    }> = [];

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId,
              snapshot: structuredClone(snap),
            });
          }
          if (actionId?.startsWith('menu.sync:')) {
            syncedMenuPayloads.push(
              JSON.parse(actionId.slice('menu.sync:'.length)) as {
                items: Array<{ id: string; enabled: boolean }>;
              },
            );
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(refs));
        }
        if (command === IPC_COMMANDS.REPO_PUSH) {
          const req = readRequestArg<PushRequest>(args);
          const resp: SyncOperationResponse = {
            operationId: req.operationId,
            snapshot: structuredClone(snap),
            refs: structuredClone(refs),
            hasConflicts: false,
            rejectedNonFastForward: true,
            diagnosticOutput: 'non-fast-forward rejected',
          };
          return asIpcResult<T>(resp);
        }
        if (command === IPC_COMMANDS.REPO_PULL) {
          pullReqs.push(readRequestArg<PullRequest>(args));
          throw new Error('New Branch 模态打开期间绝不允许触发 repo_pull');
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);

      // 1. 触发普通 Push -> 后端返回非快进拒推，展示「先 Pull 整合」反馈条
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(14);
      const feedbackBarBefore = host.findByTestId(root, 'toolbar-sync-feedback-bar')!;
      const pullFirstBtnBefore = host.findByTestId(root, 'push-pull-first-btn')!;
      expect(feedbackBarBefore).not.toBeNull();
      expect(pullFirstBtnBefore).not.toBeNull();
      expect(pullFirstBtnBefore.disabled).toBe(false);
      expect(feedbackBarBefore.getAttribute('inert')).toBeNull();

      // 2. 打开 New Branch（保持分支名为空，new-branch-submit-btn 禁用）
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-trigger')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-new-entry')!, 'click');
      await flushAsyncTicks(8);

      const branchDialog = host.findByTestId(root, 'new-branch-dialog')!;
      const closeBtn = host.findByTestId(root, 'new-branch-close-btn')!;
      const cancelBtn = host.findByTestId(root, 'new-branch-cancel-btn')!;
      const submitBtn = host.findByTestId(root, 'new-branch-submit-btn')!;
      expect(branchDialog).not.toBeNull();
      expect(submitBtn.disabled).toBe(true);

      // 3. New Branch 完整祖先链零 inert / aria-hidden；背景反馈条与「先 Pull 整合」/关闭按钮均完整隔离且禁用
      expectNoInertOrAriaHiddenAncestor(branchDialog, root);
      expectNoInertOrAriaHiddenAncestor(cancelBtn, root);

      const feedbackBar = host.findByTestId(root, 'toolbar-sync-feedback-bar')!;
      const pullFirstBtn = host.findByTestId(root, 'push-pull-first-btn')!;
      const nffDismissBtn = host.findByTestId(root, 'push-nff-dismiss-btn')!;
      expect(feedbackBar.getAttribute('inert')).not.toBeNull();
      expect(feedbackBar.getAttribute('aria-hidden')).toBe('true');
      expect(pullFirstBtn.disabled).toBe(true);
      expectHasInertAndAriaHiddenAncestor(pullFirstBtn, root);
      expectHasInertAndAriaHiddenAncestor(nffDismissBtn, root);

      // 4. 验证 Tab / Shift+Tab 在 New Branch 内部严格双向循环，绝不逃逸至背景按钮
      host.setActiveElement(cancelBtn);
      let tabPrevented = false;
      host.dispatchWindowEvent('keydown', {
        key: 'Tab',
        shiftKey: false,
        defaultPrevented: false,
        preventDefault() {
          tabPrevented = true;
        },
        stopPropagation() {},
      });
      expect(tabPrevented).toBe(true);
      expect(document.activeElement).toBe(closeBtn);

      let shiftTabPrevented = false;
      host.dispatchWindowEvent('keydown', {
        key: 'Tab',
        shiftKey: true,
        defaultPrevented: false,
        preventDefault() {
          shiftTabPrevented = true;
        },
        stopPropagation() {},
      });
      expect(shiftTabPrevented).toBe(true);
      expect(document.activeElement).toBe(cancelBtn);

      // 5. 即使强行激活背景「先 Pull 整合」按钮或经原生菜单派发 remote.pull，均零 repo_pull IPC
      host.dispatchEvent(pullFirstBtn, 'click');
      const latestMenuSync = syncedMenuPayloads[syncedMenuPayloads.length - 1];
      expect(latestMenuSync).toBeDefined();
      expect(
        latestMenuSync!.items.find((item) => item.id === 'remote.pull')?.enabled,
      ).toBe(false);
      emitLocalIpcEvent({
        eventName: TAURI_ACTION_EVENT_NAME,
        repoId,
        stateVersion: snap.stateVersion,
        seq: 1,
        payload: {
          actionId: 'remote.pull',
          windowLabel: 'main',
          repoId,
          selectionEpoch: repoStore.selectionGeneration,
          repoGeneration: repoStore.selectionGeneration,
        },
      });
      await flushAsyncTicks(12);
      expect(pullReqs).toHaveLength(0);
      expect(host.findByTestId(root, 'new-branch-dialog')).not.toBeNull();
      expect(host.findByTestId(root, 'push-non-fast-forward-notice')).not.toBeNull();

      // 6. Escape 正常关闭 New Branch 后，反馈条解除隔离且「先 Pull 整合」恢复可用
      host.dispatchWindowEvent('keydown', {
        key: 'Escape',
        defaultPrevented: false,
        preventDefault() {},
        stopPropagation() {},
      });
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      expect(
        host.findByTestId(root, 'toolbar-sync-feedback-bar')!.getAttribute('inert'),
      ).toBeNull();
      expect(host.findByTestId(root, 'push-pull-first-btn')!.disabled).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('W3B-R2-P1-01 (Round 4 路径 B) 真实 App.svelte：先打开 Settings 再打开 New Branch，设置抽屉（含 settings-tab-identity）被完整隔离，New Branch 正反向焦点循环且 Escape 关闭后恢复', async () => {
    const repoId = 'repo-w3b-r4-p101-settings-new-branch';
    const repoPath = `/tmp/${repoId}`;
    const oidLocal = makeOid(1131);

    const snap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 41,
      indexVersion: 2,
      headOid: oidLocal,
    });
    const refs = makeRefs(repoId, oidLocal, oidLocal, 41);

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId,
              snapshot: structuredClone(snap),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(refs));
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);

      // 1. 先打开 Settings 抽屉 -> settings-drawer 与 settings-tab-identity 初始可访问
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: ',', code: 'Comma', metaKey: true }),
      );
      await flushAsyncTicks(8);
      const settingsDrawerBefore = host.findByTestId(root, 'settings-drawer')!;
      const identityTabBefore = host.findByTestId(root, 'settings-tab-identity')!;
      expect(settingsDrawerBefore).not.toBeNull();
      expect(identityTabBefore).not.toBeNull();
      expect(settingsDrawerBefore.getAttribute('inert')).toBeNull();
      expect(settingsDrawerBefore.getAttribute('aria-hidden')).toBeNull();

      // 2. 再打开 New Branch -> Settings 抽屉（含 settings-tab-identity）必须被完整施加 inert 与 aria-hidden="true"
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-trigger')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-branch-new-entry')!, 'click');
      await flushAsyncTicks(8);

      const branchDialog = host.findByTestId(root, 'new-branch-dialog')!;
      const closeBtn = host.findByTestId(root, 'new-branch-close-btn')!;
      const cancelBtn = host.findByTestId(root, 'new-branch-cancel-btn')!;
      const settingsDrawer = host.findByTestId(root, 'settings-drawer')!;
      const identityTab = host.findByTestId(root, 'settings-tab-identity')!;

      expect(branchDialog).not.toBeNull();
      expectNoInertOrAriaHiddenAncestor(branchDialog, root);
      expect(settingsDrawer.getAttribute('inert')).not.toBeNull();
      expect(settingsDrawer.getAttribute('aria-hidden')).toBe('true');
      expectHasInertAndAriaHiddenAncestor(identityTab, root);

      // 3. 验证正向 Tab 与反向 Shift+Tab 在 New Branch 内形成闭环；若焦点漂移至外部则立即拉回
      host.setActiveElement(cancelBtn);
      let forwardPrevented = false;
      host.dispatchWindowEvent('keydown', {
        key: 'Tab',
        shiftKey: false,
        defaultPrevented: false,
        preventDefault() {
          forwardPrevented = true;
        },
        stopPropagation() {},
      });
      expect(forwardPrevented).toBe(true);
      expect(document.activeElement).toBe(closeBtn);

      let backwardPrevented = false;
      host.dispatchWindowEvent('keydown', {
        key: 'Tab',
        shiftKey: true,
        defaultPrevented: false,
        preventDefault() {
          backwardPrevented = true;
        },
        stopPropagation() {},
      });
      expect(backwardPrevented).toBe(true);
      expect(document.activeElement).toBe(cancelBtn);

      host.setActiveElement(identityTab);
      let pulledBackPrevented = false;
      host.dispatchWindowEvent('keydown', {
        key: 'Tab',
        shiftKey: false,
        defaultPrevented: false,
        preventDefault() {
          pulledBackPrevented = true;
        },
        stopPropagation() {},
      });
      expect(pulledBackPrevented).toBe(true);
      expect(document.activeElement).toBe(closeBtn);

      // 4. 按 Escape 关闭 New Branch -> Settings 抽屉解除隔离恢复可交互
      host.dispatchWindowEvent('keydown', {
        key: 'Escape',
        defaultPrevented: false,
        preventDefault() {},
        stopPropagation() {},
      });
      await flushAsyncTicks(8);
      expect(host.findByTestId(root, 'new-branch-dialog')).toBeNull();
      expect(
        host.findByTestId(root, 'settings-drawer')!.getAttribute('inert'),
      ).toBeNull();
      expect(
        host.findByTestId(root, 'settings-drawer')!.getAttribute('aria-hidden'),
      ).toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('M1.2 Wave 3B Round 5 定点收口：W3B-R1-P1-05 双入口并发刷新确定性屏障回归', () => {
  afterEach(() => {
    if (typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window) {
      Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
    }
    if (typeof document !== 'undefined' && document.documentElement?.dataset) {
      delete document.documentElement.dataset.theme;
    }
    setIpcTransportAdapter(null);
    repoStore.reset();
    draftStore.reset();
    layoutStore.reset();
  });

  /** 构造强推不确定态后先点工具栏 Refresh 再并发触发恢复横幅「刷新恢复」的真实 App.svelte 确定性屏障场景 */
  async function runDualEntryRefreshConcurrencyTest(config: {
    readonly repoId: string;
    readonly oidSeed: number;
    readonly emitBroadcastFirst: boolean;
    readonly releaseOrder: 'toolbar_first' | 'banner_first';
  }): Promise<void> {
    const repoPath = `/tmp/${config.repoId}`;
    const oidLocal = makeOid(config.oidSeed);
    const oidRemote = makeOid(config.oidSeed + 1);

    const snapV60 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 60,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV61 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 61,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV62 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 62,
      indexVersion: 3,
      headOid: oidLocal,
    });

    let getSnapshotCalls = 0;
    let refsCallCount = 0;
    const toolbarSnapshotBarrier = createDeferredBarrier<RepoSnapshot>();
    const bannerSnapshotBarrier = createDeferredBarrier<RepoSnapshot>();
    const recoveryRefsBarrier = createDeferredBarrier<RefTreeSnapshot>();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId: config.repoId,
              snapshot: structuredClone(snapV60),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          refsCallCount += 1;
          if (refsCallCount === 1) {
            return asIpcResult<T>(makeRefs(config.repoId, oidLocal, oidRemote, 60));
          }
          return asIpcResult<T>(await recoveryRefsBarrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          getSnapshotCalls += 1;
          if (getSnapshotCalls === 1) {
            return asIpcResult<T>(structuredClone(snapV61));
          }
          if (getSnapshotCalls === 2) {
            return asIpcResult<T>(await toolbarSnapshotBarrier.promise);
          }
          return asIpcResult<T>(await bannerSnapshotBarrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          const err: CommandError = {
            code: 'GitCliFailed',
            message: '强推部分写入，需手动刷新核对',
            retryable: false,
            details: {
              reason: 'partial_force_push_outcome',
              partialWrite: true,
              autoRetryAllowed: false,
            },
          };
          throw err;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);
      expect(refsCallCount).toBe(1);

      // 1. 强推进入不确定态，自动补扫至 v61，建立恢复锁且 Stash 禁用
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/repo.git' },
        target: { value: 'https://github.com/org/repo.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(14);

      expect(repoStore.stateVersion).toBe(61);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'force-push-dismiss-btn')!, 'click');
      await flushAsyncTicks(6);
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);
      expect(
        host.findByTestId(root, 'branch-recovery-refresh-btn')!.disabled,
      ).toBe(false);

      // 2. 先点击工具栏 Refresh -> 挂起快照 IPC #2；恢复横幅同步进入忙碌禁用态且不污染 Fetch 核验文案
      host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-refresh')!, 'click');
      await flushAsyncTicks(8);
      expect(getSnapshotCalls).toBe(2);
      expect(refsCallCount).toBe(1);
      const bannerRefreshBtnDuringToolbar = host.findByTestId(
        root,
        'branch-recovery-refresh-btn',
      )!;
      expect(bannerRefreshBtnDuringToolbar.disabled).toBe(true);
      expect(bannerRefreshBtnDuringToolbar.getAttribute('aria-busy')).toBe('true');
      const fetchVerifyBtnDuringToolbar = host.findByTestId(
        root,
        'recovery-fetch-verify-btn',
      )!;
      expect(fetchVerifyBtnDuringToolbar.disabled).toBe(true);
      expect(host.getTextContent(fetchVerifyBtnDuringToolbar)).not.toContain(
        '正在 Fetch 核对',
      );

      // 3. 并发触发恢复横幅「刷新恢复」-> 启动快照 IPC #3 并取代旧工具栏尝试
      host.dispatchEvent(bannerRefreshBtnDuringToolbar, 'click');
      await flushAsyncTicks(8);
      expect(getSnapshotCalls).toBe(3);
      expect(refsCallCount).toBe(1);

      // 4. 若为广播先行场景，先投递同批次 v62 广播（只登记给最新横幅恢复尝试，不抢发普通引用树）
      if (config.emitBroadcastFirst) {
        emitLocalIpcEvent({
          eventName: 'turret:repo-snapshot-updated',
          repoId: config.repoId,
          stateVersion: 62,
          seq: 1,
          payload: {
            repoId: config.repoId,
            stateVersion: 62,
            indexVersion: 3,
            snapshot: structuredClone(snapV62),
          },
        });
        await flushAsyncTicks(10);
        expect(repoStore.stateVersion).toBe(62);
        expect(refsCallCount).toBe(1);
        expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
        expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);
      }

      // 5. 按指定顺序分别放行两次 v62 快照 IPC，确认已过期工具栏请求绝不发起多余引用树加载
      if (config.releaseOrder === 'toolbar_first') {
        toolbarSnapshotBarrier.resolve(structuredClone(snapV62));
        await flushAsyncTicks(12);
        expect(refsCallCount).toBe(1);
        expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
        expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

        bannerSnapshotBarrier.resolve(structuredClone(snapV62));
        await flushAsyncTicks(12);
        expect(repoStore.stateVersion).toBe(62);
        expect(refsCallCount).toBe(2);
        expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
        expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);
      } else {
        bannerSnapshotBarrier.resolve(structuredClone(snapV62));
        await flushAsyncTicks(12);
        expect(repoStore.stateVersion).toBe(62);
        expect(refsCallCount).toBe(2);
        expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
        expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

        // 在最新横幅引用树仍在挂起期间放行过期工具栏回包 -> 绝不再发起第 3 次引用树淘汰有效加载
        toolbarSnapshotBarrier.resolve(structuredClone(snapV62));
        await flushAsyncTicks(12);
        expect(refsCallCount).toBe(2);
        expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
        expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);
      }

      // 6. 放行与 v62、HEAD 严格一致的引用树 -> 原子解锁恢复锁且 Stash 恢复可用
      recoveryRefsBarrier.resolve(makeRefs(config.repoId, oidLocal, oidLocal, 62));
      await flushAsyncTicks(14);
      expect(repoStore.stateVersion).toBe(62);
      expect(refsCallCount).toBe(2);
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  }

  it('W3B-R1-P1-05 (Round 5 场景 1)：先点工具栏再点横幅·广播先到·工具栏先返回，唯一引用树（总计 2 次）并稳定解锁', async () => {
    await runDualEntryRefreshConcurrencyTest({
      repoId: 'repo-w3b-r5-dual-broadcast-toolbar-first',
      oidSeed: 1201,
      emitBroadcastFirst: true,
      releaseOrder: 'toolbar_first',
    });
  });

  it('W3B-R1-P1-05 (Round 5 场景 2)：先点工具栏再点横幅·广播先到·横幅先返回，过期工具栏不发多余引用树（总计 2 次）并稳定解锁', async () => {
    await runDualEntryRefreshConcurrencyTest({
      repoId: 'repo-w3b-r5-dual-broadcast-banner-first',
      oidSeed: 1211,
      emitBroadcastFirst: true,
      releaseOrder: 'banner_first',
    });
  });

  it('W3B-R1-P1-05 (Round 5 场景 3)：先点工具栏再点横幅·无广播·同版本横幅先返回，过期工具栏不淘汰有效引用树（总计 2 次）并稳定解锁', async () => {
    await runDualEntryRefreshConcurrencyTest({
      repoId: 'repo-w3b-r5-dual-no-broadcast-banner-first',
      oidSeed: 1221,
      emitBroadcastFirst: false,
      releaseOrder: 'banner_first',
    });
  });

  /** 构造强推不确定态后先点工具栏 Refresh 再并发触发横幅「刷新恢复」，广播先到且双回包紧邻完成的确定性屏障场景（Round 6 残余 A） */
  async function runAdjacentDualRefreshReturnTest(config: {
    readonly repoId: string;
    readonly oidSeed: number;
    readonly adjacentMode: 'same_turn' | 'adjacent_microtasks';
    readonly failRecoveryRefs?: boolean;
  }): Promise<void> {
    const repoPath = `/tmp/${config.repoId}`;
    const oidLocal = makeOid(config.oidSeed);
    const oidRemote = makeOid(config.oidSeed + 1);

    const snapV60 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 60,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV61 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 61,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV62 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 62,
      indexVersion: 3,
      headOid: oidLocal,
    });

    let getSnapshotCalls = 0;
    let refsCallCount = 0;
    const toolbarSnapshotBarrier = createDeferredBarrier<RepoSnapshot>();
    const bannerSnapshotBarrier = createDeferredBarrier<RepoSnapshot>();
    const recoveryRefsBarrier = createDeferredBarrier<RefTreeSnapshot>();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId: config.repoId,
              snapshot: structuredClone(snapV60),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          refsCallCount += 1;
          if (refsCallCount === 1) {
            return asIpcResult<T>(makeRefs(config.repoId, oidLocal, oidRemote, 60));
          }
          return asIpcResult<T>(await recoveryRefsBarrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          getSnapshotCalls += 1;
          if (getSnapshotCalls === 1) {
            return asIpcResult<T>(structuredClone(snapV61));
          }
          if (getSnapshotCalls === 2) {
            return asIpcResult<T>(await toolbarSnapshotBarrier.promise);
          }
          return asIpcResult<T>(await bannerSnapshotBarrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          const err: CommandError = {
            code: 'GitCliFailed',
            message: '强推部分写入，需手动刷新核对',
            retryable: false,
            details: {
              reason: 'partial_force_push_outcome',
              partialWrite: true,
              autoRetryAllowed: false,
            },
          };
          throw err;
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);
      expect(refsCallCount).toBe(1);

      // 1. 强推进入不确定态，自动补扫至 v61，建立恢复锁
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/repo.git' },
        target: { value: 'https://github.com/org/repo.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(14);
      expect(repoStore.stateVersion).toBe(61);
      host.dispatchEvent(host.findByTestId(root, 'force-push-dismiss-btn')!, 'click');
      await flushAsyncTicks(6);

      // 2. 先点工具栏 Refresh，再触发恢复横幅「刷新恢复」，随后投递同批次 v62 广播
      host.dispatchEvent(host.findByTestId(root, 'toolbar-btn-refresh')!, 'click');
      await flushAsyncTicks(8);
      expect(getSnapshotCalls).toBe(2);
      host.dispatchEvent(host.findByTestId(root, 'branch-recovery-refresh-btn')!, 'click');
      await flushAsyncTicks(8);
      expect(getSnapshotCalls).toBe(3);

      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId: config.repoId,
        stateVersion: 62,
        seq: 1,
        payload: {
          repoId: config.repoId,
          stateVersion: 62,
          indexVersion: 3,
          snapshot: structuredClone(snapV62),
        },
      });
      await flushAsyncTicks(10);
      expect(repoStore.stateVersion).toBe(62);
      expect(refsCallCount).toBe(1);

      // 3. 两个快照回包紧邻完成（不插入任何微任务等待或仅排入相邻微任务）
      if (config.adjacentMode === 'same_turn') {
        bannerSnapshotBarrier.resolve(structuredClone(snapV62));
        toolbarSnapshotBarrier.resolve(structuredClone(snapV62));
      } else {
        void Promise.resolve().then(() => {
          bannerSnapshotBarrier.resolve(structuredClone(snapV62));
        });
        void Promise.resolve().then(() => {
          toolbarSnapshotBarrier.resolve(structuredClone(snapV62));
        });
      }
      await flushAsyncTicks(18);

      // 断言：仅发起横幅正式恢复引用树加载（总计严格为 2，零多余普通补发/淘汰），且引用树未返回前继续保持锁定
      expect(refsCallCount).toBe(2);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      if (config.failRecoveryRefs === true) {
        recoveryRefsBarrier.reject({
          code: 'IoError',
          message: '引用树核验失败',
          retryable: true,
          details: null,
        } satisfies CommandError);
        await flushAsyncTicks(14);
        expect(refsCallCount).toBe(2);
        expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
        expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);
      } else {
        recoveryRefsBarrier.resolve(makeRefs(config.repoId, oidLocal, oidLocal, 62));
        await flushAsyncTicks(14);
        expect(repoStore.stateVersion).toBe(62);
        expect(refsCallCount).toBe(2);
        expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
        expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(false);
      }
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  }

  /** 构造先点「Fetch 核对远端」再点工具栏 Refresh、且 Fetch 先返回成功事务后 Refresh 返回同批次快照的确定性屏障场景（Round 6 残余 B） */
  async function runFetchThenToolbarRefreshConcurrencyTest(config: {
    readonly repoId: string;
    readonly oidSeed: number;
    readonly broadcastPosition:
      | 'between_fetch_and_refresh'
      | 'after_refresh_before_fetch_return'
      | 'after_fetch_return_before_refresh_return';
  }): Promise<void> {
    const repoPath = `/tmp/${config.repoId}`;
    const oidLocal = makeOid(config.oidSeed);
    const oidRemote = makeOid(config.oidSeed + 1);

    const snapV60 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 60,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV61 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 61,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV62 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 62,
      indexVersion: 3,
      headOid: oidLocal,
    });

    let getSnapshotCalls = 0;
    let refsCallCount = 0;
    const fetchReqs: FetchRequest[] = [];
    const fetchBarrier = createDeferredBarrier<SyncOperationResponse>();
    const toolbarRefreshBarrier = createDeferredBarrier<RepoSnapshot>();
    const recoveryRefsBarrier = createDeferredBarrier<RefTreeSnapshot>();

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId: config.repoId,
              snapshot: structuredClone(snapV60),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          refsCallCount += 1;
          if (refsCallCount === 1) {
            return asIpcResult<T>(makeRefs(config.repoId, oidLocal, oidRemote, 60));
          }
          if (
            config.broadcastPosition === 'between_fetch_and_refresh' &&
            refsCallCount === 2
          ) {
            // Refresh 尚未触发前广播带来的普通引用树刷新直接返回，不产生并发淘汰
            return asIpcResult<T>(makeRefs(config.repoId, oidLocal, oidLocal, 62));
          }
          return asIpcResult<T>(await recoveryRefsBarrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          getSnapshotCalls += 1;
          if (getSnapshotCalls === 1) {
            return asIpcResult<T>(structuredClone(snapV61));
          }
          return asIpcResult<T>(await toolbarRefreshBarrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          const err: CommandError = {
            code: 'GitCliFailed',
            message: '强推部分写入，需手动刷新核对',
            retryable: false,
            details: {
              reason: 'partial_force_push_outcome',
              partialWrite: true,
              autoRetryAllowed: false,
            },
          };
          throw err;
        }
        if (command === IPC_COMMANDS.REPO_FETCH) {
          const req = readRequestArg<FetchRequest>(args);
          fetchReqs.push(req);
          return asIpcResult<T>(await fetchBarrier.promise);
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    const emitV62Broadcast = (): void => {
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId: config.repoId,
        stateVersion: 62,
        seq: 1,
        payload: {
          repoId: config.repoId,
          stateVersion: 62,
          indexVersion: 3,
          snapshot: structuredClone(snapV62),
        },
      });
    };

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
      await flushAsyncTicks(16);
      expect(refsCallCount).toBe(1);

      // 1. 强推部分写入 -> 自动补扫至 v61，建立恢复锁且 Stash 禁用
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/repo.git' },
        target: { value: 'https://github.com/org/repo.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(14);
      expect(repoStore.stateVersion).toBe(61);
      expect(getSnapshotCalls).toBe(1);
      host.dispatchEvent(host.findByTestId(root, 'force-push-dismiss-btn')!, 'click');
      await flushAsyncTicks(6);

      // 2. 先点击可用且未禁用的恢复横幅「Fetch 核对远端」，挂起 Fetch 请求 A
      const fetchVerifyBtn = host.findByTestId(root, 'recovery-fetch-verify-btn')!;
      expect(fetchVerifyBtn.disabled).toBe(false);
      host.dispatchEvent(fetchVerifyBtn, 'click');
      await flushAsyncTicks(10);
      expect(fetchReqs).toHaveLength(1);
      expect(fetchReqs[0]?.remoteName).toBe('origin');

      if (config.broadcastPosition === 'between_fetch_and_refresh') {
        emitV62Broadcast();
        await flushAsyncTicks(10);
        expect(repoStore.stateVersion).toBe(62);
        expect(refsCallCount).toBe(2);
        expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
        expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);
      }

      // 3. 再点击仍然可用的工具栏 Refresh，挂起快照请求 B
      const toolbarRefreshBtn = host.findByTestId(root, 'toolbar-btn-refresh')!;
      expect(toolbarRefreshBtn.disabled).toBe(false);
      host.dispatchEvent(toolbarRefreshBtn, 'click');
      await flushAsyncTicks(10);
      expect(getSnapshotCalls).toBe(2);

      if (config.broadcastPosition === 'after_refresh_before_fetch_return') {
        emitV62Broadcast();
        await flushAsyncTicks(10);
        expect(repoStore.stateVersion).toBe(62);
        expect(refsCallCount).toBe(1);
        expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
        expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);
      }

      // 4. 先释放旧 Fetch A，返回正确目标远端 origin 的成功事务（v62 + 匹配引用树）
      const fetchResp: SyncOperationResponse = {
        operationId: fetchReqs[0]!.operationId,
        snapshot: structuredClone(snapV62),
        refs: makeRefs(config.repoId, oidLocal, oidLocal, 62),
        hasConflicts: false,
        rejectedNonFastForward: false,
        diagnosticOutput: '',
      };
      fetchBarrier.resolve(fetchResp);
      await flushAsyncTicks(14);
      expect(repoStore.stateVersion).toBe(62);
      // 旧 Fetch 尝试已落后于工具栏 Refresh，既不能提前解锁，也不应破坏在途 Refresh 或触发多余引用树加载
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);
      expect(refsCallCount).toBe(
        config.broadcastPosition === 'between_fetch_and_refresh' ? 2 : 1,
      );

      if (config.broadcastPosition === 'after_fetch_return_before_refresh_return') {
        emitV62Broadcast();
        await flushAsyncTicks(10);
        expect(repoStore.stateVersion).toBe(62);
        expect(refsCallCount).toBe(1);
      }

      // 5. 再释放工具栏 Refresh B 返回同批次 v62 快照 -> 发起唯一一次恢复引用树加载
      toolbarRefreshBarrier.resolve(structuredClone(snapV62));
      await flushAsyncTicks(12);
      const expectedTotalRefsCalls =
        config.broadcastPosition === 'between_fetch_and_refresh' ? 3 : 2;
      expect(refsCallCount).toBe(expectedTotalRefsCalls);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      // 6. 放行匹配的 v62 引用树 -> 恢复锁原子解除、Stash 恢复可用、无多余引用树淘汰
      recoveryRefsBarrier.resolve(makeRefs(config.repoId, oidLocal, oidLocal, 62));
      await flushAsyncTicks(14);
      expect(repoStore.stateVersion).toBe(62);
      expect(refsCallCount).toBe(expectedTotalRefsCalls);
      expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(false);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  }

  it('W3B-R1-P1-05 (Round 6 残余 A-1)：广播先到且横幅与工具栏两个快照 Promise 紧邻完成，引用树严格为 2 次并稳定解锁', async () => {
    await runAdjacentDualRefreshReturnTest({
      repoId: 'repo-w3b-r6-adjacent-same-turn',
      oidSeed: 1231,
      adjacentMode: 'same_turn',
    });
  });

  it('W3B-R1-P1-05 (Round 6 残余 A-2)：广播先到且双回包排入相邻微任务，横幅引用树失败时仍零多余补发（总计 2 次）且保持恢复锁', async () => {
    await runAdjacentDualRefreshReturnTest({
      repoId: 'repo-w3b-r6-adjacent-microtasks-refs-fail',
      oidSeed: 1241,
      adjacentMode: 'adjacent_microtasks',
      failRecoveryRefs: true,
    });
  });

  it('W3B-R1-P1-05 (Round 6 残余 B-1)：先 Fetch 核对远端再工具栏 Refresh·广播在 Fetch 返回前，Fetch 先返回后 Refresh 仍稳定解锁且零多余引用树（总计 2 次）', async () => {
    await runFetchThenToolbarRefreshConcurrencyTest({
      repoId: 'repo-w3b-r6-fetch-then-refresh-broadcast-before-fetch-return',
      oidSeed: 1251,
      broadcastPosition: 'after_refresh_before_fetch_return',
    });
  });

  it('W3B-R1-P1-05 (Round 6 残余 B-2)：先 Fetch 核对远端·广播先落库·再工具栏 Refresh，Fetch 先返回不覆盖令牌，Refresh 返回后稳定解锁', async () => {
    await runFetchThenToolbarRefreshConcurrencyTest({
      repoId: 'repo-w3b-r6-fetch-broadcast-then-refresh',
      oidSeed: 1261,
      broadcastPosition: 'between_fetch_and_refresh',
    });
  });

  /** 构造先点「Fetch 核对远端」再点工具栏 Refresh、且两者同步紧邻或相邻微任务完成的确定性屏障场景（Round 7 残余 B 彻底收口） */
  async function runAdjacentFetchAndToolbarRefreshTest(config: {
    readonly repoId: string;
    readonly oidSeed: number;
    readonly adjacentMode: 'same_turn' | 'adjacent_microtasks';
    readonly broadcastMode:
      | 'late_after_both_return'
      | 'during_handoff'
      | 'after_return_before_incoming'
      | 'none';
    readonly fetchAdvancesToV63?: boolean;
  }): Promise<void> {
    const repoPath = `/tmp/${config.repoId}`;
    const oidLocal = makeOid(config.oidSeed);
    const oidRemote = makeOid(config.oidSeed + 1);

    const snapV60 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 60,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV61 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 61,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV62 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 62,
      indexVersion: 3,
      headOid: oidLocal,
    });
    const snapV63 = makeSnapshot({
      repoId: config.repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 63,
      indexVersion: 3,
      headOid: oidLocal,
    });

    let getSnapshotCalls = 0;
    let refsCallCount = 0;
    let broadcastDuringHandoffObserved = false;
    let stateVersionBeforeHandoffBroadcast: number | null = null;
    let stateVersionAfterHandoffBroadcast: number | null = null;
    let refsCountAfterHandoffBroadcast: number | null = null;
    const fetchReqs: FetchRequest[] = [];
    const fetchBarrier = createDeferredBarrier<SyncOperationResponse>();
    const toolbarRefreshBarrier = createDeferredBarrier<RepoSnapshot>();
    const recoveryRefsBarrier = createDeferredBarrier<RefTreeSnapshot>();

    const emitV62Broadcast = (): void => {
      emitLocalIpcEvent({
        eventName: 'turret:repo-snapshot-updated',
        repoId: config.repoId,
        stateVersion: 62,
        seq: 1,
        payload: {
          repoId: config.repoId,
          stateVersion: 62,
          indexVersion: 3,
          snapshot: structuredClone(snapV62),
        },
      });
    };

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.PING) {
          const req = readRequestArg<{ nonce: string }>(args);
          return asIpcResult<T>({
            pong: 'pong',
            nonce: req.nonce,
            serverTimestampMs: Date.now(),
          });
        }
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: readArgString(args, 'repoId'),
            windowKind: 'main' as WindowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE || command === IPC_COMMANDS.ACTION_DISPATCH) {
          const actionId = readArgString(args, 'actionId');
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
          if (actionId?.startsWith('window.bound_repo')) {
            return asIpcResult<T>({
              windowLabel: 'main',
              repoId: config.repoId,
              snapshot: structuredClone(snapV60),
            });
          }
          return asIpcResult<T>(null);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          refsCallCount += 1;
          if (refsCallCount === 1) {
            return asIpcResult<T>(makeRefs(config.repoId, oidLocal, oidRemote, 60));
          }
          if (config.broadcastMode === 'during_handoff' && refsCallCount === 2) {
            // 在工具栏刷新刚启动正式恢复引用树、尚未向 Toolbar.host 移交快照的同步交接点精准插入同批次 v62 广播
            broadcastDuringHandoffObserved = true;
            stateVersionBeforeHandoffBroadcast = repoStore.stateVersion;
            emitV62Broadcast();
            stateVersionAfterHandoffBroadcast = repoStore.stateVersion;
            refsCountAfterHandoffBroadcast = refsCallCount;
          } else if (
            config.broadcastMode === 'after_return_before_incoming' &&
            refsCallCount === 2
          ) {
            // 在 handleRefreshRepo 已 return（含 finally 执行完毕）之后、Toolbar.host 尚未调用 handleIncomingSnapshot 之前的微任务间隙插入同批次 v62 广播
            queueMicrotask(() => {
              broadcastDuringHandoffObserved = true;
              stateVersionBeforeHandoffBroadcast = repoStore.stateVersion;
              emitV62Broadcast();
              stateVersionAfterHandoffBroadcast = repoStore.stateVersion;
              refsCountAfterHandoffBroadcast = refsCallCount;
            });
          }
          return asIpcResult<T>(await recoveryRefsBarrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          getSnapshotCalls += 1;
          if (getSnapshotCalls === 1) {
            return asIpcResult<T>(structuredClone(snapV61));
          }
          return asIpcResult<T>(await toolbarRefreshBarrier.promise);
        }
        if (command === IPC_COMMANDS.REPO_FORCE_PUSH_WITH_LEASE) {
          const err: CommandError = {
            code: 'GitCliFailed',
            message: '强推部分写入，需手动刷新核对',
            retryable: false,
            details: {
              reason: 'partial_force_push_outcome',
              partialWrite: true,
              autoRetryAllowed: false,
            },
          };
          throw err;
        }
        if (command === IPC_COMMANDS.REPO_FETCH) {
          const req = readRequestArg<FetchRequest>(args);
          fetchReqs.push(req);
          return asIpcResult<T>(await fetchBarrier.promise);
        }
        throw new Error(`未预期的 IPC 命令：${command}`);
      },
    });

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
      await flushAsyncTicks(16);
      expect(refsCallCount).toBe(1);

      // 1. 强推部分写入 -> 自动补扫至 v61，建立双阶段恢复锁且 Stash 禁用
      host.dispatchEvent(host.findByTestId(root, 'push-options-toggle')!, 'click');
      await flushAsyncTicks(6);
      host.dispatchEvent(
        host.findByTestId(root, 'push-force-with-lease-menu-item')!,
        'click',
      );
      await flushAsyncTicks(6);
      host.dispatchEvent(host.findByTestId(root, 'force-push-url-input')!, 'input', {
        currentTarget: { value: 'https://github.com/org/repo.git' },
        target: { value: 'https://github.com/org/repo.git' },
      });
      host.dispatchEvent(host.findByTestId(root, 'force-push-confirm-checkbox')!, 'change', {
        currentTarget: { checked: true },
        target: { checked: true },
      });
      await flushAsyncTicks(4);
      host.dispatchEvent(host.findByTestId(root, 'force-push-lease-dialog')!, 'submit');
      await flushAsyncTicks(14);
      expect(repoStore.stateVersion).toBe(61);
      expect(getSnapshotCalls).toBe(1);
      host.dispatchEvent(host.findByTestId(root, 'force-push-dismiss-btn')!, 'click');
      await flushAsyncTicks(6);

      // 2. 点击可用的「Fetch 核对远端」挂起请求 A，再点击仍可用的工具栏 Refresh 挂起请求 B
      const fetchVerifyBtn = host.findByTestId(root, 'recovery-fetch-verify-btn')!;
      expect(fetchVerifyBtn.disabled).toBe(false);
      host.dispatchEvent(fetchVerifyBtn, 'click');
      await flushAsyncTicks(10);
      expect(fetchReqs).toHaveLength(1);
      expect(fetchReqs[0]?.remoteName).toBe('origin');

      const toolbarRefreshBtn = host.findByTestId(root, 'toolbar-btn-refresh')!;
      expect(toolbarRefreshBtn.disabled).toBe(false);
      host.dispatchEvent(toolbarRefreshBtn, 'click');
      await flushAsyncTicks(10);
      expect(getSnapshotCalls).toBe(2);

      // 3. 按指定模式紧邻释放 Fetch A 与工具栏 Refresh B
      const fetchSnap = config.fetchAdvancesToV63 === true ? snapV63 : snapV62;
      const fetchRefsVersion = config.fetchAdvancesToV63 === true ? 63 : 62;
      const fetchResp: SyncOperationResponse = {
        operationId: fetchReqs[0]!.operationId,
        snapshot: structuredClone(fetchSnap),
        refs: makeRefs(config.repoId, oidLocal, oidLocal, fetchRefsVersion),
        hasConflicts: false,
        rejectedNonFastForward: false,
        diagnosticOutput: '',
      };

      if (config.broadcastMode === 'after_return_before_incoming') {
        toolbarRefreshBarrier.resolve(structuredClone(snapV62));
        void Promise.resolve().then(() => {
          fetchBarrier.resolve(fetchResp);
        });
      } else if (config.adjacentMode === 'same_turn') {
        fetchBarrier.resolve(fetchResp);
        toolbarRefreshBarrier.resolve(structuredClone(snapV62));
      } else {
        void Promise.resolve().then(() => {
          fetchBarrier.resolve(fetchResp);
        });
        void Promise.resolve().then(() => {
          toolbarRefreshBarrier.resolve(structuredClone(snapV62));
        });
      }

      await flushAsyncTicks(18);
      expect(repoStore.stateVersion).toBe(fetchRefsVersion);
      expect(refsCallCount).toBe(2);
      expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
      expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);

      if (
        config.broadcastMode === 'during_handoff' ||
        config.broadcastMode === 'after_return_before_incoming'
      ) {
        expect(broadcastDuringHandoffObserved).toBe(true);
        expect(stateVersionBeforeHandoffBroadcast).toBe(61);
        expect(stateVersionAfterHandoffBroadcast).toBe(62);
        expect(refsCountAfterHandoffBroadcast).toBe(2);
      } else if (config.broadcastMode === 'late_after_both_return') {
        emitV62Broadcast();
        await flushAsyncTicks(18);
        expect(refsCallCount).toBe(2);
      }

      // 4. 放行与工具栏 v62、HEAD 匹配的引用树 -> 同批次稳定解锁；跨版本（v63 vs v62）继续保持锁定
      recoveryRefsBarrier.resolve(makeRefs(config.repoId, oidLocal, oidLocal, 62));
      await flushAsyncTicks(18);

      if (config.fetchAdvancesToV63 === true) {
        expect(repoStore.stateVersion).toBe(63);
        expect(refsCallCount).toBe(2);
        expect(host.findByTestId(root, 'branch-recovery-banner')).not.toBeNull();
        expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(true);
      } else {
        expect(repoStore.stateVersion).toBe(62);
        expect(refsCallCount).toBe(2);
        expect(host.findByTestId(root, 'branch-recovery-banner')).toBeNull();
        expect(host.findByTestId(root, 'toolbar-btn-stash')!.disabled).toBe(false);
      }
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  }

  it('W3B-R1-P1-05 (Round 6 残余 B-3)：先 Fetch 核对远端再工具栏 Refresh·广播在 Fetch 返回后，Fetch 升版落库不反杀 Refresh，Refresh 返回后稳定解锁且零多余引用树（总计 2 次）', async () => {
    await runFetchThenToolbarRefreshConcurrencyTest({
      repoId: 'repo-w3b-r6-fetch-then-refresh-broadcast-after-fetch-return',
      oidSeed: 1271,
      broadcastPosition: 'after_fetch_return_before_refresh_return',
    });
  });

  it('W3B-R1-P1-05 (Round 7 残余 B-1)：Fetch 与工具栏 Refresh 同步紧邻完成·广播稍后到达，交接窗口保留版本登记并稳定解锁（引用树严格 2 次）', async () => {
    await runAdjacentFetchAndToolbarRefreshTest({
      repoId: 'repo-w3b-r7-adjacent-fetch-refresh-late-broadcast',
      oidSeed: 1281,
      adjacentMode: 'same_turn',
      broadcastMode: 'late_after_both_return',
    });
  });

  it('W3B-R1-P1-05 (Round 7 残余 B-2)：Fetch 与工具栏 Refresh 相邻微任务完成·广播稍后到达，交接窗口保留版本登记并稳定解锁（引用树严格 2 次）', async () => {
    await runAdjacentFetchAndToolbarRefreshTest({
      repoId: 'repo-w3b-r7-microtask-fetch-refresh-late-broadcast',
      oidSeed: 1291,
      adjacentMode: 'adjacent_microtasks',
      broadcastMode: 'late_after_both_return',
    });
  });

  it('W3B-R1-P1-05 (Round 7 残余 B-3)：Fetch 与工具栏 Refresh 同步紧邻完成·广播精准插入快照交接期间，零多余引用树淘汰（总计严格 2 次）且稳定解锁', async () => {
    await runAdjacentFetchAndToolbarRefreshTest({
      repoId: 'repo-w3b-r7-adjacent-fetch-refresh-handoff-broadcast',
      oidSeed: 1301,
      adjacentMode: 'same_turn',
      broadcastMode: 'during_handoff',
    });
  });

  it('W3B-R1-P1-05 (Round 7 残余 B-3b)：handleRefreshRepo 返回后、handleIncomingSnapshot 消费前的微任务交接窗口插入同批次广播，零多余引用树淘汰（总计严格 2 次）且稳定解锁', async () => {
    await runAdjacentFetchAndToolbarRefreshTest({
      repoId: 'repo-w3b-r7-after-return-before-incoming-handoff-broadcast',
      oidSeed: 1305,
      adjacentMode: 'same_turn',
      broadcastMode: 'after_return_before_incoming',
    });
  });

  it('W3B-R1-P1-05 (Round 7 残余 B-4)：Fetch 与工具栏 Refresh 同步紧邻完成·无广播，交接窗口接收旧 Fetch 落库版本并稳定解锁（引用树严格 2 次）', async () => {
    await runAdjacentFetchAndToolbarRefreshTest({
      repoId: 'repo-w3b-r7-adjacent-fetch-refresh-no-broadcast',
      oidSeed: 1311,
      adjacentMode: 'same_turn',
      broadcastMode: 'none',
    });
  });

  it('W3B-R1-P1-05 (Round 7 残余 B-5 负向护栏)：交接期间旧 Fetch 推进至更高版本 v63 而工具栏返回旧版 v62 时，严格守住版本配对绝不误解锁', async () => {
    await runAdjacentFetchAndToolbarRefreshTest({
      repoId: 'repo-w3b-r7-adjacent-fetch-v63-refresh-v62-stays-locked',
      oidSeed: 1321,
      adjacentMode: 'same_turn',
      broadcastMode: 'none',
      fetchAdvancesToV63: true,
    });
  });
});
