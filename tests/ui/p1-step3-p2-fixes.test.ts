// 本轮纯前端修复真实 App.svelte 端到端 UI 回归测试：
// 1. C-R1-P1-09：仓 A 快捷键发起挂起 Fetch/Pull/Push 后，立即切到仓 B 按同一快捷键不被拦截，仓 B 工具栏不误显仓 A 在途态，切回仓 A 仍防重；
// 2. 目标 2 & R2-P2-05：History 视图下引用胶囊完整渲染 Ref: feature/remote-only 与 tooltip，相邻控件（Pull 策略下拉、Push、Stash、Activity）可交互；
// 3. R2-P2-01 & R2-P2-03：冲突恢复后进入干净 Rebasing 不误亮冲突徽标、重选历史冲突不再误显「冲突待解决」；Continue 再次冲突重扫失败保留终端诊断且不翻为失败。

import { afterEach, describe, expect, it } from 'vitest';
import {
  DEFAULT_MAIN_LAYOUT,
  IPC_COMMANDS,
  emitLocalIpcEvent,
  setIpcTransportAdapter,
  type AppBootstrapResponse,
  type CommandError,
  type IpcEventEnvelope,
  type IpcEventHandler,
  type NativeWindowBridge,
  type RepoSnapshot,
  type UnlistenFn,
  type WindowKind,
} from '$lib/ipc';
import { createActionsStore } from '$stores/actions.svelte';
import { createToolbarController } from '../../src/components/toolbar/Toolbar.controller';
import type {
  BookmarkStoreSnapshot,
  CommitHistoryPage,
  CommitHistoryRequest,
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
  return seed.toString(16).padStart(40, 'b');
}

function makeMockBootstrap(): AppBootstrapResponse {
  return {
    appName: 'Turret',
    appVersion: '0.1.0-test',
    platform: 'macos',
    arch: 'aarch64',
    appDataDir: '/tmp/turret-step3-ui-app-data',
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
    repoId: 'repo-step3-ui',
    worktreePath: '/tmp/turret-step3-ui',
    gitDirPath: '/tmp/turret-step3-ui/.git',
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

function makeTrackedRefs(
  repoId: string,
  headOid: string,
  stateVersion: number,
  branchName = 'main',
): RefTreeSnapshot {
  return {
    repoId,
    stateVersion,
    headRef: `refs/heads/${branchName}`,
    headOid,
    dirty: false,
    lastFetchTimestampMs: null,
    localBranches: [
      {
        fullName: `refs/heads/${branchName}`,
        shortName: branchName,
        kind: 'LocalBranch',
        targetOid: headOid,
        isHead: true,
        upstreamFullName: `refs/remotes/origin/${branchName}`,
        aheadBehind: { ahead: 1, behind: 1, diverged: false },
        remoteName: 'origin',
      },
    ],
    remoteBranches: [
      {
        fullName: `refs/remotes/origin/${branchName}`,
        shortName: `origin/${branchName}`,
        kind: 'RemoteBranch',
        targetOid: headOid,
        isHead: false,
        upstreamFullName: null,
        aheadBehind: null,
        remoteName: 'origin',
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

describe('目标 1（C-R1-P1-09）真实 App.svelte UI 回归：切仓同快捷键同步不被旧仓在途拦截', () => {
  const cases = [
    {
      name: 'Fetch 快捷键 Cmd+Alt+F',
      command: IPC_COMMANDS.REPO_FETCH,
      shortcut: { key: 'f', code: 'KeyF', metaKey: true, altKey: true },
      buttonTestId: 'sync-fetch-btn',
    },
    {
      name: 'Pull 快捷键 Cmd+Shift+L',
      command: IPC_COMMANDS.REPO_PULL,
      shortcut: { key: 'l', code: 'KeyL', metaKey: true, shiftKey: true },
      buttonTestId: 'sync-pull-btn',
    },
    {
      name: 'Push 快捷键 Cmd+Shift+P',
      command: IPC_COMMANDS.REPO_PUSH,
      shortcut: { key: 'p', code: 'KeyP', metaKey: true, shiftKey: true },
      buttonTestId: 'toolbar-push-btn',
    },
  ] as const;

  for (const tc of cases) {
    it(`仓 A 通过 ${tc.name} 挂起同步期间，切仓到 B 按同一快捷键立即执行且 B 按钮不误显在途态`, async () => {
      const repoA = `repo-c09-a-${tc.buttonTestId}`;
      const repoB = `repo-c09-b-${tc.buttonTestId}`;
      const pathA = `/tmp/${repoA}`;
      const pathB = `/tmp/${repoB}`;
      const oidA = makeOid(501);
      const oidB = makeOid(502);

      const snapA = makeSnapshot({
        repoId: repoA,
        worktreePath: pathA,
        gitDirPath: `${pathA}/.git`,
        stateVersion: 10,
        headOid: oidA,
      });
      const snapB = makeSnapshot({
        repoId: repoB,
        worktreePath: pathB,
        gitDirPath: `${pathB}/.git`,
        stateVersion: 20,
        headOid: oidB,
      });
      const refsA = makeTrackedRefs(repoA, oidA, 10);
      const refsB = makeTrackedRefs(repoB, oidB, 20);

      const pendingA = createDeferred<SyncOperationResponse>();
      const pendingB = createDeferred<SyncOperationResponse>();
      const dispatchedRepos: string[] = [];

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
            const targetSnap = req.path === pathB ? snapB : snapA;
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
          if (command === tc.command) {
            const req = readRequestArg<FetchRequest | PullRequest | PushRequest>(args);
            dispatchedRepos.push(req.repoId);
            return asIpcResult<T>(
              await (req.repoId === repoB ? pendingB.promise : pendingA.promise),
            );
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

        // 1. 打开仓 A 并通过快捷键发起挂起同步
        await openRepoThroughToolbar(host, root, pathA);
        expect(repoStore.activeRepoId).toBe(repoA);

        host.dispatchWindowEvent('keydown', createMockKeyboardEvent(tc.shortcut));
        await flushAsyncTicks(14);
        expect(dispatchedRepos).toEqual([repoA]);

        // 2. 仓 A 在途期间切到仓 B：仓 B 按钮必须可用且不显示 aria-busy="true"
        await openRepoThroughToolbar(host, root, pathB);
        expect(repoStore.activeRepoId).toBe(repoB);
        const repoBBtn = host.findByTestId(root, tc.buttonTestId)!;
        expect(repoBBtn).not.toBeNull();
        expect(repoBBtn.disabled).toBe(false);
        expect(repoBBtn.getAttribute('aria-busy')).toBeNull();

        // 3. 在仓 B 按同一快捷键：立即派发仓 B 同步，绝不被仓 A 阻塞
        host.dispatchWindowEvent('keydown', createMockKeyboardEvent(tc.shortcut));
        await flushAsyncTicks(14);
        expect(dispatchedRepos).toEqual([repoA, repoB]);

        // 4. 在仓 B 在途期间再按一次快捷键：同仓防重，不重复派发
        host.dispatchWindowEvent('keydown', createMockKeyboardEvent(tc.shortcut));
        await flushAsyncTicks(8);
        expect(dispatchedRepos).toEqual([repoA, repoB]);

        // 5. 切回仓 A（仍在途）：再按快捷键同样被仓 A 自身在途锁拦住
        await openRepoThroughToolbar(host, root, pathA);
        expect(repoStore.activeRepoId).toBe(repoA);
        host.dispatchWindowEvent('keydown', createMockKeyboardEvent(tc.shortcut));
        await flushAsyncTicks(8);
        expect(dispatchedRepos).toEqual([repoA, repoB]);

        // 6. 各自完成收口
        pendingA.resolve({
          operationId: 'op-a-done',
          snapshot: { ...snapA, stateVersion: 11 },
          refs: { ...refsA, stateVersion: 11 },
          rejectedNonFastForward: false,
          hasConflicts: false,
          diagnosticOutput: '',
        });
        pendingB.resolve({
          operationId: 'op-b-done',
          snapshot: { ...snapB, stateVersion: 21 },
          refs: { ...refsB, stateVersion: 21 },
          rejectedNonFastForward: false,
          hasConflicts: false,
          diagnosticOutput: '',
        });
        await flushAsyncTicks(16);
      } finally {
        if (mounted !== null) {
          await unmount(mounted);
        }
        restoreGlobals();
      }
    });
  }
});

describe('目标 2 & 目标 3 真实 App.svelte UI 回归：History 胶囊、Continue 重扫失败诊断与恢复后历史状态展示', () => {
  it('History 视图完整展示 Ref: feature/remote-only 与 tooltip，且 Pull 策略下拉与 Push 按钮均可独立点击交互', async () => {
    const repoId = 'repo-step3-history-ui';
    const repoPath = `/tmp/${repoId}`;
    const oid = makeOid(610);
    const branchName = 'feature/remote-only';
    const snap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 6,
      headBranch: branchName,
      headOid: oid,
    });
    const refs = makeTrackedRefs(repoId, oid, 6, branchName);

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
            repoId: snap.repoId,
            canonicalWorktreePath: snap.worktreePath,
            canonicalGitDirPath: snap.gitDirPath,
            snapshot: structuredClone(snap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(refs));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(structuredClone(snap));
        }
        if (command === IPC_COMMANDS.REPO_LIST_HISTORY) {
          const req = readRequestArg<CommitHistoryRequest>(args);
          return asIpcResult<T>({
            repoId,
            refName: req.refName,
            requestId: req.requestId,
            stateVersion: snap.stateVersion,
            entries: [],
            nextCursor: null,
            hasMore: false,
          } satisfies CommitHistoryPage);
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

      // 切换至 History 视图
      host.dispatchEvent(host.findByTestId(root, 'shell-view-tab-history')!, 'click');
      await flushAsyncTicks(12);

      const refPill = host.findByTestId(root, 'history-active-ref-pill')!;
      expect(refPill).not.toBeNull();
      expect(host.getTextContent(refPill).trim()).toBe(`Ref: ${branchName}`);
      expect(refPill.getAttribute('title')).toBe(`当前浏览的历史引用：${branchName}`);
      expect(refPill.getAttribute('aria-label')).toBe(`当前浏览的历史引用：${branchName}`);

      // Pull 策略下拉、Push、Stash、Activity 均可定位，且点击 Pull 策略下拉正常展开菜单并切换为 Rebase
      const pullToggle = host.findByTestId(root, 'sync-pull-strategy-toggle')!;
      const pushBtn = host.findByTestId(root, 'toolbar-push-btn')!;
      const stashBtn = host.findByTestId(root, 'toolbar-btn-stash')!;
      const activityBtn = host.findByTestId(root, 'toolbar-activity-toggle')!;
      expect(pullToggle).not.toBeNull();
      expect(pushBtn).not.toBeNull();
      expect(stashBtn).not.toBeNull();
      expect(activityBtn).not.toBeNull();

      host.dispatchEvent(pullToggle, 'click');
      await flushAsyncTicks(6);
      const rebaseOption = host.findByTestId(root, 'sync-pull-strategy-rebase')!;
      expect(rebaseOption).not.toBeNull();
      host.dispatchEvent(rebaseOption, 'click');
      await flushAsyncTicks(6);
      expect(
        host.findByTestId(root, 'toolbar-sync-root')!.getAttribute('data-pull-strategy'),
      ).toBe('rebase');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('R2-P2-03 真实 App.svelte：Continue 再次冲突且重扫失败时，工具栏与抽屉一致显示冲突 1、不误翻为失败，并保留完整终端诊断', async () => {
    const repoId = 'repo-step3-continue-rescan-fail';
    const repoPath = `/tmp/${repoId}`;
    const oid = makeOid(620);
    const readyRebaseSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 8,
      indexVersion: 3,
      headOid: oid,
      operationKind: 'Rebasing',
      operationStep: 1,
      operationTotal: 2,
      conflictCount: 0,
      conflictedPaths: [],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: false,
        canStage: false,
        canUnstage: true,
        canContinueOperation: true,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    const refs = makeTrackedRefs(repoId, oid, 8);
    let openedOnce = false;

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
          openedOnce = true;
          return asIpcResult<T>({
            outcome: 'OpenedNew',
            windowLabel: req.preferredWindowLabel ?? 'main',
            repoId: readyRebaseSnap.repoId,
            canonicalWorktreePath: readyRebaseSnap.worktreePath,
            canonicalGitDirPath: readyRebaseSnap.gitDirPath,
            snapshot: structuredClone(readyRebaseSnap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone(refs));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          // 首次打开完成后模拟写后重扫失败
          if (openedOnce) {
            throw {
              code: 'IoError',
              message: '写后状态重扫失败（模拟瞬时 IO 错误）',
              retryable: true,
              details: null,
            } satisfies CommandError;
          }
          return asIpcResult<T>(structuredClone(readyRebaseSnap));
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
          if (actionId.startsWith('operation.exit:')) {
            throw {
              code: 'RepoConflict',
              message:
                'git rebase --continue: Auto-merging step2.ts\nCONFLICT (content): Merge conflict in step2.ts\nerror: could not apply 9a8b7c6... step2',
              retryable: false,
              details: null,
            } satisfies CommandError;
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

      // 点击状态横幅上的 Continue 按钮，触发再次冲突且重扫失败
      const continueBtn = host.findByTestId(root, 'status-banner-action-continue')!;
      expect(continueBtn).not.toBeNull();
      expect(continueBtn.disabled).toBe(false);
      host.dispatchEvent(continueBtn, 'click');
      await flushAsyncTicks(18);

      // 工具栏徽标必须为琥珀色「冲突 1」而非红色「失败 1」
      expect(host.findByTestId(root, 'toolbar-activity-failed-badge')).toBeNull();
      const conflictBadge = host.findByTestId(root, 'toolbar-activity-conflict-badge');
      expect(conflictBadge).not.toBeNull();
      expect(host.getTextContent(conflictBadge!)).toContain('冲突 1');

      // 打开 Activity 抽屉核验计数一致、终端日志非空且包含完整冲突输出
      host.dispatchEvent(host.findByTestId(root, 'toolbar-activity-toggle')!, 'click');
      await flushAsyncTicks(10);
      const panel = host.findByTestId(root, 'activity-panel')!;
      expect(panel.getAttribute('data-conflict-count')).toBe('1');
      expect(panel.getAttribute('data-failed-count')).toBe('0');
      const logViewport = host.findByTestId(root, 'activity-log-viewport')!;
      expect(host.getTextContent(logViewport)).toContain(
        'CONFLICT (content): Merge conflict in step2.ts',
      );
      expect(host.findByTestId(root, 'activity-log-empty')).toBeNull();
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });

  it('R2-P2-01 真实 App.svelte：历史冲突恢复后进入干净 Rebasing 不误亮冲突徽标，重选历史冲突任务显示已恢复文案', async () => {
    const repoId = 'repo-step3-r2p201-ui';
    const repoPath = `/tmp/${repoId}`;
    const oid = makeOid(630);
    const conflictSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 10,
      indexVersion: 4,
      headOid: oid,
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
    });
    const cleanAfterAbortSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 11,
      indexVersion: 5,
      headOid: oid,
      operationKind: 'None',
      conflictCount: 0,
      conflictedPaths: [],
    });
    const cleanRebasingSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 12,
      indexVersion: 6,
      headOid: oid,
      operationKind: 'Rebasing',
      operationStep: 1,
      operationTotal: 2,
      conflictCount: 0,
      conflictedPaths: [],
      allowedActions: {
        hasStagedChanges: true,
        canCommit: false,
        canStage: false,
        canUnstage: true,
        canContinueOperation: true,
        canSkipOperation: true,
        canAbortOperation: true,
        canCreateBranchAtHead: true,
      },
    });
    let currentSnap = makeSnapshot({
      repoId,
      worktreePath: repoPath,
      gitDirPath: `${repoPath}/.git`,
      stateVersion: 9,
      indexVersion: 3,
      headOid: oid,
    });
    const refs = makeTrackedRefs(repoId, oid, 9);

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
            repoId: currentSnap.repoId,
            canonicalWorktreePath: currentSnap.worktreePath,
            canonicalGitDirPath: currentSnap.gitDirPath,
            snapshot: structuredClone(currentSnap),
          } satisfies WindowFocusResponse);
        }
        if (command === IPC_COMMANDS.REPO_LIST_REFS) {
          return asIpcResult<T>(structuredClone({ ...refs, stateVersion: currentSnap.stateVersion }));
        }
        if (command === IPC_COMMANDS.REPO_GET_SNAPSHOT) {
          return asIpcResult<T>(structuredClone(currentSnap));
        }
        if (command === IPC_COMMANDS.REPO_PULL) {
          currentSnap = conflictSnap;
          return asIpcResult<T>({
            operationId: 'op-pull-conflict-r2p201',
            snapshot: structuredClone(conflictSnap),
            refs: structuredClone({ ...refs, stateVersion: conflictSnap.stateVersion }),
            rejectedNonFastForward: false,
            hasConflicts: true,
            diagnosticOutput: 'CONFLICT (content): Merge conflict in shared.txt',
          } satisfies SyncOperationResponse);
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
          if (actionId.startsWith('operation.exit:abort')) {
            currentSnap = cleanAfterAbortSnap;
            return asIpcResult<T>(structuredClone(cleanAfterAbortSnap));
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

      // 1. 触发 Pull 进入真实冲突态，确认工具栏亮起「冲突 1」
      host.dispatchEvent(host.findByTestId(root, 'sync-pull-btn')!, 'click');
      await flushAsyncTicks(18);
      const activeConflictBadge = host.findByTestId(root, 'toolbar-activity-conflict-badge');
      expect(activeConflictBadge).not.toBeNull();
      expect(host.getTextContent(activeConflictBadge!)).toContain('冲突 1');

      // 2. 点击 Abort 退出冲突恢复至干净态
      host.dispatchEvent(host.findByTestId(root, 'status-banner-action-abort')!, 'click');
      await flushAsyncTicks(16);
      expect(host.findByTestId(root, 'toolbar-activity-conflict-badge') === null).toBe(true);

      // 3. 推进到无冲突的干净 Rebasing（等待 Continue）
      currentSnap = cleanRebasingSnap;
      expect(
        repoStore.applySnapshot(structuredClone(cleanRebasingSnap), {
          generation: repoStore.selectionGeneration,
        }),
      ).toBe(true);
      await flushAsyncTicks(12);

      // 关键断言：绝不再误亮「冲突 1」，改为独立「待继续 1」徽标
      expect(host.findByTestId(root, 'toolbar-activity-conflict-badge') === null).toBe(true);
      const pendingContinueBadge = host.findByTestId(
        root,
        'toolbar-activity-pending-continue-badge',
      );
      expect(pendingContinueBadge !== null).toBe(true);
      expect(host.getTextContent(pendingContinueBadge!)).toContain('待继续 1');

      // 4. 打开 Activity 抽屉，选中历史 Pull 冲突任务，确认不再误显示「冲突待解决」
      host.dispatchEvent(host.findByTestId(root, 'toolbar-activity-toggle')!, 'click');
      await flushAsyncTicks(10);
      const panel = host.findByTestId(root, 'activity-panel')!;
      expect(panel.getAttribute('data-conflict-count')).toBe('0');
      expect(panel.getAttribute('data-pending-continue-count')).toBe('1');

      const taskList = host.findByTestId(root, 'activity-task-list')!;
      const conflictHistoryItem = taskList.children.find(
        (child) =>
          child.kind === 'element' &&
          child.tag === 'button' &&
          host.getTextContent(child).includes('Pull'),
      );
      expect(conflictHistoryItem !== undefined).toBe(true);
      host.dispatchEvent(conflictHistoryItem as TestElementNode, 'click');
      await flushAsyncTicks(8);

      const panelText = host.getTextContent(panel);
      expect(panelText).toContain('已恢复冲突');
      expect(panelText).toContain('历史冲突·已恢复');
      expect(panelText).not.toContain('当前仓库仍处于 Git 冲突恢复中间态');
      const resolvedBanner = host.findByTestId(root, 'activity-error-summary')!;
      expect(resolvedBanner !== null).toBe(true);
      expect(resolvedBanner.getAttribute('data-conflict-lifecycle')).toBe('resolved_history');
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});

describe('R3-P2-08 真实 Toolbar.svelte 与 App.svelte UI 回归：切仓与高频快照更新不触发原生菜单重复解绑与丢动作', () => {
  it('真实挂载 Toolbar.svelte + 可控延迟订阅器：延迟绑定期间及绑定后切仓、高频快照更新全程零重复注册、零解绑窗口、零丢动作', async () => {
    const repoA = 'repo-r3p208-ctrl-a';
    const repoB = 'repo-r3p208-ctrl-b';
    const snapA10 = makeSnapshot({
      repoId: repoA,
      worktreePath: `/tmp/${repoA}`,
      gitDirPath: `/tmp/${repoA}/.git`,
      stateVersion: 10,
      indexVersion: 2,
      headOid: makeOid(711),
    });
    const snapB20 = makeSnapshot({
      repoId: repoB,
      worktreePath: `/tmp/${repoB}`,
      gitDirPath: `/tmp/${repoB}/.git`,
      stateVersion: 20,
      indexVersion: 2,
      headOid: makeOid(712),
    });

    const genA = repoStore.selectRepo(repoA);
    repoStore.applySnapshot(snapA10, { generation: genA });

    const activeListenersByEvent = new Map<string, Set<IpcEventHandler<unknown>>>();
    const subscribeCountByEvent = new Map<string, number>();
    let menuUnlistenCount = 0;
    const pendingRegistrations: Array<{
      eventName: string;
      handler: IpcEventHandler<unknown>;
      deferred: Deferred<UnlistenFn>;
    }> = [];

    const delayedSubscribeEvent = async <T = unknown>(
      eventName: string,
      handler: IpcEventHandler<T>,
    ): Promise<UnlistenFn> => {
      subscribeCountByEvent.set(
        eventName,
        (subscribeCountByEvent.get(eventName) ?? 0) + 1,
      );
      const deferred = createDeferred<UnlistenFn>();
      pendingRegistrations.push({
        eventName,
        handler: handler as IpcEventHandler<unknown>,
        deferred,
      });
      return await deferred.promise;
    };

    const resolvePendingMenuSubscriptions = async (): Promise<void> => {
      for (let round = 0; round < 16; round += 1) {
        if (pendingRegistrations.length === 0) {
          await flushAsyncTicks(3);
          if (pendingRegistrations.length === 0) {
            break;
          }
        }
        while (pendingRegistrations.length > 0) {
          const reg = pendingRegistrations.shift()!;
          let set = activeListenersByEvent.get(reg.eventName);
          if (!set) {
            set = new Set();
            activeListenersByEvent.set(reg.eventName, set);
          }
          set.add(reg.handler);
          reg.deferred.resolve(() => {
            set?.delete(reg.handler);
            menuUnlistenCount += 1;
          });
        }
        await flushAsyncTicks(3);
      }
    };

    const emitMenuFetch = (repoId: string, invocationId: string): void => {
      const listeners = activeListenersByEvent.get('turret:action');
      expect(listeners !== undefined && listeners.size > 0).toBe(true);
      const envelope: IpcEventEnvelope<unknown> = {
        eventName: 'turret:action',
        repoId,
        stateVersion: null,
        seq: Date.now(),
        payload: {
          actionId: 'remote.fetch',
          repoId,
          windowLabel: 'main',
          selectionEpoch: repoStore.selectionGeneration,
          invocationId,
        },
      };
      for (const listener of [...(listeners ?? [])]) {
        listener(envelope);
      }
    };

    const dispatchedFetchRepos: string[] = [];
    const actions = createActionsStore({
      deliveredWaves: ['10P', '10E.3', '11B.1', '11C.3'],
    });
    const controller = createToolbarController({
      actions,
      deliveredWaves: ['10P', '10E.3', '11B.1', '11C.3'],
      dedupWindowMs: 0,
      subscribeEvent: delayedSubscribeEvent,
      getWindowLabel: () => 'main',
      isWindowActive: () => true,
      // 刻意读取真实 Svelte 5 $state repoStore.snapshot 与 selectionGeneration，
      // 复现修复前 $effect 误调 target.getState().nativeMenuBound 触发快照追踪与重复解绑的路径
      getActiveRepoId: () => repoStore.snapshot?.repoId ?? null,
      getSelectionEpoch: () => repoStore.selectionGeneration,
      getContext: () => ({
        focusScope: 'working_copy',
        isTextInputFocused: false,
        hasRepo: repoStore.snapshot !== null,
        hasSelection: false,
        hasStagedChanges: false,
        hasUnstagedChanges: false,
        hasActiveOperation: false,
        hasUpstream: true,
        isBusy: false,
      }),
      onFetchRepo: () => {
        if (repoStore.snapshot !== null) {
          dispatchedFetchRepos.push(repoStore.snapshot.repoId);
        }
      },
    });

    const host = createInMemorySvelteRenderer();
    const restoreGlobals = host.installDomGlobals();
    const root = host.createHostRoot();
    let mounted: Record<string, unknown> | null = null;

    try {
      const ClientToolbar = await compileClientSvelteComponent<Record<string, unknown>>(
        'src/components/toolbar/Toolbar.svelte',
        host.renderer,
      );
      mounted = mount(ClientToolbar, {
        target: root,
        renderer: host.renderer,
        props: {
          controller,
          actions,
          windowLabel: 'main',
          isWindowActive: true,
          bindNativeMenu: true,
          nativeMenuActionIds: ['remote.fetch'],
        },
      });
      await flushAsyncTicks(4);

      // 1. 异步订阅尚在延迟等待中：高频更新同仓快照，绝不触发取消或重复发起订阅
      expect(subscribeCountByEvent.get('turret:action')).toBe(1);
      expect(menuUnlistenCount).toBe(0);
      repoStore.applySnapshot(
        { ...snapA10, stateVersion: 11 },
        { generation: repoStore.selectionGeneration },
      );
      await flushAsyncTicks(4);
      expect(subscribeCountByEvent.get('turret:action')).toBe(1);
      expect(menuUnlistenCount).toBe(0);

      // 放行完成全部首轮延迟订阅
      await resolvePendingMenuSubscriptions();
      expect(controller.isNativeMenuBound?.()).toBe(true);
      expect(subscribeCountByEvent.get('turret:action')).toBe(1);
      expect(menuUnlistenCount).toBe(0);

      // 2. 绑定完成后高频更新同仓快照（v12 -> v13 -> v14），紧接着投递原生菜单动作
      for (const ver of [12, 13, 14]) {
        repoStore.applySnapshot(
          { ...snapA10, stateVersion: ver },
          { generation: repoStore.selectionGeneration },
        );
        await flushAsyncTicks(2);
      }
      expect(subscribeCountByEvent.get('turret:action')).toBe(1);
      expect(menuUnlistenCount).toBe(0);

      emitMenuFetch(repoA, 'ctrl-menu-fetch-a-1');
      await flushAsyncTicks(6);
      expect(dispatchedFetchRepos).toEqual([repoA]);

      // 3. 切仓 A -> B -> A：零重复订阅、零解绑窗口、原生菜单动作零丢失
      const genB = repoStore.selectRepo(repoB);
      repoStore.applySnapshot(snapB20, { generation: genB });
      await flushAsyncTicks(4);
      expect(subscribeCountByEvent.get('turret:action')).toBe(1);
      expect(menuUnlistenCount).toBe(0);

      emitMenuFetch(repoB, 'ctrl-menu-fetch-b-1');
      await flushAsyncTicks(6);
      expect(dispatchedFetchRepos).toEqual([repoA, repoB]);

      const genA2 = repoStore.selectRepo(repoA);
      repoStore.applySnapshot({ ...snapA10, stateVersion: 15 }, { generation: genA2 });
      await flushAsyncTicks(4);
      expect(subscribeCountByEvent.get('turret:action')).toBe(1);
      expect(menuUnlistenCount).toBe(0);

      emitMenuFetch(repoA, 'ctrl-menu-fetch-a-2');
      await flushAsyncTicks(6);
      expect(dispatchedFetchRepos).toEqual([repoA, repoB, repoA]);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      controller.dispose();
      restoreGlobals();
    }

    // 仅在组件卸载/释放后才解除原生菜单监听
    expect(menuUnlistenCount).toBeGreaterThan(0);
  });

  it('真实挂载 App.svelte（内置 fallbackController）：高频快照更新与切仓后紧随同步投递的原生菜单 Fetch 动作零丢失', async () => {
    const repoA = 'repo-r3p208-app-a';
    const repoB = 'repo-r3p208-app-b';
    const pathA = `/tmp/${repoA}`;
    const pathB = `/tmp/${repoB}`;
    const oidA = makeOid(721);
    const oidB = makeOid(722);

    let snapA = makeSnapshot({
      repoId: repoA,
      worktreePath: pathA,
      gitDirPath: `${pathA}/.git`,
      stateVersion: 10,
      indexVersion: 2,
      headOid: oidA,
    });
    const snapB = makeSnapshot({
      repoId: repoB,
      worktreePath: pathB,
      gitDirPath: `${pathB}/.git`,
      stateVersion: 20,
      indexVersion: 2,
      headOid: oidB,
    });
    const refsA = makeTrackedRefs(repoA, oidA, 10);
    const refsB = makeTrackedRefs(repoB, oidB, 20);
    const fetchedRepoIds: string[] = [];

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
          const targetSnap = req.path === pathB ? snapB : snapA;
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
                : { ...refsA, stateVersion: snapA.stateVersion },
            ),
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
          fetchedRepoIds.push(req.repoId);
          const target = req.repoId === repoB ? snapB : snapA;
          const nextV = target.stateVersion + 1;
          const nextSnap = { ...target, stateVersion: nextV };
          if (req.repoId === repoA) {
            snapA = nextSnap;
          }
          return asIpcResult<T>({
            operationId: req.operationId ?? 'op-fetch-r3p208-app',
            snapshot: structuredClone(nextSnap),
            refs: structuredClone({
              ...(req.repoId === repoB ? refsB : refsA),
              stateVersion: nextV,
            }),
            rejectedNonFastForward: false,
            hasConflicts: false,
            diagnosticOutput: '',
          } satisfies SyncOperationResponse);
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

      // 1. 打开仓 A，紧接着替换快照并同步发出原生菜单 Fetch（若发生解绑重订则同帧事件必丢）
      await openRepoThroughToolbar(host, root, pathA);
      snapA = { ...snapA, stateVersion: 11 };
      expect(
        repoStore.applySnapshot(structuredClone(snapA), {
          generation: repoStore.selectionGeneration,
        }),
      ).toBe(true);
      flushSync();

      emitLocalIpcEvent({
        eventName: 'turret:action',
        repoId: repoA,
        stateVersion: null,
        seq: 101,
        payload: {
          actionId: 'remote.fetch',
          repoId: repoA,
          windowLabel: 'main',
          selectionEpoch: repoStore.selectionGeneration,
          invocationId: 'app-menu-fetch-a-1',
        },
      });
      await flushAsyncTicks(14);
      expect(fetchedRepoIds).toEqual([repoA]);

      // 2. 切仓到 B 后立即同步投递原生菜单 Fetch，同样零解绑窗口、精准命中仓 B
      await openRepoThroughToolbar(host, root, pathB);
      expect(repoStore.activeRepoId).toBe(repoB);
      flushSync();

      emitLocalIpcEvent({
        eventName: 'turret:action',
        repoId: repoB,
        stateVersion: null,
        seq: 102,
        payload: {
          actionId: 'remote.fetch',
          repoId: repoB,
          windowLabel: 'main',
          selectionEpoch: repoStore.selectionGeneration,
          invocationId: 'app-menu-fetch-b-1',
        },
      });
      await flushAsyncTicks(14);
      expect(fetchedRepoIds).toEqual([repoA, repoB]);
    } finally {
      if (mounted !== null) {
        await unmount(mounted);
      }
      restoreGlobals();
    }
  });
});
