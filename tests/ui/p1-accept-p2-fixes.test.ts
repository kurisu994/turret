// 第一阶段桌面验收第 1、2 步 P2 观察项端到端 UI 回归测试（基于真实 App.svelte 内存 Svelte 渲染器）：
// 1. P2-A + P2-B：脏工作区覆盖拒绝 Checkout 时，工作区错误卡片展示「工作区改动保护」且绝不出现「未解决冲突」，Activity 仍准确记为「失败 1」；
// 2. P2-B：合并进入可恢复冲突中间态时，状态横幅接管冲突恢复，Activity 工具栏与抽屉展示琥珀色「冲突 1 / 冲突待解决 1」而非红色「失败 1」，并保留完整冲突说明与诊断输出；
// 3. P2-A 真实冲突对照：冲突态下工作区错误卡片收到真实 RepoConflict 仍保持原有冲突指引。

import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type CommandError,
  type NativeWindowBridge,
  type RepoSnapshot,
  type SyncStreamFrame,
  type WindowKind,
} from '$lib/ipc';
import type {
  BookmarkStoreSnapshot,
  FetchRequest,
  ListRefsRequest,
  PullRequest,
  PushRequest,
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
  return seed.toString(16).padStart(40, 'a');
}

function makeMockBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-p2-ui-app-data',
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
    repoId: 'repo-p2-ui',
    worktreePath: '/tmp/turret-p2-ui',
    gitDirPath: '/tmp/turret-p2-ui/.git',
    stateVersion: 5,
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
        repoPath: 'shared.txt',
        displayPath: 'shared.txt',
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
  };
}

function makeRefs(repoId: string, headOid: string): RefTreeSnapshot {
  return {
    repoId,
    stateVersion: 5,
    headRef: 'refs/heads/main',
    headOid,
    dirty: true,
    lastFetchTimestampMs: null,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: headOid,
        isHead: true,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
      {
        fullName: 'refs/heads/feature/overwrite',
        shortName: 'feature/overwrite',
        kind: 'LocalBranch',
        targetOid: makeOid(20),
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
      {
        fullName: 'refs/heads/feature/conflict',
        shortName: 'feature/conflict',
        kind: 'LocalBranch',
        targetOid: makeOid(30),
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: null,
      },
    ],
    remoteBranches: [],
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

describe('P2 观察项端到端 UI 回归（App.svelte）', () => {
  it('P2-A 脏工作区覆盖拒绝：工作区错误卡片文案与顶部通知口径一致、绝无“未解决冲突”，且 Activity 仍计为失败 1', async () => {
    const repoId = 'repo-p2a-dirty-checkout';
    const mainOid = makeOid(10);
    const currentSnap = makeSnapshot({
      repoId,
      worktreePath: `/tmp/${repoId}`,
      gitDirPath: `/tmp/${repoId}/.git`,
      stateVersion: 6,
      headOid: mainOid,
    });
    const currentRefs = makeRefs(repoId, mainOid);
    currentRefs.stateVersion = 6;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = readArgString(args, 'repoId');
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
            windowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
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
            canonicalWorktreePath: `/tmp/${repoId}`,
            canonicalGitDirPath: `/tmp/${repoId}/.git`,
            snapshot: structuredClone(currentSnap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(currentRefs));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(structuredClone(currentSnap));
        }
        if (command === IPC_COMMANDS.REPO_CHECKOUT_REF) {
          const err: CommandError = {
            code: 'RepoConflict',
            message:
              'git switch 因工作区或暂存区存在会被覆盖的本地改动而拒绝执行: error: Your local changes to the following files would be overwritten by checkout: shared.txt Please commit your changes or stash them before you switch branches. Aborting',
            retryable: false,
            details: {
              reason: 'local_changes_would_be_overwritten',
              diagnostic:
                'error: Your local changes to the following files would be overwritten by checkout: shared.txt',
            },
            latestStateVersion: 6,
          };
          throw err;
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
        throw new Error(`Unexpected IPC command: ${command}`);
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
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 右键 feature/overwrite -> Checkout，触发脏工作区覆盖保护拒绝
      const branchRow = host.findByTestId(
        root,
        'branches-tree-branch-feature/overwrite',
      )!;
      host.dispatchEvent(branchRow, 'contextmenu', { clientX: 80, clientY: 140 });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-checkout')!,
        'click',
      );
      await flushAsyncTicks(16);

      // 1. 顶部通知准确提示工作区改动保护，且解除办法不再建议“暂存”（P2-05）
      const noticeBar = host.findByTestId(root, 'shell-notice-bar')!;
      const noticeText = host.getTextContent(noticeBar);
      expect(noticeText).toContain('工作区改动保护（操作被拒绝）');
      expect(noticeText).toContain(
        '请先提交相关改动，或将改动安全保存到其他位置后重试。',
      );
      expect(noticeText).not.toContain('暂存');

      // 2. 工作区错误卡片不得出现“未解决冲突”，且标题/标签/指引与顶部通知口径一致
      const errorCard = host.findByTestId(root, 'status-banner-error')!;
      expect(errorCard).not.toBeNull();
      expect(errorCard.getAttribute('data-error-code')).toBe('RepoConflict');
      expect(errorCard.getAttribute('data-error-kind')).toBe(
        'local_changes_overwritten',
      );
      expect(
        host.getTextContent(host.findByTestId(root, 'status-banner-error-title')!).trim(),
      ).toBe('工作区改动保护（操作被拒绝）');
      expect(
        host.getTextContent(host.findByTestId(root, 'status-banner-error-code')!).trim(),
      ).toBe('本地改动保护');
      const guidanceText = host.getTextContent(
        host.findByTestId(root, 'status-banner-error-guidance')!,
      );
      expect(guidanceText).toContain('原有改动已完整保留');
      expect(guidanceText).toContain(
        '请先提交相关改动，或将改动安全保存到其他位置后重试。',
      );
      expect(guidanceText).not.toContain('暂存');
      const cardText = host.getTextContent(errorCard);
      expect(cardText).not.toContain('未解决冲突');

      // 3. 脏工作区覆盖拒绝不是可恢复冲突中间态，Activity 工具栏徽标必须记为红色“失败 1”而非“冲突”
      const failedBadge = host.findByTestId(root, 'toolbar-activity-failed-badge');
      expect(failedBadge).not.toBeNull();
      expect(host.getTextContent(failedBadge!)).toContain('失败 1');
      expect(host.findByTestId(root, 'toolbar-activity-conflict-badge')).toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('P2-B 合并进入可恢复冲突中间态：Activity 徽标显示冲突待解决且不计入失败，并保留冲突说明与终端输出', async () => {
    const repoId = 'repo-p2b-merge-conflict';
    const mainOid = makeOid(40);
    let currentSnap = makeSnapshot({
      repoId,
      worktreePath: `/tmp/${repoId}`,
      gitDirPath: `/tmp/${repoId}/.git`,
      stateVersion: 10,
      headOid: mainOid,
      files: [],
    });
    const currentRefs = makeRefs(repoId, mainOid);
    currentRefs.stateVersion = 10;

    setIpcTransportAdapter({
      async invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
        if (command === IPC_COMMANDS.APP_BOOTSTRAP) {
          return asIpcResult<T>(makeMockBootstrap());
        }
        if (command === IPC_COMMANDS.LAYOUT_LOAD) {
          const reqRepoId = readArgString(args, 'repoId');
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
            windowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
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
            canonicalWorktreePath: `/tmp/${repoId}`,
            canonicalGitDirPath: `/tmp/${repoId}/.git`,
            snapshot: structuredClone(currentSnap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(currentRefs));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(structuredClone(currentSnap));
        }
        if (command === IPC_COMMANDS.REPO_MERGE_BRANCH) {
          currentSnap = makeSnapshot({
            repoId,
            worktreePath: `/tmp/${repoId}`,
            gitDirPath: `/tmp/${repoId}/.git`,
            stateVersion: 11,
            indexVersion: 3,
            headOid: mainOid,
            operationKind: 'Merging',
            conflictCount: 1,
            conflictedPaths: ['shared.txt'],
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
          });
          currentRefs.stateVersion = 11;
          const conflictErr: CommandError = {
            code: 'RepoConflict',
            message:
              'git merge 进入冲突状态：Auto-merging shared.txt\nCONFLICT (content): Merge conflict in shared.txt',
            retryable: false,
            details: {
              reason: 'merge_conflict',
              operationKind: 'Merging',
              conflictCount: 1,
              conflictedPaths: ['shared.txt'],
              diagnostic:
                'Auto-merging shared.txt\nCONFLICT (content): Merge conflict in shared.txt\nAutomatic merge failed; fix conflicts and then commit the result.',
            },
            latestStateVersion: 11,
          };
          throw conflictErr;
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
        throw new Error(`Unexpected IPC command: ${command}`);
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
      await openRepoThroughToolbar(host, root, `/tmp/${repoId}`);

      // 右键 feature/conflict -> Merge into current -> 确认合并，触发可恢复冲突中间态
      const conflictBranchRow = host.findByTestId(
        root,
        'branches-tree-branch-feature/conflict',
      )!;
      host.dispatchEvent(conflictBranchRow, 'contextmenu', {
        clientX: 80,
        clientY: 160,
      });
      flushSync();
      host.dispatchEvent(
        host.findByTestId(root, 'branch-context-action-merge_into_current')!,
        'click',
      );
      await flushAsyncTicks(8);
      host.dispatchEvent(host.findByTestId(root, 'branch-op-dialog-form')!, 'submit');
      await flushAsyncTicks(18);

      // 1. 冲突恢复横幅接管，不渲染误导性红色失败错误卡片
      expect(host.findByTestId(root, 'status-banner-operation')).not.toBeNull();
      expect(host.findByTestId(root, 'status-banner-error')).toBeNull();

      // 2. 顶栏 Activity 开关绝不显示红色“失败 1”，而是琥珀色“冲突 1”
      expect(host.findByTestId(root, 'toolbar-activity-failed-badge')).toBeNull();
      const conflictBadge = host.findByTestId(root, 'toolbar-activity-conflict-badge');
      expect(conflictBadge).not.toBeNull();
      expect(host.getTextContent(conflictBadge!)).toContain('冲突 1');

      // 3. 展开 Activity 抽屉核对：failedCount=0、conflictCount=1、保留完整冲突说明与终端输出
      host.dispatchEvent(
        host.findByTestId(root, 'toolbar-activity-toggle')!,
        'click',
      );
      flushSync();
      const panel = host.findByTestId(root, 'activity-panel')!;
      expect(panel.getAttribute('data-failed-count')).toBe('0');
      expect(panel.getAttribute('data-conflict-count')).toBe('1');
      expect(
        host.getTextContent(host.findByTestId(root, 'activity-summary-badge')!),
      ).toContain('冲突待解决 1');
      expect(
        host.getTextContent(host.findByTestId(root, 'activity-detail-status')!).trim(),
      ).toBe('冲突待解决');
      expect(
        host.getTextContent(host.findByTestId(root, 'activity-error-summary')!),
      ).toContain('CONFLICT (content): Merge conflict in shared.txt');
      expect(
        host.getTextContent(host.findByTestId(root, 'activity-log-viewport')!),
      ).toContain('Automatic merge failed');

      // 4. 真实冲突对照：当冲突态快照下 repoStore.lastError 存在真实 RepoConflict 时，错误卡片仍保持原冲突指引
      repoStore.setError(
        {
          code: 'RepoConflict',
          message: 'cannot commit while unmerged paths exist',
          retryable: false,
          details: { reason: 'conflict' },
        },
        { repoId, source: 'commit' },
      );
      flushSync();
      const realConflictCard = host.findByTestId(root, 'status-banner-error')!;
      expect(realConflictCard.getAttribute('data-error-kind')).toBe('conflict');
      expect(
        host.getTextContent(host.findByTestId(root, 'status-banner-error-code')!).trim(),
      ).toBe('RepoConflict');
      expect(
        host.getTextContent(
          host.findByTestId(root, 'status-banner-error-guidance')!,
        ),
      ).toContain('工作区仍存在未解决冲突，请先完成冲突解决并暂存。');

      // 5. P2-01 端到端回归：点击 Abort 中止合并恢复为干净态 -> Activity 历史冲突记录与诊断仍在，但当前待解决计数归零且徽标恢复空闲
      currentSnap = makeSnapshot({
        repoId,
        worktreePath: `/tmp/${repoId}`,
        gitDirPath: `/tmp/${repoId}/.git`,
        stateVersion: 12,
        indexVersion: 4,
        headOid: mainOid,
        operationKind: 'None',
        conflictCount: 0,
        conflictedPaths: [],
        files: [],
      });
      currentRefs.stateVersion = 12;
      host.dispatchEvent(
        host.findByTestId(root, 'status-banner-action-abort')!,
        'click',
      );
      await flushAsyncTicks(18);

      expect(host.findByTestId(root, 'status-banner-operation')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-activity-conflict-badge')).toBeNull();
      expect(host.findByTestId(root, 'toolbar-activity-failed-badge')).toBeNull();
      const panelAfterAbort = host.findByTestId(root, 'activity-panel')!;
      expect(panelAfterAbort.getAttribute('data-conflict-count')).toBe('0');
      expect(panelAfterAbort.getAttribute('data-failed-count')).toBe('0');
      expect(
        host.getTextContent(host.findByTestId(root, 'activity-summary-badge')!).trim(),
      ).toBe('空闲');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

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

function makeTrackedRefs(
  repoId: string,
  headOid: string,
  stateVersion: number,
): RefTreeSnapshot {
  return {
    repoId,
    stateVersion,
    headRef: 'refs/heads/main',
    headOid,
    dirty: false,
    lastFetchTimestampMs: null,
    localBranches: [
      {
        fullName: 'refs/heads/main',
        shortName: 'main',
        kind: 'LocalBranch',
        targetOid: headOid,
        isHead: true,
        upstreamFullName: 'refs/remotes/origin/main',
        aheadBehind: { ahead: 1, behind: 1, diverged: true },
        remoteName: 'origin',
      },
    ],
    remoteBranches: [
      {
        fullName: 'refs/remotes/origin/main',
        shortName: 'origin/main',
        kind: 'RemoteBranch',
        targetOid: makeOid(90),
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: 'origin',
      },
    ],
    tags: [],
  };
}

describe('R2-P1-01：外置同步反馈跨仓与跨代次隔离回归（App.svelte）', () => {
  type CrossRepoCase = {
    name: string;
    repoAAction: 'fetch' | 'pull' | 'push';
    repoBAction: 'fetch' | 'pull';
    repoAErrorText: string;
    repoBErrorText: string;
  };

  const crossRepoCases: readonly CrossRepoCase[] = [
    {
      name: '路径 1：A 仓挂起 Fetch → 切 B 仓执行 Pull 失败 → A 仓 Fetch 迟到失败，B 仓不受污染且关闭不误清 B 仓错误',
      repoAAction: 'fetch',
      repoBAction: 'pull',
      repoAErrorText: 'ONLY_A_LATE_FETCH_ERR',
      repoBErrorText: 'ONLY_B_PULL_ERR',
    },
    {
      name: '路径 2：A 仓挂起 Pull → 切 B 仓执行 Fetch 失败 → A 仓 Pull 迟到失败，B 仓不受污染且关闭不误清 B 仓错误',
      repoAAction: 'pull',
      repoBAction: 'fetch',
      repoAErrorText: 'ONLY_A_LATE_PULL_ERR',
      repoBErrorText: 'ONLY_B_FETCH_ERR',
    },
    {
      name: '路径 3：A 仓挂起 Push → 切 B 仓执行 Fetch 失败 → A 仓 Push 迟到失败，B 仓不出现 A 仓 Push 错误且关闭不误清 B 仓错误',
      repoAAction: 'push',
      repoBAction: 'fetch',
      repoAErrorText: 'ONLY_A_LATE_PUSH_ERR',
      repoBErrorText: 'ONLY_B_FETCH_ERR',
    },
  ];

  for (const tc of crossRepoCases) {
    it(tc.name, async () => {
      const repoA = `repo-r2p1-a-${tc.repoAAction}`;
      const repoB = `repo-r2p1-b-${tc.repoAAction}`;
      const pathA = `/tmp/${repoA}`;
      const pathB = `/tmp/${repoB}`;
      const oidA = makeOid(101);
      const oidB = makeOid(202);

      const snapA = makeSnapshot({
        repoId: repoA,
        worktreePath: pathA,
        gitDirPath: `${pathA}/.git`,
        stateVersion: 10,
        indexVersion: 1,
        headOid: oidA,
        files: [],
      });
      const snapB = makeSnapshot({
        repoId: repoB,
        worktreePath: pathB,
        gitDirPath: `${pathB}/.git`,
        stateVersion: 20,
        indexVersion: 1,
        headOid: oidB,
        files: [],
      });
      const refsA = makeTrackedRefs(repoA, oidA, 10);
      const refsB = makeTrackedRefs(repoB, oidB, 20);

      const pendingRepoAOp = createDeferred<SyncOperationResponse>();
      let repoADispatched = false;
      let repoBFailCount = 0;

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
            const reqRepoId = readArgString(args, 'repoId');
            const rawKind = readArgString(args, 'windowKind');
            const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
            return asIpcResult<T>({
              ...structuredClone(DEFAULT_MAIN_LAYOUT),
              repoId: reqRepoId,
              windowKind,
            });
          }
          if (command === IPC_COMMANDS.LAYOUT_SAVE) {
            return asIpcResult<T>(undefined);
          }
          if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
            return asIpcResult<T>(makeEmptyBookmarks());
          }
          if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
            const req = readRequestArg<WindowFocusRequest>(args);
            const isB = req.path === pathB;
            const targetSnap = isB ? snapB : snapA;
            return asIpcResult<T>({
              outcome: 'OpenedNew',
              windowLabel: req.preferredWindowLabel ?? 'main',
              repoId: targetSnap.repoId,
              canonicalWorktreePath: targetSnap.worktreePath,
              canonicalGitDirPath: targetSnap.gitDirPath,
              snapshot: structuredClone(targetSnap),
            } satisfies WindowFocusResponse);
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            const req = readRequestArg<ListRefsRequest>(args);
            return asIpcResult<T>(
              structuredClone(req.repoId === repoB ? refsB : refsA),
            );
          }
          if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
            const reqRepoId = readArgString(args, 'repoId');
            return asIpcResult<T>(
              structuredClone(reqRepoId === repoB ? snapB : snapA),
            );
          }
          if (command === IPC_COMMANDS.REPO_FETCH) {
            const req = readRequestArg<FetchRequest>(args);
            if (req.repoId === repoA) {
              repoADispatched = true;
              return asIpcResult<T>(await pendingRepoAOp.promise);
            }
            repoBFailCount += 1;
            const errB: CommandError = {
              code: 'GitCliFailed',
              message: tc.repoBErrorText,
              retryable: true,
              details: null,
            };
            throw errB;
          }
          if (command === IPC_COMMANDS.REPO_PULL) {
            const req = readRequestArg<PullRequest>(args);
            if (req.repoId === repoA) {
              repoADispatched = true;
              return asIpcResult<T>(await pendingRepoAOp.promise);
            }
            repoBFailCount += 1;
            const errB: CommandError = {
              code: 'GitCliFailed',
              message: tc.repoBErrorText,
              retryable: true,
              details: null,
            };
            throw errB;
          }
          if (command === IPC_COMMANDS.REPO_PUSH) {
            const req = readRequestArg<PushRequest>(args);
            if (req.repoId === repoA) {
              repoADispatched = true;
              return asIpcResult<T>(await pendingRepoAOp.promise);
            }
            throw new Error(`Unexpected repoB push in case ${tc.name}`);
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
          throw new Error(`Unexpected IPC command: ${command}`);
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

        // 1. 打开 A 仓并触发挂起同步操作
        await openRepoThroughToolbar(host, root, pathA);
        expect(repoStore.activeRepoId).toBe(repoA);

        const repoABtnTestId =
          tc.repoAAction === 'fetch'
            ? 'sync-fetch-btn'
            : tc.repoAAction === 'pull'
              ? 'sync-pull-btn'
              : 'toolbar-push-btn';
        await sleepMs(95);
        host.dispatchEvent(host.findByTestId(root, repoABtnTestId)!, 'click');
        await flushAsyncTicks(12);
        expect(repoADispatched).toBe(true);

        // 2. 在 A 仓操作尚未返回时切到 B 仓，并触发 B 仓同步失败
        await openRepoThroughToolbar(host, root, pathB);
        expect(repoStore.activeRepoId).toBe(repoB);

        const repoBBtnTestId =
          tc.repoBAction === 'pull' ? 'sync-pull-btn' : 'sync-fetch-btn';
        await sleepMs(95);
        host.dispatchEvent(host.findByTestId(root, repoBBtnTestId)!, 'click');
        await flushAsyncTicks(16);
        expect(repoBFailCount).toBe(1);

        const syncBannerBeforeLateA = host.findByTestId(root, 'sync-error-banner');
        expect(syncBannerBeforeLateA).not.toBeNull();
        expect(host.getTextContent(syncBannerBeforeLateA!)).toContain(
          tc.repoBErrorText,
        );
        expect(repoStore.lastError?.message).toContain(tc.repoBErrorText);

        // 3. A 仓挂起操作迟到失败：绝不得污染 B 仓反馈条，也不得改写 B 仓 repoStore.lastError
        const lateErrA: CommandError = {
          code: 'AuthFailed',
          message: tc.repoAErrorText,
          retryable: false,
          details: null,
        };
        pendingRepoAOp.reject(lateErrA);
        await flushAsyncTicks(18);

        const syncBannerAfterLateA = host.findByTestId(root, 'sync-error-banner');
        expect(syncBannerAfterLateA).not.toBeNull();
        const syncBannerText = host.getTextContent(syncBannerAfterLateA!);
        expect(syncBannerText).toContain(tc.repoBErrorText);
        expect(syncBannerText).not.toContain(tc.repoAErrorText);
        expect(host.findByTestId(root, 'push-error-banner')).toBeNull();
        expect(repoStore.lastError?.message).toBe(tc.repoBErrorText);

        // 4. 若当前 B 仓的 repoStore.lastError 已属于另一条同步错误，点击旧错误条关闭按钮绝不误清 B 仓 repoStore.lastError
        const protectedRepoBErr: CommandError = {
          code: 'GitCliFailed',
          message: 'ONLY_B_PROTECTED_ERROR',
          retryable: false,
          details: null,
        };
        repoStore.setError(protectedRepoBErr, { repoId: repoB, source: 'sync' });
        flushSync();

        const dismissBtn = host.findByTestId(root, 'sync-error-dismiss');
        expect(dismissBtn).not.toBeNull();
        host.dispatchEvent(dismissBtn!, 'click');
        await flushAsyncTicks(8);
        expect(host.findByTestId(root, 'sync-error-banner')).toBeNull();
        expect(repoStore.lastError?.message).toBe('ONLY_B_PROTECTED_ERROR');

        // 5. 正常关闭校验：B 仓再次执行同步失败后点击自身的关闭按钮，能够正常关闭并清零归属该反馈条的 sync 错误
        await sleepMs(95);
        host.dispatchEvent(host.findByTestId(root, repoBBtnTestId)!, 'click');
        await flushAsyncTicks(16);
        expect(repoBFailCount).toBe(2);
        expect(repoStore.lastError?.message).toBe(tc.repoBErrorText);
        const ownDismissBtn = host.findByTestId(root, 'sync-error-dismiss');
        expect(ownDismissBtn).not.toBeNull();
        host.dispatchEvent(ownDismissBtn!, 'click');
        await flushAsyncTicks(8);
        expect(host.findByTestId(root, 'sync-error-banner')).toBeNull();
        expect(repoStore.lastError).toBeNull();
      } finally {
        if (mounted !== null) {
          await unmount(mounted);
        }
        restoreGlobals();
      }
    });
  }

  it('A → B → A 回到同名仓库但选择代次已变：旧代次 A 仓 Fetch 迟到失败不得写入新代次外置反馈条', async () => {
    const repoA = 'repo-r2p1-reenter-a';
    const repoB = 'repo-r2p1-reenter-b';
    const pathA = `/tmp/${repoA}`;
    const pathB = `/tmp/${repoB}`;
    const oidA = makeOid(301);
    const oidB = makeOid(302);

    const snapA = makeSnapshot({
      repoId: repoA,
      worktreePath: pathA,
      gitDirPath: `${pathA}/.git`,
      stateVersion: 30,
      indexVersion: 1,
      headOid: oidA,
      files: [],
    });
    const snapB = makeSnapshot({
      repoId: repoB,
      worktreePath: pathB,
      gitDirPath: `${pathB}/.git`,
      stateVersion: 40,
      indexVersion: 1,
      headOid: oidB,
      files: [],
    });
    const refsA = makeTrackedRefs(repoA, oidA, 30);
    const refsB = makeTrackedRefs(repoB, oidB, 40);

    const pendingGen1Fetch = createDeferred<SyncOperationResponse>();
    let fetchCount = 0;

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
          const reqRepoId = readArgString(args, 'repoId');
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
            windowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const isB = req.path === pathB;
          const targetSnap = isB ? snapB : snapA;
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: targetSnap.repoId,
            canonicalWorktreePath: targetSnap.worktreePath,
            canonicalGitDirPath: targetSnap.gitDirPath,
            snapshot: structuredClone(targetSnap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<ListRefsRequest>(args);
          return asIpcResult<T>(
            structuredClone(req.repoId === repoB ? refsB : refsA),
          );
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          const reqRepoId = readArgString(args, 'repoId');
          return asIpcResult<T>(
            structuredClone(reqRepoId === repoB ? snapB : snapA),
          );
        }
        if (command === IPC_COMMANDS.REPO_FETCH) {
          fetchCount += 1;
          return asIpcResult<T>(await pendingGen1Fetch.promise);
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
        throw new Error(`Unexpected IPC command: ${command}`);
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

      // 1. 打开 A 仓（代次 G1）并挂起 Fetch
      await openRepoThroughToolbar(host, root, pathA);
      expect(repoStore.activeRepoId).toBe(repoA);
      const genA1 = repoStore.selectionGeneration;

      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(fetchCount).toBe(1);

      // 2. 切到 B 仓，再切回同名仓 A（代次 G3 > G1）
      await openRepoThroughToolbar(host, root, pathB);
      expect(repoStore.activeRepoId).toBe(repoB);
      await openRepoThroughToolbar(host, root, pathA);
      expect(repoStore.activeRepoId).toBe(repoA);
      expect(repoStore.selectionGeneration).toBeGreaterThan(genA1);

      // 3. 旧代次 A(G1) Fetch 迟到失败：不得写入新代次 A(G3) 的外置错误条或 repoStore.lastError
      pendingGen1Fetch.reject({
        code: 'AuthFailed',
        message: 'STALE_GEN_A_FETCH_ERR',
        retryable: false,
        details: null,
      } satisfies CommandError);
      await flushAsyncTicks(18);

      expect(host.findByTestId(root, 'sync-error-banner')).toBeNull();
      expect(repoStore.lastError).toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('R2-P1-01 r2c：快捷键跨仓、回切底栏、回切进度取消与同文案错误身份隔离回归（App.svelte）', () => {
  type ShortcutCrossRepoCase = {
    name: string;
    repoAAction: 'fetch' | 'pull' | 'push';
    shortcutInit: { key: string; code: string; metaKey: boolean; altKey?: boolean; shiftKey?: boolean };
    repoBAction: 'fetch' | 'pull';
    repoAErrorText: string;
    repoBErrorText: string;
  };

  const shortcutCrossRepoCases: readonly ShortcutCrossRepoCase[] = [
    {
      name: '路径 1a：A 仓 Cmd+Alt+F 挂起 Fetch → 切 B 仓 Pull 失败 → A 迟到失败，toolbar-error-banner 绝不显示 A 错误且 B 错误完整保留',
      repoAAction: 'fetch',
      shortcutInit: { key: 'f', code: 'KeyF', metaKey: true, altKey: true },
      repoBAction: 'pull',
      repoAErrorText: '甲仓快捷键获取远端迟到失败',
      repoBErrorText: '乙仓按钮拉取整合失败',
    },
    {
      name: '路径 1b：A 仓 Cmd+Shift+L 挂起 Pull → 切 B 仓 Fetch 失败 → A 迟到失败，toolbar-error-banner 绝不显示 A 错误且 B 错误完整保留',
      repoAAction: 'pull',
      shortcutInit: { key: 'l', code: 'KeyL', metaKey: true, shiftKey: true },
      repoBAction: 'fetch',
      repoAErrorText: '甲仓快捷键拉取整合迟到失败',
      repoBErrorText: '乙仓按钮获取远端失败',
    },
    {
      name: '路径 1c：A 仓 Cmd+Shift+P 挂起 Push → 切 B 仓 Fetch 失败 → A 迟到失败，toolbar-error-banner 绝不显示 A 错误且 B 错误完整保留',
      repoAAction: 'push',
      shortcutInit: { key: 'p', code: 'KeyP', metaKey: true, shiftKey: true },
      repoBAction: 'fetch',
      repoAErrorText: '甲仓快捷键推送分支迟到失败',
      repoBErrorText: '乙仓按钮获取远端失败',
    },
  ];

  for (const tc of shortcutCrossRepoCases) {
    it(tc.name, async () => {
      const repoA = `repo-r2c-kb-a-${tc.repoAAction}`;
      const repoB = `repo-r2c-kb-b-${tc.repoAAction}`;
      const pathA = `/tmp/${repoA}`;
      const pathB = `/tmp/${repoB}`;
      const oidA = makeOid(401);
      const oidB = makeOid(402);

      const snapA = makeSnapshot({
        repoId: repoA,
        worktreePath: pathA,
        gitDirPath: `${pathA}/.git`,
        stateVersion: 11,
        indexVersion: 1,
        headOid: oidA,
        files: [],
      });
      const snapB = makeSnapshot({
        repoId: repoB,
        worktreePath: pathB,
        gitDirPath: `${pathB}/.git`,
        stateVersion: 21,
        indexVersion: 1,
        headOid: oidB,
        files: [],
      });
      const refsA = makeTrackedRefs(repoA, oidA, 11);
      const refsB = makeTrackedRefs(repoB, oidB, 21);

      const pendingRepoAOp = createDeferred<SyncOperationResponse>();
      let repoAOpId: string | null = null;
      let repoBOpId: string | null = null;
      let repoBFailCount = 0;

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
            const reqRepoId = readArgString(args, 'repoId');
            const rawKind = readArgString(args, 'windowKind');
            const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
            return asIpcResult<T>({
              ...structuredClone(DEFAULT_MAIN_LAYOUT),
              repoId: reqRepoId,
              windowKind,
            });
          }
          if (command === IPC_COMMANDS.LAYOUT_SAVE) {
            return asIpcResult<T>(undefined);
          }
          if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
            return asIpcResult<T>(makeEmptyBookmarks());
          }
          if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
            const req = readRequestArg<WindowFocusRequest>(args);
            const isB = req.path === pathB;
            const targetSnap = isB ? snapB : snapA;
            return asIpcResult<T>({
              outcome: 'OpenedNew',
              windowLabel: req.preferredWindowLabel ?? 'main',
              repoId: targetSnap.repoId,
              canonicalWorktreePath: targetSnap.worktreePath,
              canonicalGitDirPath: targetSnap.gitDirPath,
              snapshot: structuredClone(targetSnap),
            } satisfies WindowFocusResponse);
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            const req = readRequestArg<ListRefsRequest>(args);
            return asIpcResult<T>(structuredClone(req.repoId === repoB ? refsB : refsA));
          }
          if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
            const reqRepoId = readArgString(args, 'repoId');
            return asIpcResult<T>(structuredClone(reqRepoId === repoB ? snapB : snapA));
          }
          if (command === IPC_COMMANDS.REPO_FETCH) {
            const req = readRequestArg<FetchRequest>(args);
            if (req.repoId === repoA) {
              repoAOpId = req.operationId ?? 'op-a-fetch';
              return asIpcResult<T>(await pendingRepoAOp.promise);
            }
            repoBFailCount += 1;
            repoBOpId = req.operationId ?? 'op-b-fetch';
            throw {
              code: 'GitCliFailed',
              message: tc.repoBErrorText,
              retryable: true,
              details: null,
              operationId: repoBOpId,
            } satisfies CommandError;
          }
          if (command === IPC_COMMANDS.REPO_PULL) {
            const req = readRequestArg<PullRequest>(args);
            if (req.repoId === repoA) {
              repoAOpId = req.operationId ?? 'op-a-pull';
              return asIpcResult<T>(await pendingRepoAOp.promise);
            }
            repoBFailCount += 1;
            repoBOpId = req.operationId ?? 'op-b-pull';
            throw {
              code: 'GitCliFailed',
              message: tc.repoBErrorText,
              retryable: true,
              details: null,
              operationId: repoBOpId,
            } satisfies CommandError;
          }
          if (command === IPC_COMMANDS.REPO_PUSH) {
            const req = readRequestArg<PushRequest>(args);
            if (req.repoId === repoA) {
              repoAOpId = req.operationId ?? 'op-a-push';
              return asIpcResult<T>(await pendingRepoAOp.promise);
            }
            throw new Error(`未预期的乙仓推送调用：${tc.name}`);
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

        // 1. 打开 A 仓并通过窗口快捷键发起同步操作并挂起
        await openRepoThroughToolbar(host, root, pathA);
        expect(repoStore.activeRepoId).toBe(repoA);
        await sleepMs(95);
        host.dispatchWindowEvent('keydown', createMockKeyboardEvent(tc.shortcutInit));
        await flushAsyncTicks(14);
        expect(repoAOpId).not.toBeNull();

        // 2. 切到 B 仓并触发 B 仓同步失败
        await openRepoThroughToolbar(host, root, pathB);
        expect(repoStore.activeRepoId).toBe(repoB);
        const repoBBtnTestId = tc.repoBAction === 'pull' ? 'sync-pull-btn' : 'sync-fetch-btn';
        await sleepMs(95);
        host.dispatchEvent(host.findByTestId(root, repoBBtnTestId)!, 'click');
        await flushAsyncTicks(16);
        expect(repoBFailCount).toBe(1);
        expect(repoBOpId).not.toBeNull();
        expect(repoBOpId).not.toBe(repoAOpId);

        // 3. A 仓快捷键操作携带不同 operationId 迟到失败
        pendingRepoAOp.reject({
          code: 'AuthFailed',
          message: tc.repoAErrorText,
          retryable: false,
          details: null,
          operationId: repoAOpId!,
        } satisfies CommandError);
        await flushAsyncTicks(18);

        // 绝不得在 B 仓通用工具栏错误条显示 A 仓错误
        const toolbarErrorBanner = host.findByTestId(root, 'toolbar-error-banner');
        expect(
          toolbarErrorBanner === null ? null : host.getTextContent(toolbarErrorBanner),
        ).toBeNull();

        // B 仓自身专属同步错误条与 repoStore.lastError 完整保留
        const syncBanner = host.findByTestId(root, 'sync-error-banner');
        expect(syncBanner).not.toBeNull();
        expect(host.getTextContent(syncBanner!)).toContain(tc.repoBErrorText);
        expect(host.getTextContent(syncBanner!)).not.toContain(tc.repoAErrorText);
        const pushBanner = host.findByTestId(root, 'push-error-banner');
        expect(pushBanner === null ? null : host.getTextContent(pushBanner)).toBeNull();
        expect(repoStore.lastError?.message).toBe(tc.repoBErrorText);

        // 4. 当前仓库自身通过快捷键触发同步失败，错误条正常显示并可正常关闭（不回归）
        await sleepMs(95);
        const currentRepoShortcut =
          tc.repoBAction === 'pull'
            ? { key: 'l', code: 'KeyL', metaKey: true, shiftKey: true }
            : { key: 'f', code: 'KeyF', metaKey: true, altKey: true };
        host.dispatchWindowEvent('keydown', createMockKeyboardEvent(currentRepoShortcut));
        await flushAsyncTicks(16);
        expect(repoBFailCount).toBe(2);
        const ownToolbarErrBanner = host.findByTestId(root, 'toolbar-error-banner');
        expect(ownToolbarErrBanner).not.toBeNull();
        expect(host.getTextContent(ownToolbarErrBanner!)).toContain(tc.repoBErrorText);
        host.dispatchEvent(host.findByTestId(root, 'toolbar-error-dismiss')!, 'click');
        await flushAsyncTicks(8);
        const dismissedToolbarBanner = host.findByTestId(root, 'toolbar-error-banner');
        expect(
          dismissedToolbarBanner === null ? null : host.getTextContent(dismissedToolbarBanner),
        ).toBeNull();
      } finally {
        if (mounted !== null) {
          await unmount(mounted);
        }
        restoreGlobals();
      }
    });
  }

  type ReenterActionCase = {
    action: 'fetch' | 'pull' | 'push';
    btnTestId: string;
    staleErrorText: string;
    currentGenErrorText: string;
  };

  const reenterCases: readonly ReenterActionCase[] = [
    {
      action: 'fetch',
      btnTestId: 'sync-fetch-btn',
      staleErrorText: '旧代次获取远端迟到错误',
      currentGenErrorText: '当前代次获取远端失败',
    },
    {
      action: 'pull',
      btnTestId: 'sync-pull-btn',
      staleErrorText: '旧代次拉取整合迟到错误',
      currentGenErrorText: '当前代次拉取整合失败',
    },
    {
      action: 'push',
      btnTestId: 'toolbar-push-btn',
      staleErrorText: '旧代次推送分支迟到错误',
      currentGenErrorText: '当前代次推送分支失败',
    },
  ];

  for (const tc of reenterCases) {
    it(`路径 2（${tc.action}）：A→B→A 回切后旧代次迟到失败不得进入底栏，且当前代次错误仍正常显示`, async () => {
      const repoA = `repo-r2c-status-a-${tc.action}`;
      const repoB = `repo-r2c-status-b-${tc.action}`;
      const pathA = `/tmp/${repoA}`;
      const pathB = `/tmp/${repoB}`;
      const oidA = makeOid(421);
      const oidB = makeOid(422);

      const snapA = makeSnapshot({
        repoId: repoA,
        worktreePath: pathA,
        gitDirPath: `${pathA}/.git`,
        stateVersion: 12,
        indexVersion: 1,
        headOid: oidA,
        files: [],
      });
      const snapB = makeSnapshot({
        repoId: repoB,
        worktreePath: pathB,
        gitDirPath: `${pathB}/.git`,
        stateVersion: 22,
        indexVersion: 1,
        headOid: oidB,
        files: [],
      });
      const refsA = makeTrackedRefs(repoA, oidA, 12);
      const refsB = makeTrackedRefs(repoB, oidB, 22);

      const pendingGen1 = createDeferred<SyncOperationResponse>();
      let callCount = 0;
      let repoAVersion = 11;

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
            const reqRepoId = readArgString(args, 'repoId');
            const rawKind = readArgString(args, 'windowKind');
            const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
            return asIpcResult<T>({
              ...structuredClone(DEFAULT_MAIN_LAYOUT),
              repoId: reqRepoId,
              windowKind,
            });
          }
          if (command === IPC_COMMANDS.LAYOUT_SAVE) {
            return asIpcResult<T>(undefined);
          }
          if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
            return asIpcResult<T>(makeEmptyBookmarks());
          }
          if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
            const req = readRequestArg<WindowFocusRequest>(args);
            const isB = req.path === pathB;
            if (!isB) {
              repoAVersion += 1;
            }
            const targetSnap = isB
              ? snapB
              : { ...snapA, stateVersion: repoAVersion };
            return asIpcResult<T>({
              outcome: 'OpenedNew',
              windowLabel: req.preferredWindowLabel ?? 'main',
              repoId: targetSnap.repoId,
              canonicalWorktreePath: targetSnap.worktreePath,
              canonicalGitDirPath: targetSnap.gitDirPath,
              snapshot: structuredClone(targetSnap),
            } satisfies WindowFocusResponse);
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            const req = readRequestArg<ListRefsRequest>(args);
            return asIpcResult<T>(
              structuredClone(
                req.repoId === repoB
                  ? refsB
                  : { ...refsA, stateVersion: repoAVersion },
              ),
            );
          }
          if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
            const reqRepoId = readArgString(args, 'repoId');
            return asIpcResult<T>(
              structuredClone(
                reqRepoId === repoB
                  ? snapB
                  : { ...snapA, stateVersion: repoAVersion },
              ),
            );
          }
          if (
            command === IPC_COMMANDS.REPO_FETCH ||
            command === IPC_COMMANDS.REPO_PULL ||
            command === IPC_COMMANDS.REPO_PUSH
          ) {
            callCount += 1;
            if (callCount === 1) {
              return asIpcResult<T>(await pendingGen1.promise);
            }
            throw {
              code: 'GitCliFailed',
              message: tc.currentGenErrorText,
              retryable: true,
              details: null,
            } satisfies CommandError;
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

        // 1. A 仓 G1 发起同步并挂起
        await openRepoThroughToolbar(host, root, pathA);
        const genA1 = repoStore.selectionGeneration;
        await sleepMs(95);
        host.dispatchEvent(host.findByTestId(root, tc.btnTestId)!, 'click');
        await flushAsyncTicks(12);
        expect(callCount).toBe(1);

        // 2. 切 B 仓再回切 A 仓（G3 > G1）
        await openRepoThroughToolbar(host, root, pathB);
        await openRepoThroughToolbar(host, root, pathA);
        expect(repoStore.activeRepoId).toBe(repoA);
        expect(repoStore.selectionGeneration).toBeGreaterThan(genA1);

        // 3. G1 迟到失败：专属错误条、通用错误条、repoStore 与底栏均不得显示旧代次错误
        pendingGen1.reject({
          code: 'AuthFailed',
          message: tc.staleErrorText,
          retryable: false,
          details: null,
        } satisfies CommandError);
        await flushAsyncTicks(18);

        expect(host.findByTestId(root, 'sync-error-banner')).toBeNull();
        expect(host.findByTestId(root, 'push-error-banner')).toBeNull();
        expect(host.findByTestId(root, 'toolbar-error-banner')).toBeNull();
        expect(repoStore.lastError).toBeNull();

        const statusBadge = host.findByTestId(root, 'statusbar-tone-badge')!;
        const statusText = host.getTextContent(host.findByTestId(root, 'statusbar-status-text')!);
        expect(statusBadge.getAttribute('data-tone')).not.toBe('error');
        expect(statusText).not.toContain(tc.staleErrorText);

        // 历史 Activity 记录保留（底栏「查看活动」按钮可见）
        expect(host.findByTestId(root, 'statusbar-open-activity-btn')).not.toBeNull();

        // 4. 当前代次 G3 自身发起同步失败，底栏正常显示 G3 同步错误
        await sleepMs(95);
        host.dispatchEvent(host.findByTestId(root, tc.btnTestId)!, 'click');
        await flushAsyncTicks(16);
        expect(callCount).toBe(2);
        expect(
          host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone'),
        ).toBe('error');
        expect(
          host.getTextContent(host.findByTestId(root, 'statusbar-status-text')!),
        ).toContain(tc.currentGenErrorText);
      } finally {
        if (mounted !== null) {
          await unmount(mounted);
        }
        restoreGlobals();
      }
    });
  }

  for (const kind of ['fetch', 'push'] as const) {
    it(`路径 3（${kind}）：A→B→A 回切后不得显示旧代次进度与取消按钮，且迟到取消失败不得污染底栏`, async () => {
      const repoA = `repo-r2c-cancel-a-${kind}`;
      const repoB = `repo-r2c-cancel-b-${kind}`;
      const pathA = `/tmp/${repoA}`;
      const pathB = `/tmp/${repoB}`;
      const oidA = makeOid(441);
      const oidB = makeOid(442);

      const snapA = makeSnapshot({
        repoId: repoA,
        worktreePath: pathA,
        gitDirPath: `${pathA}/.git`,
        stateVersion: 13,
        indexVersion: 1,
        headOid: oidA,
        files: [],
      });
      const snapB = makeSnapshot({
        repoId: repoB,
        worktreePath: pathB,
        gitDirPath: `${pathB}/.git`,
        stateVersion: 23,
        indexVersion: 1,
        headOid: oidB,
        files: [],
      });
      const refsA = makeTrackedRefs(repoA, oidA, 13);
      const refsB = makeTrackedRefs(repoB, oidB, 23);

      const pendingGen1Op = createDeferred<SyncOperationResponse>();
      const pendingGen3Op = createDeferred<SyncOperationResponse>();
      const pendingGen1Cancel = createDeferred<null>();
      const cancelActionIds: string[] = [];
      let opSeq = 0;
      let gen1OpId: string | null = null;
      let gen3OpId: string | null = null;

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
            const reqRepoId = readArgString(args, 'repoId');
            const rawKind = readArgString(args, 'windowKind');
            const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
            return asIpcResult<T>({
              ...structuredClone(DEFAULT_MAIN_LAYOUT),
              repoId: reqRepoId,
              windowKind,
            });
          }
          if (command === IPC_COMMANDS.LAYOUT_SAVE) {
            return asIpcResult<T>(undefined);
          }
          if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
            return asIpcResult<T>(makeEmptyBookmarks());
          }
          if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
            const req = readRequestArg<WindowFocusRequest>(args);
            const isB = req.path === pathB;
            const targetSnap = isB ? snapB : snapA;
            return asIpcResult<T>({
              outcome: 'OpenedNew',
              windowLabel: req.preferredWindowLabel ?? 'main',
              repoId: targetSnap.repoId,
              canonicalWorktreePath: targetSnap.worktreePath,
              canonicalGitDirPath: targetSnap.gitDirPath,
              snapshot: structuredClone(targetSnap),
            } satisfies WindowFocusResponse);
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            const req = readRequestArg<ListRefsRequest>(args);
            return asIpcResult<T>(structuredClone(req.repoId === repoB ? refsB : refsA));
          }
          if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
            const reqRepoId = readArgString(args, 'repoId');
            return asIpcResult<T>(structuredClone(reqRepoId === repoB ? snapB : snapA));
          }
          if (command === IPC_COMMANDS.REPO_FETCH || command === IPC_COMMANDS.REPO_PUSH) {
            const req = readRequestArg<FetchRequest | PushRequest>(args);
            opSeq += 1;
            if (opSeq === 1) {
              gen1OpId = req.operationId ?? `op-g1-${kind}`;
              return asIpcResult<T>(await pendingGen1Op.promise);
            }
            gen3OpId = req.operationId ?? `op-g3-${kind}`;
            return asIpcResult<T>(await pendingGen3Op.promise);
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
            if (actionId.startsWith('operation.cancel:')) {
              cancelActionIds.push(actionId);
              if (gen1OpId !== null && actionId === `operation.cancel:${gen1OpId}`) {
                return asIpcResult<T>(await pendingGen1Cancel.promise);
              }
              return asIpcResult<T>(null);
            }
            return asIpcResult<T>(null);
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

        const triggerBtnId = kind === 'fetch' ? 'sync-fetch-btn' : 'toolbar-push-btn';
        const progressTestId = kind === 'fetch' ? 'sync-progress-region' : 'push-progress-region';
        const cancelBtnId = kind === 'fetch' ? 'sync-cancel-btn' : 'push-cancel-btn';

        // 1. A 仓 G1 发起挂起操作，确认当前代次正常显示进度与取消按钮
        await openRepoThroughToolbar(host, root, pathA);
        await sleepMs(95);
        host.dispatchEvent(host.findByTestId(root, triggerBtnId)!, 'click');
        await flushAsyncTicks(12);
        expect(gen1OpId).not.toBeNull();
        expect(host.findByTestId(root, progressTestId)).not.toBeNull();
        expect(host.findByTestId(root, cancelBtnId)).not.toBeNull();
        expect(host.findByTestId(root, 'statusbar-cancel-sync-btn')).not.toBeNull();

        // 2. 切 B 仓再回切 A 仓（G3）：不得再显示 G1 的进度与取消按钮
        await openRepoThroughToolbar(host, root, pathB);
        await openRepoThroughToolbar(host, root, pathA);
        expect(repoStore.activeRepoId).toBe(repoA);

        const staleProgressEl = host.findByTestId(root, progressTestId);
        expect(
          staleProgressEl === null ? null : host.getTextContent(staleProgressEl),
        ).toBeNull();
        const staleCancelBtn = host.findByTestId(root, cancelBtnId);
        expect(
          staleCancelBtn === null ? null : host.getTextContent(staleCancelBtn),
        ).toBeNull();
        const staleStatusbarCancelBtn = host.findByTestId(root, 'statusbar-cancel-sync-btn');
        expect(
          staleStatusbarCancelBtn === null
            ? null
            : host.getTextContent(staleStatusbarCancelBtn),
        ).toBeNull();
        expect(cancelActionIds).toHaveLength(0);

        // 3. 收口 G1 后，G3 发起自身操作并验证当前代次取消不回归
        pendingGen1Op.reject({
          code: 'Cancelled',
          message: '旧代次同步已结束',
          retryable: true,
          details: null,
        } satisfies CommandError);
        await flushAsyncTicks(16);

        await sleepMs(95);
        host.dispatchEvent(host.findByTestId(root, triggerBtnId)!, 'click');
        await flushAsyncTicks(12);
        expect(gen3OpId).not.toBeNull();
        expect(host.findByTestId(root, progressTestId)).not.toBeNull();
        const currentCancelBtn = host.findByTestId(root, cancelBtnId);
        expect(currentCancelBtn).not.toBeNull();
        host.dispatchEvent(currentCancelBtn!, 'click');
        await flushAsyncTicks(12);
        expect(cancelActionIds).toContain(`operation.cancel:${gen3OpId}`);

        pendingGen3Op.reject({
          code: 'Cancelled',
          message: '当前代次同步已取消',
          retryable: true,
          details: null,
        } satisfies CommandError);
        await flushAsyncTicks(16);
      } finally {
        if (mounted !== null) {
          await unmount(mounted);
        }
        restoreGlobals();
      }
    });
  }

  it('路径 3b：G1 已发出取消请求，回切 A(G3) 后取消失败才返回，绝不污染底栏或外置反馈条', async () => {
    const repoA = 'repo-r2c-late-cancel-a';
    const repoB = 'repo-r2c-late-cancel-b';
    const pathA = `/tmp/${repoA}`;
    const pathB = `/tmp/${repoB}`;
    const oidA = makeOid(451);
    const oidB = makeOid(452);

    const snapA = makeSnapshot({
      repoId: repoA,
      worktreePath: pathA,
      gitDirPath: `${pathA}/.git`,
      stateVersion: 14,
      indexVersion: 1,
      headOid: oidA,
      files: [],
    });
    const snapB = makeSnapshot({
      repoId: repoB,
      worktreePath: pathB,
      gitDirPath: `${pathB}/.git`,
      stateVersion: 24,
      indexVersion: 1,
      headOid: oidB,
      files: [],
    });
    const refsA = makeTrackedRefs(repoA, oidA, 14);
    const refsB = makeTrackedRefs(repoB, oidB, 24);

    const pendingGen1Fetch = createDeferred<SyncOperationResponse>();
    const pendingCancelDispatch = createDeferred<null>();
    let gen1OpId: string | null = null;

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
          const reqRepoId = readArgString(args, 'repoId');
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
            windowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
        }
        if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
          return asIpcResult<T>(makeEmptyBookmarks());
        }
        if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
          const req = readRequestArg<WindowFocusRequest>(args);
          const isB = req.path === pathB;
          const targetSnap = isB ? snapB : snapA;
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: targetSnap.repoId,
            canonicalWorktreePath: targetSnap.worktreePath,
            canonicalGitDirPath: targetSnap.gitDirPath,
            snapshot: structuredClone(targetSnap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          const req = readRequestArg<ListRefsRequest>(args);
          return asIpcResult<T>(structuredClone(req.repoId === repoB ? refsB : refsA));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          const reqRepoId = readArgString(args, 'repoId');
          return asIpcResult<T>(structuredClone(reqRepoId === repoB ? snapB : snapA));
        }
        if (command === IPC_COMMANDS.REPO_FETCH) {
          const req = readRequestArg<FetchRequest>(args);
          gen1OpId = req.operationId ?? 'op-g1-late-cancel';
          return asIpcResult<T>(await pendingGen1Fetch.promise);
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
          if (actionId.startsWith('operation.cancel:')) {
            return asIpcResult<T>(await pendingCancelDispatch.promise);
          }
          return asIpcResult<T>(null);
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

      // 1. A 仓 G1 发起 Fetch 并在 G1 发出取消请求（取消回执挂起）
      await openRepoThroughToolbar(host, root, pathA);
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(12);
      expect(gen1OpId).not.toBeNull();
      host.dispatchEvent(host.findByTestId(root, 'sync-cancel-btn')!, 'click');
      await flushAsyncTicks(8);

      // 2. 切 B 仓再切回 A 仓（G3）
      await openRepoThroughToolbar(host, root, pathB);
      await openRepoThroughToolbar(host, root, pathA);
      expect(repoStore.activeRepoId).toBe(repoA);

      // 3. G1 挂起的取消请求在 G3 失败返回：绝不得污染底栏或外置反馈条
      pendingCancelDispatch.reject({
        code: 'Internal',
        message: '旧代次取消回执迟到失败',
        retryable: true,
        details: null,
      } satisfies CommandError);
      await flushAsyncTicks(16);

      expect(host.findByTestId(root, 'sync-error-banner')).toBeNull();
      expect(
        host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone'),
      ).not.toBe('error');
      expect(
        host.getTextContent(host.findByTestId(root, 'statusbar-status-text')!),
      ).not.toContain('旧代次取消回执迟到失败');

      pendingGen1Fetch.reject({
        code: 'Cancelled',
        message: '旧代次结束',
        retryable: true,
        details: null,
      } satisfies CommandError);
      await flushAsyncTicks(12);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('路径 4：同 code+message 无 operationId 关闭旧错误条绝不误清最新错误，且新 Pull 失败后专属条优先展示最新错误', async () => {
    const repoId = 'repo-r2c-same-msg-err';
    const repoPath = `/tmp/${repoId}`;
    const oid = makeOid(461);
    const snap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 15,
      indexVersion: 1,
      headOid: oid,
      files: [],
    });
    const refs = makeTrackedRefs(repoId, oid, 15);

    let fetchCount = 0;
    let pullCount = 0;
    let pushCount = 0;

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
          const reqRepoId = readArgString(args, 'repoId');
          const rawKind = readArgString(args, 'windowKind');
          const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
          return asIpcResult<T>({
            ...structuredClone(DEFAULT_MAIN_LAYOUT),
            repoId: reqRepoId,
            windowKind,
          });
        }
        if (command === IPC_COMMANDS.LAYOUT_SAVE) {
          return asIpcResult<T>(undefined);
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
            snapshot: structuredClone(snap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(refs));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(structuredClone(snap));
        }
        if (command === IPC_COMMANDS.REPO_FETCH) {
          fetchCount += 1;
          if (fetchCount === 1) {
            throw {
              code: 'GitCliFailed',
              message: '旧获取远端错误文案',
              retryable: true,
              details: { stage: '旧获取' },
            } satisfies CommandError;
          }
          throw {
            code: 'GitCliFailed',
            message: '远端同步返回相同文案错误',
            retryable: true,
            details: { stage: '旧' },
          } satisfies CommandError;
        }
        if (command === IPC_COMMANDS.REPO_PULL) {
          pullCount += 1;
          if (pullCount === 1) {
            throw {
              code: 'GitCliFailed',
              message: '最新快捷键拉取错误文案',
              retryable: true,
              details: { stage: '新拉取' },
            } satisfies CommandError;
          }
          throw {
            code: 'GitCliFailed',
            message: '远端同步返回相同文案错误',
            retryable: true,
            details: { stage: '新' },
          } satisfies CommandError;
        }
        if (command === IPC_COMMANDS.REPO_PUSH) {
          pushCount += 1;
          throw {
            code: 'GitCliFailed',
            message: '远端同步返回相同文案错误',
            retryable: true,
            details: { stage: '旧推送' },
          } satisfies CommandError;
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
      expect(repoStore.activeRepoId).toBe(repoId);

      // 1. 按钮 Fetch 失败 → 快捷键 Pull 产生不同文案新错误，专属同步条必须优先显示最新 Pull 错误而非旧 Fetch 错误
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(fetchCount).toBe(1);
      expect(host.getTextContent(host.findByTestId(root, 'sync-error-banner')!)).toContain(
        '旧获取远端错误文案',
      );

      await sleepMs(95);
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: 'l', code: 'KeyL', metaKey: true, shiftKey: true }),
      );
      await flushAsyncTicks(14);
      expect(pullCount).toBe(1);
      const syncBannerAfterPull = host.findByTestId(root, 'sync-error-banner');
      expect(syncBannerAfterPull).not.toBeNull();
      expect(host.getTextContent(syncBannerAfterPull!)).toContain('最新快捷键拉取错误文案');
      expect(host.getTextContent(syncBannerAfterPull!)).not.toContain('旧获取远端错误文案');

      // 2. 按钮 Fetch 失败（同 code+message 无 operationId，details.stage === '旧'）后，
      //    repoStore.lastError 更换为另一条同 code+message 无 operationId、details.stage === '新' 的同步错误，
      //    点击旧 Fetch 错误条关闭按钮绝不得把 repoStore.lastError 清为 null
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'sync-fetch-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(fetchCount).toBe(2);

      repoStore.setError(
        {
          code: 'GitCliFailed',
          message: '远端同步返回相同文案错误',
          retryable: true,
          details: { stage: '新' },
        },
        { repoId, source: 'sync' },
      );
      flushSync();

      const syncDismissBtn = host.findByTestId(root, 'sync-error-dismiss');
      expect(syncDismissBtn).not.toBeNull();
      host.dispatchEvent(syncDismissBtn!, 'click');
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'sync-error-banner')).toBeNull();
      expect(repoStore.lastError).not.toBeNull();
      expect(Reflect.get(repoStore.lastError!.details as object, 'stage')).toBe('新');

      // 3. 按钮 Push 失败（同 code+message 无 operationId）后，快捷键 Pull 失败产生同 code+message 无 operationId 的新错误，
      //    点击仍显示的旧 Push 错误条关闭按钮绝不得把新 Pull 错误的 repoStore.lastError 清为 null
      await sleepMs(95);
      host.dispatchEvent(host.findByTestId(root, 'toolbar-push-btn')!, 'click');
      await flushAsyncTicks(14);
      expect(pushCount).toBe(1);
      expect(host.findByTestId(root, 'push-error-banner')).not.toBeNull();

      await sleepMs(95);
      host.dispatchWindowEvent(
        'keydown',
        createMockKeyboardEvent({ key: 'l', code: 'KeyL', metaKey: true, shiftKey: true }),
      );
      await flushAsyncTicks(14);
      expect(pullCount).toBe(2);
      expect(repoStore.lastError).not.toBeNull();
      expect(Reflect.get(repoStore.lastError!.details as object, 'stage')).toBe('新');

      const pushDismissBtn = host.findByTestId(root, 'push-error-dismiss');
      expect(pushDismissBtn).not.toBeNull();
      host.dispatchEvent(pushDismissBtn!, 'click');
      await flushAsyncTicks(10);
      expect(host.findByTestId(root, 'push-error-banner')).toBeNull();
      expect(repoStore.lastError).not.toBeNull();
      expect(Reflect.get(repoStore.lastError!.details as object, 'stage')).toBe('新');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

/** 从 IPC 参数中的 onEvent 通道提取流式帧发送回调，用于真实模拟挂起同步进度推送 */
function readSyncStreamEmitter(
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

/** 收集节点子树内所有带 data-task-id 的 Activity 任务按钮，保持列表顺序 */
function collectActivityTaskButtons(node: TestElementNode): TestElementNode[] {
  const matched: TestElementNode[] = [];
  const walk = (cur: TestElementNode): void => {
    if (cur.attributes.get('data-task-id') !== undefined) {
      matched.push(cur);
    }
    for (const child of cur.children) {
      if (child.kind === 'element') {
        walk(child);
      }
    }
  };
  walk(node);
  return matched;
}

describe('R2-P1-01 r2d：A→B→A 回切后 Activity 抽屉旧代次同步任务取消守卫回归（App.svelte）', () => {
  type ActivityStaleCancelCase = {
    kind: 'fetch' | 'pull' | 'push';
    label: string;
    triggerBtnId: string;
    progressTestId: string;
    toolbarCancelBtnId: string;
    operationType: string;
    phase: string;
    syncCommand: string;
  };

  const activityStaleCancelCases: readonly ActivityStaleCancelCase[] = [
    {
      kind: 'fetch',
      label: 'Fetch',
      triggerBtnId: 'sync-fetch-btn',
      progressTestId: 'sync-progress-region',
      toolbarCancelBtnId: 'sync-cancel-btn',
      operationType: 'sync_fetch',
      phase: 'Fetching',
      syncCommand: IPC_COMMANDS.REPO_FETCH,
    },
    {
      kind: 'pull',
      label: 'Pull',
      triggerBtnId: 'sync-pull-btn',
      progressTestId: 'sync-progress-region',
      toolbarCancelBtnId: 'sync-cancel-btn',
      operationType: 'sync_pull',
      phase: 'Pulling',
      syncCommand: IPC_COMMANDS.REPO_PULL,
    },
    {
      kind: 'push',
      label: 'Push',
      triggerBtnId: 'toolbar-push-btn',
      progressTestId: 'push-progress-region',
      toolbarCancelBtnId: 'push-cancel-btn',
      operationType: 'sync_push',
      phase: 'Pushing',
      syncCommand: IPC_COMMANDS.REPO_PUSH,
    },
  ];

  for (const tc of activityStaleCancelCases) {
    it(`路径 3c（${tc.label}）：A→B→A 回切后打开 Activity 抽屉不得取消旧代次任务或发取消 IPC，不污染底栏，且当前代次 Activity 取消仍正常可用`, async () => {
      const repoA = `repo-r2d-activity-a-${tc.kind}`;
      const repoB = `repo-r2d-activity-b-${tc.kind}`;
      const pathA = `/tmp/${repoA}`;
      const pathB = `/tmp/${repoB}`;
      const oidA = makeOid(481);
      const oidB = makeOid(482);

      let repoAStateVersion = 30;
      const makeSnapA = (version: number): RepoSnapshot =>
        makeSnapshot({
          repoId: repoA,
          worktreePath: pathA,
          gitDirPath: `${pathA}/.git`,
          stateVersion: version,
          indexVersion: 1,
          headOid: oidA,
          files: [],
        });
      const snapB = makeSnapshot({
        repoId: repoB,
        worktreePath: pathB,
        gitDirPath: `${pathB}/.git`,
        stateVersion: 40,
        indexVersion: 1,
        headOid: oidB,
        files: [],
      });
      const refsB = makeTrackedRefs(repoB, oidB, 40);

      const pendingGen1Op = createDeferred<SyncOperationResponse>();
      const pendingGen3Op = createDeferred<SyncOperationResponse>();
      let gen1OpId: string | null = null;
      let gen3OpId: string | null = null;
      let gen1Emit: ((frame: SyncStreamFrame) => void) | null = null;
      let gen3Emit: ((frame: SyncStreamFrame) => void) | null = null;
      let opSeq = 0;
      const cancelRequests: Array<{ actionId: string; repoId: string | null }> = [];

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
            const reqRepoId = readArgString(args, 'repoId');
            const rawKind = readArgString(args, 'windowKind');
            const windowKind: WindowKind = rawKind === 'bookmarks' ? 'bookmarks' : 'main';
            return asIpcResult<T>({
              ...structuredClone(DEFAULT_MAIN_LAYOUT),
              repoId: reqRepoId,
              windowKind,
            });
          }
          if (command === IPC_COMMANDS.LAYOUT_SAVE) {
            return asIpcResult<T>(undefined);
          }
          if (command === IPC_COMMANDS.BOOKMARKS_LIST) {
            return asIpcResult<T>(makeEmptyBookmarks());
          }
          if (command === IPC_COMMANDS.WINDOW_FOCUS_OR_OPEN_REPO) {
            const req = readRequestArg<WindowFocusRequest>(args);
            if (req.path === pathB) {
              return asIpcResult<T>({
                outcome: 'OpenedNew',
                windowLabel: req.preferredWindowLabel ?? 'main',
                repoId: snapB.repoId,
                canonicalWorktreePath: snapB.worktreePath,
                canonicalGitDirPath: snapB.gitDirPath,
                snapshot: structuredClone(snapB),
              } satisfies WindowFocusResponse);
            }
            repoAStateVersion += 1;
            const currentSnapA = makeSnapA(repoAStateVersion);
            return asIpcResult<T>({
              outcome: 'OpenedNew',
              windowLabel: req.preferredWindowLabel ?? 'main',
              repoId: currentSnapA.repoId,
              canonicalWorktreePath: currentSnapA.worktreePath,
              canonicalGitDirPath: currentSnapA.gitDirPath,
              snapshot: structuredClone(currentSnapA),
            } satisfies WindowFocusResponse);
          }
          if (command === IPC_COMMANDS.REPO_LIST_REFS) {
            const req = readRequestArg<ListRefsRequest>(args);
            if (req.repoId === repoB) {
              return asIpcResult<T>(structuredClone(refsB));
            }
            return asIpcResult<T>(
              structuredClone(makeTrackedRefs(repoA, oidA, repoAStateVersion)),
            );
          }
          if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
            const reqRepoId = readArgString(args, 'repoId');
            if (reqRepoId === repoB) {
              return asIpcResult<T>(structuredClone(snapB));
            }
            return asIpcResult<T>(structuredClone(makeSnapA(repoAStateVersion)));
          }
          if (command === tc.syncCommand) {
            const req = readRequestArg<FetchRequest | PullRequest | PushRequest>(args);
            opSeq += 1;
            if (opSeq === 1) {
              gen1OpId = req.operationId ?? `op-r2d-g1-${tc.kind}`;
              gen1Emit = readSyncStreamEmitter(args);
              return asIpcResult<T>(await pendingGen1Op.promise);
            }
            gen3OpId = req.operationId ?? `op-r2d-g3-${tc.kind}`;
            gen3Emit = readSyncStreamEmitter(args);
            return asIpcResult<T>(await pendingGen3Op.promise);
          }
          if (command === IPC_COMMANDS.ACTION_DISPATCH) {
            const actionId = readArgString(args, 'actionId') ?? '';
            const reqRepoId = readArgString(args, 'repoId');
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
            if (actionId.startsWith('operation.cancel:')) {
              cancelRequests.push({ actionId, repoId: reqRepoId });
              if (gen1OpId !== null && actionId === `operation.cancel:${gen1OpId}`) {
                throw {
                  code: 'Internal',
                  message: `旧代次 ${tc.label} 取消请求模拟失败`,
                  retryable: true,
                  details: null,
                } satisfies CommandError;
              }
              return asIpcResult<T>(null);
            }
            return asIpcResult<T>(null);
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

        // 1. A 仓 G1 发起挂起同步操作，推送 29% 进度帧
        await openRepoThroughToolbar(host, root, pathA);
        const gen1 = repoStore.selectionGeneration;
        await sleepMs(95);
        host.dispatchEvent(host.findByTestId(root, tc.triggerBtnId)!, 'click');
        await flushAsyncTicks(12);
        expect(gen1OpId).not.toBeNull();
        expect(gen1Emit).not.toBeNull();

        gen1Emit!({
          kind: 'progress',
          operationId: gen1OpId!,
          seq: 1,
          phase: tc.phase,
          percent: 29,
          message: `旧代次 ${tc.label} 进度 29%`,
        });
        await flushAsyncTicks(8);
        expect(host.findByTestId(root, tc.progressTestId)).not.toBeNull();
        expect(host.findByTestId(root, tc.toolbarCancelBtnId)).not.toBeNull();
        expect(host.findByTestId(root, 'statusbar-cancel-sync-btn')).not.toBeNull();

        // 2. 切 B 仓再回切 A 仓（确认选择代次递增）
        await openRepoThroughToolbar(host, root, pathB);
        await openRepoThroughToolbar(host, root, pathA);
        expect(repoStore.activeRepoId).toBe(repoA);
        expect(repoStore.selectionGeneration).toBeGreaterThan(gen1);

        // 3. 向旧代次操作继续发送 63% 进度帧
        gen1Emit!({
          kind: 'progress',
          operationId: gen1OpId!,
          seq: 2,
          phase: tc.phase,
          percent: 63,
          message: `旧代次 ${tc.label} 进度 63%`,
        });
        await flushAsyncTicks(10);

        // 工具栏和底栏已隐藏旧进度与取消按钮
        expect(host.findByTestId(root, tc.progressTestId)).toBeNull();
        expect(host.findByTestId(root, tc.toolbarCancelBtnId)).toBeNull();
        expect(host.findByTestId(root, 'statusbar-cancel-sync-btn')).toBeNull();

        // 4. 点击底栏「查看活动」打开 Activity 抽屉，选中旧代次任务
        const openActivityBtn = host.findByTestId(root, 'statusbar-open-activity-btn');
        expect(openActivityBtn).not.toBeNull();
        host.dispatchEvent(openActivityBtn!, 'click');
        await flushAsyncTicks(10);

        const activityPanel = host.findByTestId(root, 'activity-panel');
        expect(activityPanel).not.toBeNull();
        const taskList = host.findByTestId(root, 'activity-task-list');
        expect(taskList).not.toBeNull();
        const taskButtons = collectActivityTaskButtons(taskList!);
        expect(taskButtons.length).toBeGreaterThanOrEqual(1);
        const staleTaskBtn = taskButtons[0]!;
        const staleTaskId = staleTaskBtn.getAttribute('data-task-id');
        expect(staleTaskId).not.toBeNull();
        host.dispatchEvent(staleTaskBtn, 'click');
        await flushAsyncTicks(8);

        // 若旧取消按钮误渲染则尝试点击，用以复现并严防向旧操作 ID 发出取消 IPC
        const staleActivityCancelBtn = host.findByTestId(root, 'activity-cancel-button');
        if (staleActivityCancelBtn !== null) {
          host.dispatchEvent(staleActivityCancelBtn, 'click');
          await flushAsyncTicks(12);
        }

        expect(cancelRequests).toHaveLength(0);
        expect(staleActivityCancelBtn).toBeNull();

        // 底栏与 repoStore.lastError 绝不被旧代次任务或取消交互污染
        expect(repoStore.lastError).toBeNull();
        const statusBadge = host.findByTestId(root, 'statusbar-tone-badge')!;
        const statusText = host.getTextContent(
          host.findByTestId(root, 'statusbar-status-text')!,
        );
        expect(statusBadge.getAttribute('data-tone')).not.toBe('error');
        expect(statusText).not.toContain('旧代次');

        // 5. 旧代次后台任务真实收口到终态：Activity 历史记录保留终态，且不污染当前代次底栏与 lastError
        pendingGen1Op.reject({
          code: 'GitCliFailed',
          message: `旧代次 ${tc.label} 后台同步迟到失败`,
          retryable: true,
          details: null,
        } satisfies CommandError);
        await flushAsyncTicks(16);

        const staleTaskStatusEl = host.findByTestId(
          root,
          `activity-task-status-${staleTaskId}`,
        );
        expect(staleTaskStatusEl).not.toBeNull();
        expect(host.getTextContent(staleTaskStatusEl!).trim()).toBe('失败');
        expect(repoStore.lastError).toBeNull();
        expect(
          host.findByTestId(root, 'statusbar-tone-badge')!.getAttribute('data-tone'),
        ).not.toBe('error');

        // 6. 正向对照：当前代次 G3 发起同名同步操作，Activity 抽屉取消按钮仍正常可用且仅向 G3 操作发取消 IPC
        await sleepMs(95);
        host.dispatchEvent(host.findByTestId(root, tc.triggerBtnId)!, 'click');
        await flushAsyncTicks(12);
        expect(gen3OpId).not.toBeNull();
        expect(gen3Emit).not.toBeNull();

        gen3Emit!({
          kind: 'progress',
          operationId: gen3OpId!,
          seq: 1,
          phase: tc.phase,
          percent: 40,
          message: `当前代次 ${tc.label} 进度 40%`,
        });
        await flushAsyncTicks(8);

        const currentDetailEl = host.findByTestId(root, 'activity-detail');
        expect(currentDetailEl).not.toBeNull();
        expect(currentDetailEl!.getAttribute('data-selected-task-id')).not.toBe(
          staleTaskId,
        );
        const currentActivityCancelBtn = host.findByTestId(root, 'activity-cancel-button');
        expect(currentActivityCancelBtn).not.toBeNull();
        expect(currentActivityCancelBtn!.disabled).toBe(false);
        expect(currentActivityCancelBtn!.getAttribute('aria-disabled')).toBeNull();

        host.dispatchEvent(currentActivityCancelBtn!, 'click');
        await flushAsyncTicks(12);

        expect(cancelRequests).toHaveLength(1);
        expect(cancelRequests[0]).toEqual({
          actionId: `operation.cancel:${gen3OpId}`,
          repoId: repoA,
        });

        // 当前代次任务正常收口至已取消终态
        pendingGen3Op.reject({
          code: 'Cancelled',
          message: `当前代次 ${tc.label} 已取消`,
          retryable: true,
          details: null,
        } satisfies CommandError);
        await flushAsyncTicks(16);

        const detailStatusAfterCancel = host.findByTestId(root, 'activity-detail-status');
        expect(detailStatusAfterCancel).not.toBeNull();
        expect(host.getTextContent(detailStatusAfterCancel!).trim()).toBe('已取消');
      } finally {
        if (mounted !== null) {
          await unmount(mounted);
        }
        restoreGlobals();
      }
    });
  }
});
